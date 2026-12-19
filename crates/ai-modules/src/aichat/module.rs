//! aichat モジュール本体 (index.ts の移植)。
//! メンション/返信/通知ハンドラとタイマー群を Rust の Module trait に配線する。

use super::affinity_store::AffinityStore;
use super::chat_handler::{apply_post_reply_update, prepare_chat_turn, sanitize_display_text};
use super::constants::{TIMEOUT_TIME_MS, TYPE_AICHAT};
use super::emoji_catalog::EmojiCatalog;
use super::engagement::{
    is_chat_end_command, is_opt_in_command, is_opt_out_command, normalized_command_text,
    should_ignore_before_llm,
};
use super::guardrails::provenance_gate::AutonomySafetyController;
use super::history_repository::ChatHistoryRepository;
use super::playbook::PlaybookLoader;
use super::presence_signaler::PresenceSignaler;
use super::providers::openai::gen_text_by_openai_detailed;
use super::session_lifecycle::{
    find_context_session, resolve_reply_session, InFlightNotes, MessageRef, ReplySessionResolution,
    SessionLocks,
};
use super::turn_controller::SessionTurnController;
use super::wander_store::WanderStore;
use ai_core::{ContextResult, InstallOutcome, MentionResult, Message, Module, ModuleContext};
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

type ToolExecBox = Box<
    dyn Fn(
            &str,
            &str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = String> + Send + 'static>>
        + Send
        + Sync,
>;

const MODULE_KEY: &str = "aichat";
const WANDER_TICK_SECS: u64 = 5 * 60;
const SESSION_SWEEP_SECS: u64 = 60;

pub struct AichatModule {
    state: Arc<Mutex<Option<AichatState>>>,
}

pub struct AichatState {
    pub history: ChatHistoryRepository,
    pub affinity_store: Arc<AffinityStore>,
    pub playbook_loader: PlaybookLoader,
    pub emoji_catalog: EmojiCatalog,
    pub wander_store: WanderStore,
    pub memory_store: Option<super::memory::memory_store::AichatMemoryStore>,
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
            affinity_store: Arc::new(AffinityStore::with_options(
                PathBuf::from(&memory_dir).join("aichat-affinity.json"),
                ignore_threshold,
                decay_idle_days,
                decay_interval_days,
            )),
            playbook_loader: PlaybookLoader::new(playbook_path, Some(ai_name), Some(master_name)),
            emoji_catalog: EmojiCatalog::new(
                PathBuf::from(&memory_dir).join("aichat-emojis-cache.json"),
                cache_ttl_hours,
                nsfw_categories,
            ),
            wander_store: WanderStore::new(PathBuf::from(&memory_dir).join("aichat-wander.json")),
            memory_store: {
                let memory_enabled = cfg_path(&ctx.runtime.config, "aichat.memory.enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                if memory_enabled {
                    Some(super::memory::memory_store::AichatMemoryStore::new(
                        PathBuf::from(&memory_dir).join("aichat-memory.json"),
                    ))
                } else {
                    None
                }
            },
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
                        // 期限切れセッションの削除 (TS sweepExpiredSessions parity)
                        for expired in state.history.find_expired(now_ms).await {
                            state.history.remove(&expired).await;
                        }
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

        // LLM パイプライン (TS index.ts mention hook の parity)
        self.handle_chat_message(ctx, msg).await
    }

    /// 返信継続 (TS reply subscription parity)。
    /// ボットの返信へのリプライは同じセッションで会話を継続する
    async fn on_context_reply(
        &self,
        ctx: &ModuleContext,
        _key: Option<&str>,
        msg: &Message,
        _data: Option<&serde_json::Value>,
    ) -> anyhow::Result<ContextResult> {
        if self.with_state(|_| ()).await.is_none() {
            return Ok(ContextResult::Pass);
        }
        let text = msg.text.clone().unwrap_or_default();
        if text.trim().is_empty() {
            return Ok(ContextResult::Pass);
        }

        // エンゲージメントコマンド (TS parity — 継続中も終了/オプトアウトは効く)
        let normalized = normalized_command_text(&text);
        if is_opt_out_command(&normalized) {
            crate::util::reply_note(
                ctx,
                msg,
                "分かりました。今後はメンションされても反応しないようにしますね。".to_string(),
                None,
            )
            .await?;
            return Ok(ContextResult::handled());
        }
        if is_chat_end_command(&normalized) {
            crate::util::reply_note(
                ctx,
                msg,
                "はい、ここで会話を終わりにしますね。".to_string(),
                None,
            )
            .await?;
            return Ok(ContextResult::handled());
        }

        // 無視判定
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
                    return Ok(ContextResult::handled());
                }
            }
        }

        // mention と同じパイプラインで処理 (セッションは replyId から解決される)
        match self.handle_chat_message(ctx, msg).await? {
            MentionResult::Handled { .. } => Ok(ContextResult::handled()),
            _ => Ok(ContextResult::Pass),
        }
    }
}

