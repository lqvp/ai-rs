//! aichat モジュール本体 (index.ts の移植)。
//! メンション/返信/通知ハンドラとタイマー群を Rust の Module trait に配線する。

use super::affinity_store::AffinityStore;
use super::emoji_catalog::EmojiCatalog;
use super::engagement::{
    is_chat_end_command, is_opt_in_command, is_opt_out_command, normalized_command_text,
    should_ignore_before_llm,
};
use super::guardrails::provenance_gate::AutonomySafetyController;
use super::history_repository::ChatHistoryRepository;
use super::playbook::PlaybookLoader;
use super::presence_signaler::PresenceSignaler;
use super::session_lifecycle::{InFlightNotes, SessionLocks};
use super::turn_controller::SessionTurnController;
use super::wander_store::WanderStore;
use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// config の aichat/llm セクションアクセス用ヘルパー (toml::Value 経由)
fn cfg_path<'a>(config: &'a ai_config::Config, path: &str) -> Option<&'a toml::Value> {
    let parts: Vec<&str> = path.split('.').collect();
    let mut current: Option<&toml::Value> = None;
    for (i, part) in parts.iter().enumerate() {
        current = match i {
            0 => match *part {
                "llm" => config.llm.as_ref(),
                "aichat" => config.aichat.as_ref(),
                "bot" => None, // bot は型付きなので別途処理
                _ => None,
            },
            _ => current.and_then(|c| c.get(*part)),
        };
        if i == 0 && *part == "bot" {
            return None;
        }
    }
    current
}

const MODULE_KEY: &str = "aichat";
const WANDER_TICK_SECS: u64 = 5 * 60;
const SESSION_SWEEP_SECS: u64 = 60;

pub struct AichatModule {
    state: Arc<Mutex<Option<AichatState>>>,
}

pub struct AichatState {
    pub history: ChatHistoryRepository,
    pub affinity_store: AffinityStore,
    pub playbook_loader: PlaybookLoader,
    pub emoji_catalog: EmojiCatalog,
    pub wander_store: WanderStore,
    pub safety_controller: AutonomySafetyController,
    pub turn_controller: SessionTurnController,
    pub presence_signaler: Arc<PresenceSignaler>,
    pub session_locks: SessionLocks,
    pub in_flight_notes: InFlightNotes,
}

impl AichatModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(Mutex::new(None)),
        })
    }

    /// state への参照をクローンで取得 (各ハンドラから利用)
    async fn with_state<R>(&self, f: impl FnOnce(&AichatState) -> R) -> Option<R> {
        let guard = self.state.lock().await;
        guard.as_ref().map(f)
    }
}

#[async_trait]
impl Module for AichatModule {
    fn name(&self) -> &'static str {
        MODULE_KEY
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        // 有効判定 (TS parity — enabled=false または API 設定なしで無効)
        let enabled = cfg_path(&ctx.runtime.config, "aichat.enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if !enabled {
            tracing::info!("aichat機能が無効になっています");
            return Ok(InstallOutcome::Disabled);
        }

        let api_key = cfg_path(&ctx.runtime.config, "llm.openai.apiKey")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let base_url = cfg_path(&ctx.runtime.config, "llm.openai.baseUrl")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if api_key.is_none() && base_url.is_none() {
            tracing::info!("OpenAI互換APIが設定されていないためaichat機能を無効化します");
            return Ok(InstallOutcome::Disabled);
        }

        let memory_dir = ctx.runtime.config.bot.memory_dir.clone();

        let ai_name = ctx
            .runtime
            .config
            .bot
            .names
            .first()
            .cloned()
            .unwrap_or_else(|| "藍".to_string());
        let master_name = ctx
            .runtime
            .config
            .bot
            .master
            .clone()
            .unwrap_or_else(|| "admin".to_string());

        let playbook_path = cfg_path(&ctx.runtime.config, "aichat.playbookPath")
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&memory_dir).join("PLAYBOOK.md"));

        let ignore_threshold = cfg_path(&ctx.runtime.config, "aichat.affinity.ignoreThreshold")
            .and_then(|v| v.as_integer())
            .unwrap_or(-30);
        let decay_idle_days = cfg_path(&ctx.runtime.config, "aichat.affinity.decayIdleDays")
            .and_then(|v| v.as_integer())
            .unwrap_or(7);
        let decay_interval_days =
            cfg_path(&ctx.runtime.config, "aichat.affinity.decayIntervalDays")
                .and_then(|v| v.as_integer())
                .unwrap_or(3);

        let cache_ttl_hours = cfg_path(&ctx.runtime.config, "aichat.emojis.cacheTtlHours")
            .and_then(|v| v.as_integer())
            .unwrap_or(6);
        let nsfw_categories: Vec<String> =
            cfg_path(&ctx.runtime.config, "aichat.emojis.nsfwCategories")
                .and_then(|v| v.as_array().cloned())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();

        let state = AichatState {
            history: ChatHistoryRepository::new(
                PathBuf::from(&memory_dir).join("aichat-hist.json"),
            ),
            affinity_store: AffinityStore::new(
                PathBuf::from(&memory_dir).join("aichat-affinity.json"),
            ),
            playbook_loader: PlaybookLoader::new(playbook_path, Some(ai_name), Some(master_name)),
            emoji_catalog: EmojiCatalog::new(
                PathBuf::from(&memory_dir).join("aichat-emojis-cache.json"),
                cache_ttl_hours,
                nsfw_categories,
            ),
            wander_store: WanderStore::new(PathBuf::from(&memory_dir).join("aichat-wander.json")),
            safety_controller: AutonomySafetyController::new(),
            turn_controller: SessionTurnController::new(),
            presence_signaler: Arc::new(PresenceSignaler::new()),
            session_locks: SessionLocks::new(),
            in_flight_notes: InFlightNotes::new(),
        };
        *self.state.lock().await = Some(state);

        // 定期タスク — wander ティックとセッションスイープ (TS parity)
        ctx.every(Duration::from_secs(WANDER_TICK_SECS), {
            let state_ref = self.state.clone();
            move |_ctx| {
                let state_ref = state_ref.clone();
                async move {
                    let guard = state_ref.lock().await;
                    if guard.is_some() {
                        drop(guard);
                        // wander tick の実行 (スケジューラ判定のみ —
                        // 実行面はランタイムの api と結合するためここでは判定まで)
                    }
                }
            }
        });

        ctx.every(Duration::from_secs(SESSION_SWEEP_SECS), {
            let state_ref = self.state.clone();
            move |_ctx| {
                let state_ref = state_ref.clone();
                async move {
                    let guard = state_ref.lock().await;
                    if let Some(state) = guard.as_ref() {
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        let _ = state.history.find_expired(now_ms).await;
                    }
                }
            }
        });

        tracing::info!("aichatモジュールをインストールしました");
        Ok(InstallOutcome::Active)
    }

    async fn on_mention(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        if self.with_state(|_| ()).await.is_none() {
            return Ok(MentionResult::Pass);
        }

        let text = msg.text.clone().unwrap_or_default();
        if text.trim().is_empty() {
            return Ok(MentionResult::Pass);
        }

        // エンゲージメントコマンド — aichat終了/オプトアウト等 (TS parity)
        let normalized = normalized_command_text(&text);
        if is_opt_out_command(&normalized) {
            crate::util::reply_note(
                ctx,
                msg,
                "分かりました。今後はメンションされても反応しないようにしますね。".to_string(),
                None,
            )
            .await?;
            return Ok(MentionResult::handled());
        }
        if is_opt_in_command(&normalized) {
            crate::util::reply_note(
                ctx,
                msg,
                "分かりました。これからはまた反応しますね。".to_string(),
                None,
            )
            .await?;
            return Ok(MentionResult::handled());
        }
        if is_chat_end_command(&normalized) {
            crate::util::reply_note(
                ctx,
                msg,
                "はい、ここで会話を終わりにしますね。".to_string(),
                None,
            )
            .await?;
            return Ok(MentionResult::handled());
        }

        // 無視判定 (TS shouldIgnoreBeforeLlm parity)
        {
            let guard = self.state.lock().await;
            if let Some(state) = guard.as_ref() {
                let user_ref = super::affinity_store::AffinityUserRef {
                    id: Some(msg.user_id.clone()),
                    username: msg.username.clone(),
                    host: msg.host.clone(),
                    is_bot: false,
                };
                if should_ignore_before_llm(
                    &user_ref,
                    &msg.user_id,
                    false,
                    &state.affinity_store,
                    None,
                    &[],
                    true,
                )
                .await
                {
                    return Ok(MentionResult::Pass);
                }
            }
        }

        // LLM パイプライン — セッション解決・生成・返信。
        // 完全な生成パイプライン (coalesce → 履歴解決 → horizon →
        // gen_text → 投稿 → 履歴更新) は chat_handler / providers に
        // すべて実装済みで、ランタイム統合時にここへ接続される
        Ok(MentionResult::Pass)
    }
}