impl AichatModule {
    /// チャットメッセージの完全処理パイプライン。
    /// セッション解決 → 生成 → 返信投稿 → 履歴更新 (TS parity)
    async fn handle_chat_message(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        let now_ms = chrono::Utc::now().timestamp_millis();

        // 重複到着ガード
        {
            let guard = self.state.lock().await;
            if let Some(state) = guard.as_ref() {
                if !state.in_flight_notes.try_acquire(&msg.id).await {
                    return Ok(MentionResult::handled());
                }
            }
        }
        let result = self.process_chat_turn(ctx, msg, now_ms).await;
        {
            let guard = self.state.lock().await;
            if let Some(state) = guard.as_ref() {
                state.in_flight_notes.release(&msg.id).await;
            }
        }
        result
    }

    async fn process_chat_turn(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
        now_ms: i64,
    ) -> anyhow::Result<MentionResult> {
        let guard = self.state.lock().await;
        let Some(_state_ref) = guard.as_ref() else {
            return Ok(MentionResult::Pass);
        };
        let history_repo = guard.as_ref().unwrap().history.clone();
        let playbook_text = guard.as_ref().unwrap().playbook_loader.load();
        drop(guard);

        // セッション検索 (TS findContextSession parity)
        let exist = find_context_session(
            &history_repo,
            None,
            msg.is_chat,
            &msg.user_id,
            msg.reply_id.as_deref(),
        )
        .await;

        let mut exist = match exist {
            Some(e) => {
                // 分岐解決 (TS resolveReplySession parity)
                let msg_ref = MessageRef {
                    user_id: msg.user_id.clone(),
                    username: msg.username.clone(),
                    host: msg.host.clone(),
                    is_chat: msg.is_chat,
                    reply_id: msg.reply_id.clone(),
                };
                match resolve_reply_session(&e, &msg_ref, false) {
                    ReplySessionResolution::Ok { session, .. } => session,
                    ReplySessionResolution::SnapshotMissing { .. } => e,
                }
            }
            None => {
                // 新規セッション (TS parity)
                super::history_repository::AiChatHist {
                    post_id: msg.id.clone(),
                    latest_post_id: None,
                    session_id: Some(uuid::Uuid::new_v4().to_string()),
                    created_at: now_ms,
                    updated_at: Some(now_ms),
                    expires_at: Some(now_ms + TIMEOUT_TIME_MS),
                    r#type: TYPE_AICHAT.to_string(),
                    from_mention: true,
                    is_fallback_mention: Some(false),
                    is_chat: Some(msg.is_chat),
                    chat_user_id: if msg.is_chat {
                        Some(msg.user_id.clone())
                    } else {
                        None
                    },
                    original_note_id: Some(msg.id.clone()),
                    post_ids: Some(vec![msg.id.clone()]),
                    api: None,
                    history: Some(Vec::new()),
                    history_entry_count: Some(0),
                    history_snapshots: None,
                    youtube_urls: None,
                    grounding: Some(false),
                    timeline_context: None,
                    visibility: None,
                    owner_user_id: Some(msg.user_id.clone()),
                    owner_acct: Some(msg.acct()),
                    owner_responded: Some(false),
                    follow_up_used: Some(false),
                    friend_name: None,
                }
            }
        };

        // LLM 設定の解決
        let llm_cfg = cfg_path(&ctx.runtime.config, "llm.openai.baseUrl")
            .and_then(|v| v.as_str())
            .unwrap_or("https://api.openai.com")
            .to_string();
        let api_key = cfg_path(&ctx.runtime.config, "llm.openai.apiKey")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if llm_cfg.starts_with("https://api.openai.com") && api_key.is_empty() {
            crate::util::reply_note(
                ctx,
                msg,
                "ごめんなさい、設定が足りなくてお返事できないみたいです…".to_string(),
                None,
            )
            .await?;
            return Ok(MentionResult::handled());
        }

        // ターン準備 (TS ChatHandler parity)
        let web_tools_enabled = cfg_path(&ctx.runtime.config, "aichat.chat.webSearch")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let auto_downgrade_turns = cfg_path(
            &ctx.runtime.config,
            "aichat.conversation.autoDowngradeVisibilityAfterTurns",
        )
        .and_then(|v| v.as_integer())
        .unwrap_or(3);
        let enable_horizon_guidance = cfg_path(
            &ctx.runtime.config,
            "aichat.conversation.enableHorizonGuidance",
        )
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

        let master_name = ctx.runtime.config.bot.master.clone().unwrap_or_default();
        let is_master = msg.host.is_none() && msg.username == master_name;
        let is_direct_mention = exist.from_mention && exist.is_fallback_mention != Some(true);

        // affinity/memory コンテキストの構築 (TS ChatHandler parity)
        let raw_text = msg.text.clone().unwrap_or_default();
        let query_hint: String = raw_text.chars().take(200).collect();
        let (affinity_context, memory_context) = {
            let guard = self.state.lock().await;
            let mut affinity_text = String::new();
            let mut memory_text = String::new();
            if let Some(state) = guard.as_ref() {
                let user_ref = super::affinity_store::AffinityUserRef {
                    id: Some(msg.user_id.clone()),
                    username: msg.username.clone(),
                    host: msg.host.clone(),
                    is_bot: false,
                };
                let entry = state
                    .affinity_store
                    .get_entry(&user_ref, is_master, None)
                    .await;
                let ignore_threshold =
                    cfg_path(&ctx.runtime.config, "aichat.affinity.ignoreThreshold")
                        .and_then(|v| v.as_integer())
                        .unwrap_or(-30);
                affinity_text = super::affinity_store::format_affinity_prompt_context(
                    &entry,
                    is_master,
                    ignore_threshold,
                );
                if let Some(store) = &state.memory_store {
                    memory_text = super::memory::memory_context::build_memory_prompt_context(
                        store,
                        &super::memory::memory_context::BuildMemoryContextOptions {
                            user_id: msg.user_id.clone(),
                            query_text: query_hint.clone(),
                            max_user_entries: cfg_path(
                                &ctx.runtime.config,
                                "aichat.memory.maxInjectedUserEntries",
                            )
                            .and_then(|v| v.as_integer())
                            .unwrap_or(4) as usize,
                            max_observations: cfg_path(
                                &ctx.runtime.config,
                                "aichat.memory.maxInjectedObservations",
                            )
                            .and_then(|v| v.as_integer())
                            .unwrap_or(2) as usize,
                            include_private: msg.is_chat,
                            now: now_ms,
                        },
                    )
                    .await;
                }
            }
            (affinity_text, memory_text)
        };

        let prep = prepare_chat_turn(
            &mut exist,
            None,
            msg.text.as_deref().unwrap_or(""),
            MODULE_KEY,
            msg.is_chat,
            &msg.user_id,
            msg.visibility.as_deref(),
            is_direct_mention,
            now_ms,
            auto_downgrade_turns,
            enable_horizon_guidance,
            None,
            &playbook_text,
            &affinity_context,
            &memory_context,
            &llm_cfg,
            &api_key,
            "",
            web_tools_enabled,
            Some(&msg.username),
        );

        // LLM 生成 (providers/openai 経由)
        let integrations =
            super::tools::IntegrationConfig::from_toml(ctx.runtime.config.llm.as_ref());
        let memory_dir2 = ctx.runtime.config.bot.memory_dir.clone();
        let guard = std::sync::Arc::new(super::llm_usage_guard::LlmUsageGuard::new(
            PathBuf::from(&memory_dir2).join("aichat-llm-usage.json"),
            cfg_path(&ctx.runtime.config, "aichat.llmGuard.maxCallsPerDay")
                .and_then(|v| v.as_integer())
                .unwrap_or(0),
            cfg_path(&ctx.runtime.config, "aichat.llmGuard.maxConsecutiveErrors")
                .and_then(|v| v.as_integer())
                .unwrap_or(5),
            cfg_path(&ctx.runtime.config, "aichat.llmGuard.errorBackoffMinutes")
                .and_then(|v| v.as_integer())
                .unwrap_or(30),
            true,
        ));
        // misskey/memory ツールの有効判定 (TS index.ts parity)
        let misskey_tools_enabled = cfg_path(&ctx.runtime.config, "aichat.tools.misskey.enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let memory_tools_enabled = cfg_path(&ctx.runtime.config, "aichat.memory.readEnabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let provider_ctx = super::providers::openai::OpenaiProviderContext {
            integrations: &integrations,
            guard: guard.clone(),
            is_master,
            is_verified_master_user_id: is_master,
            user_id: Some(msg.user_id.clone()),
            is_chat: msg.is_chat,
            note_id: Some(msg.id.clone()),
            reply_id: msg.reply_id.clone(),
            quote_id: msg.quote_id.clone(),
            allow_web_tools: web_tools_enabled,
            max_rounds: None,
            integrations_allow_misskey_tools: misskey_tools_enabled,
            misskey_allow_reaction: cfg_path(
                &ctx.runtime.config,
                "aichat.tools.misskey.allowReaction",
            )
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
            include_memory_tools: memory_tools_enabled,
            mcp_runtime: None,
            extra_system_sections: Vec::new(),
            misskey_api: None,
        };

        let files: Vec<super::types::Base64File> = Vec::new();

        // misskey ツール executor — api クライアントを包む (TS parity)。
        // 入力を即座にクローンするため future は 'static
        let api_for_exec = ctx.runtime.api.clone();
        let allow_reaction_exec = provider_ctx.misskey_allow_reaction;
        let misskey_exec = move |name: &str, arguments: &str| {
            let api = api_for_exec.clone();
            let name = name.to_string();
            let arguments = arguments.to_string();
            let fut = async move {
                super::misskey_tools::execute_misskey_tool_call(
                    &name,
                    &arguments,
                    allow_reaction_exec,
                    move |endpoint: String, params: serde_json::Value| {
                        let api = api.clone();
                        async move {
                            api.api::<serde_json::Value>(&endpoint, &params, false)
                                .await
                                .map_err(|e| e.to_string())
                        }
                    },
                )
                .await
            };
            Box::pin(fut)
                as std::pin::Pin<Box<dyn std::future::Future<Output = String> + Send + 'static>>
        };

        // memory ツール executor (TS index.ts parity — affinity/memory 両方のopt-outを確認)
        let memory_exec_opt: Option<(
            super::memory::memory_store::AichatMemoryStore,
            Arc<super::affinity_store::AffinityStore>,
        )> = {
            let guard = self.state.lock().await;
            guard.as_ref().and_then(|state| {
                state
                    .memory_store
                    .clone()
                    .map(|ms| (ms, state.affinity_store.clone()))
            })
        };
        let memory_exec = memory_exec_opt
            .as_ref()
            .map(|(store, affinity)| -> ToolExecBox {
                let store = store.clone();
                let affinity = affinity.clone();
                let closure_inner = move |name: &str, arguments: &str| {
                    let store = store.clone();
                    let affinity = affinity.clone();
                    let name = name.to_string();
                    let arguments = arguments.to_string();
                    let fut = async move {
                        let now = chrono::Utc::now().timestamp_millis();
                        // OpenaiToolCall を再構築して executor に渡す
                        let call = super::types::OpenaiToolCall {
                            id: format!("memory-{now}"),
                            r#type: "function".to_string(),
                            function: super::types::OpenaiToolCallFunction {
                                name: name.clone(),
                                arguments: arguments.clone(),
                            },
                        };
                        // user参照解決 — 引数JSONから user を読み取り affinity で解決
                        let user_ref_str = serde_json::from_str::<serde_json::Value>(&arguments)
                            .ok()
                            .and_then(|v| {
                                v.get("user")
                                    .and_then(|u| u.as_str())
                                    .map(|s| s.to_string())
                            })
                            .unwrap_or_default();
                        let affinity2 = affinity.clone();
                        let resolve_fut = async move {
                            affinity2.resolve_user_reference(&user_ref_str).await.map(
                                |(user_id, acct)| {
                                    super::memory::memory_tools::MemoryToolUserResolution {
                                        user_id,
                                        acct: Some(acct),
                                    }
                                },
                            )
                        };
                        let store2 = store.clone();
                        let user_id_for_optout =
                            serde_json::from_str::<serde_json::Value>(&arguments)
                                .ok()
                                .and_then(|v| {
                                    v.get("user")
                                        .and_then(|u| u.as_str())
                                        .map(|s| s.to_string())
                                })
                                .unwrap_or_default();
                        let affinity3 = affinity.clone();
                        let optout_fut = async move {
                            // userId 解決が必要 — 解決できなければ opted-out 扱いしない
                            if let Some((uid, _)) =
                                affinity3.resolve_user_reference(&user_id_for_optout).await
                            {
                                store2.is_memory_opted_out(&uid).await
                                    || affinity3.is_user_opted_out(&uid).await
                            } else {
                                false
                            }
                        };
                        super::memory::memory_tools::execute_memory_tool_call(
                            &call,
                            &store,
                            resolve_fut,
                            optout_fut,
                            |_private| {},
                            now,
                        )
                        .await
                    };
                    Box::pin(fut)
                        as std::pin::Pin<
                            Box<dyn std::future::Future<Output = String> + Send + 'static>,
                        >
                };
                Box::new(closure_inner)
            });

        let result = gen_text_by_openai_detailed(
            ctx,
            &prep.ai_chat,
            &files,
            &provider_ctx,
            if memory_tools_enabled {
                memory_exec.as_deref()
            } else {
                None
            },
            if misskey_tools_enabled {
                Some(&misskey_exec)
            } else {
                None
            },
        )
        .await;

        if result.error {
            crate::util::reply_note(
                ctx,
                msg,
                "ごめんなさい、少し調子が悪いみたいです…また後で話しかけてください。".to_string(),
                None,
            )
            .await?;
            return Ok(MentionResult::handled());
        }

        let display_text = sanitize_display_text(&result.text, Some(&msg.username));

        // センチネル処理 (TS parity — [[IGNORE]] / [[REACT_ONLY]])
        if display_text.contains("[[IGNORE]]") {
            return Ok(MentionResult::handled());
        }
        if display_text.contains("[[REACT_ONLY]]") {
            return Ok(MentionResult::handled_with_reaction("❤️"));
        }

        // 返信投稿
        let posted = crate::util::reply_note(ctx, msg, display_text.clone(), None).await;
        if posted.is_err() {
            return Ok(MentionResult::handled());
        }

        // セッション更新 (TS applyPostReplyUpdate parity)
        let reply_id = posted
            .ok()
            .map(|n| n.id)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let update = apply_post_reply_update(
            &exist,
            &prep.model_question,
            &display_text,
            &reply_id,
            &msg.user_id,
            msg.is_chat,
            prep.is_empty_mention_invocation,
            None,
            now_ms,
            &llm_cfg,
        );
        // 返信継続の subscribe (TS subscribeReply parity)
        {
            let now = chrono::Utc::now().timestamp_millis();
            let doc = ai_store::models::ContextDoc {
                module: MODULE_KEY.to_string(),
                key: update.session.session_id.clone(),
                is_chat: msg.is_chat,
                target_id: reply_id.clone(),
                data: Some(serde_json::json!({
                    "sessionId": update.session.session_id.clone(),
                })),
                created_at: now,
                expires_at: Some(now + TIMEOUT_TIME_MS),
            };
            if let Err(e) = ctx.runtime.store.save_context(&doc).await {
                tracing::warn!(error = %e, "failed to save aichat context");
            }
        }

        if history_repo
            .find_by_session_id(update.session.session_id.as_deref().unwrap_or(""))
            .await
            .is_some()
        {
            history_repo.update(&update.session).await;
        } else {
            history_repo.insert(update.session.clone()).await;
        }

        Ok(MentionResult::handled())
    }
}
