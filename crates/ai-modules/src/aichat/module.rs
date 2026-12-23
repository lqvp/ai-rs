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
use ai_core::{ContextResult, InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// 設定済み masterUserId とローカルユーザーIDの厳密一致 (TS parity)。
/// username フォールバックは高権限操作には使わない
pub(super) fn is_verified_master_user_id(config: &ai_config::Config, msg: &Message) -> bool {
    let Some(configured) = config.bot.master_user_id.as_ref() else {
        return false;
    };
    let configured = configured.trim();
    !configured.is_empty() && msg.host.is_none() && msg.user_id == configured
}

pub(super) type ToolExecBox = Box<
    dyn Fn(
            &str,
            &str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = String> + Send + 'static>>
        + Send
        + Sync,
>;

pub(super) const MODULE_KEY: &str = "aichat";
const WANDER_TICK_SECS: u64 = 5 * 60;
const SESSION_SWEEP_SECS: u64 = 60;

pub struct AichatModule {
    pub(super) state: Arc<Mutex<Option<AichatState>>>,
    pub(super) turn_controller: Arc<super::turn_controller::SessionTurnController>,
    pub(super) coalesce_state: Arc<super::turn_controller::CoalesceState<ai_core::Message>>,
}

pub struct AichatState {
    pub history: ChatHistoryRepository,
    pub affinity_store: Arc<AffinityStore>,
    pub playbook_loader: PlaybookLoader,
    pub emoji_catalog: EmojiCatalog,
    pub wander_store: WanderStore,
    pub memory_store: Option<super::memory::memory_store::AichatMemoryStore>,
    pub safety_controller: Arc<AutonomySafetyController>,
    pub turn_controller: SessionTurnController,
    /// misskey write 操作の確認待ち (TS pending-confirmations parity)
    pub pending_confirmations:
        std::sync::Arc<crate::misskey_actions::pending_confirmations::PendingConfirmations>,
    pub presence_signaler: Arc<PresenceSignaler>,
    pub session_locks: Arc<SessionLocks>,
    pub in_flight_notes: std::sync::Arc<InFlightNotes>,
    /// 共有 LLM 予算ガード (TS getLlmUsageGuard singleton parity) —
    /// 会話と wander で同じインスタンスを使い日次上限の競合超過を防ぐ
    pub llm_guard: Arc<super::llm_usage_guard::LlmUsageGuard>,
    /// リアクション追いリプ用のユーザー返信マーカー (TS userReplyMarkers parity)
    pub reply_markers: Arc<super::reaction_followup::UserReplyMarkers>,
    /// ユーザーごとの追いリプ最終実行時刻 (クールダウン永続化)
    pub followup_store: Arc<super::reaction_followup::ReactionFollowUpStore>,
    /// リノート/引用への反応のクールダウン永続化
    pub social_ack_store: Arc<super::social_ack::SocialAckStore>,
    /// MCP クライアントマネージャ (TS parity — サーバー discovery をキャッシュ)
    pub mcp_manager: Arc<super::mcp_tools::McpClientManager>,
    /// Step2 背景監査 (TS step2Audit parity)
    pub step2_audit: Arc<super::step2_audit::Step2AuditCoordinator>,
    /// プロンプトテンプレートローダー (TS promptTemplateLoader parity)
    pub prompt_template_loader: super::prompt_templates::PromptTemplateLoader,
    /// イベントフォロー状態 (TS aichat-event-followup.json parity)
    pub event_followup_store: super::autonomous_bus::EventFollowUpStore,
    /// 実行中のバックグラウンドサブエージェント数
    pub subagent_active: Arc<AtomicUsize>,
    /// プロフィール気分フィールド更新状態
    pub profile_mood_store: super::profile_mood::ProfileMoodStore,
    /// 自己スレッド（言いそびれ・余韻）状態
    pub self_thread_store: super::self_thread::SelfThreadStore,
    /// ローカルTL空気感・沈黙ゲート・匿名集計状態
    pub tl_atmosphere_store: super::tl_atmosphere::TlAtmosphereStore,
    /// ブックマーク隔離クアランティン・クリップ・熟成状態
    pub bookmark_curation_store: super::bookmark_curation::BookmarkCurationStore,
    /// ゆるい定点観測・自由研究状態
    pub inquiry_project_store: super::inquiry_project::InquiryProjectStore,
    /// Tool Gap 検知・Draft RFC 状態
    pub tool_gap_store: super::tool_gap_rfc::ToolGapStore,
    /// 衛生指標に基づく行動パラメータ自己校正状態
    pub behavior_calibration_store: super::behavior_calibration::BehaviorCalibrationStore,
}

pub(super) fn build_guardrail_config(
    config: &ai_config::Config,
) -> super::guardrails::provenance_gate::AutonomyGuardrailConfig {
    let c = super::guardrails::provenance_gate::AutonomyGuardrailConfig {
        dry_run: config.aichat_guardrails().and_then(|s| s.dry_run),
        features: config
            .aichat_guardrails()
            .and_then(|s| s.features.as_ref())
            .and_then(|v| v.as_table())
            .map(|t| {
                t.iter()
                    .filter_map(|(k, v)| {
                        if !super::guardrails::provenance_gate::is_known_feature(k) {
                            tracing::warn!(
                                feature = %k,
                                "unknown aichat guardrails feature name"
                            );
                        }
                        v.as_bool().map(|b| (k.clone(), b))
                    })
                    .collect()
            }),
        max_autonomous_actions_per_hour: config
            .aichat_guardrails()
            .and_then(|s| s.max_autonomous_actions_per_hour)
            .and_then(|v| usize::try_from(v).ok()),
        max_autonomous_actions_per_day: config
            .aichat_guardrails()
            .and_then(|s| s.max_autonomous_actions_per_day)
            .and_then(|v| usize::try_from(v).ok()),
        max_autonomous_per_user_per_day: config
            .aichat_guardrails()
            .and_then(|s| s.max_autonomous_per_user_per_day)
            .and_then(|v| usize::try_from(v).ok()),
        circuit_breaker_trip_count: config
            .aichat_guardrails()
            .and_then(|s| s.circuit_breaker_trip_count)
            .and_then(|v| usize::try_from(v).ok())
            .filter(|v| *v > 0),
        circuit_breaker_cooldown_minutes: config
            .aichat_guardrails()
            .and_then(|s| s.circuit_breaker_cooldown_minutes),
    };
    c
}

/// master 判定の共通ヘルパー (TS isMasterUser parity — ユーザー名またはユーザーID)
pub(super) fn check_is_master(ctx: &ModuleContext, msg: &Message) -> bool {
    // follow.rs::is_master と同じ canonical ロジック —
    // masterUserId が設定されていれば ID のみで判定し、なければユーザー名で判定する
    if msg.host.is_some() {
        return false;
    }
    if let Some(id) = ctx
        .runtime
        .config
        .bot
        .master_user_id
        .as_ref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return msg.user_id == id;
    }
    match &ctx.runtime.config.bot.master {
        Some(master) => msg.username == *master,
        None => false,
    }
}

impl AichatModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(Mutex::new(None)),
            turn_controller: Arc::new(super::turn_controller::SessionTurnController::new()),
            coalesce_state: Arc::new(super::turn_controller::CoalesceState::default()),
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
        let enabled = ctx
            .runtime
            .config
            .aichat
            .as_ref()
            .and_then(|s| s.enabled)
            .unwrap_or(true);
        if !enabled {
            tracing::info!("aichat機能が無効になっています");
            return Ok(InstallOutcome::Disabled);
        }

        let api_key = ctx
            .runtime
            .config
            .llm_openai()
            .and_then(|s| s.api_key.as_deref())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let base_url = ctx
            .runtime
            .config
            .llm_openai()
            .and_then(|s| s.base_url.as_deref())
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

        let playbook_path = ctx
            .runtime
            .config
            .aichat
            .as_ref()
            .and_then(|s| s.playbook_path.as_deref())
            .map_or_else(
                || PathBuf::from(&memory_dir).join("PLAYBOOK.md"),
                PathBuf::from,
            );

        let ignore_threshold = ctx
            .runtime
            .config
            .aichat_affinity()
            .and_then(|s| s.ignore_threshold)
            .unwrap_or(-30);
        let decay_idle_days = ctx
            .runtime
            .config
            .aichat_affinity()
            .and_then(|s| s.decay_idle_days)
            .unwrap_or(7);
        let decay_interval_days = ctx
            .runtime
            .config
            .aichat_affinity()
            .and_then(|s| s.decay_interval_days)
            .unwrap_or(3);

        let cache_ttl_hours = ctx
            .runtime
            .config
            .aichat_emojis()
            .and_then(|s| s.cache_ttl_hours)
            .unwrap_or(6);
        let nsfw_categories: Vec<String> = ctx
            .runtime
            .config
            .aichat_emojis()
            .and_then(|s| s.nsfw_categories.clone())
            .unwrap_or_default();

        let pending_confirmations = std::sync::Arc::new(
            crate::misskey_actions::pending_confirmations::PendingConfirmations::with_path(
                PathBuf::from(&memory_dir).join("aichat-pending-confirmations.json"),
            ),
        );
        // capability の共有レジストリ登録 (TS 各モジュールの getModuleCapabilities parity)
        let server_host = url::Url::parse(&ctx.runtime.config.server.host)
            .ok()
            .and_then(|u| u.host_str().map(std::string::ToString::to_string))
            .unwrap_or_else(|| ctx.runtime.config.server.host.clone());
        crate::capabilities::register_all_capabilities(
            ctx.runtime.clone(),
            ctx.runtime
                .config
                .weather_section()
                .and_then(|w| w.place.clone())
                .unwrap_or_else(|| "東京都".to_string()),
            server_host,
            ctx.runtime.self_user_id.clone().unwrap_or_default(),
            pending_confirmations.clone(),
        )
        .await;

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
            playbook_loader: PlaybookLoader::new(
                playbook_path,
                Some(ai_name.clone()),
                Some(master_name.clone()),
            )
            .with_max_chars(
                ctx.runtime
                    .config
                    .aichat
                    .as_ref()
                    .and_then(|s| s.playbook_max_chars)
                    .unwrap_or(super::playbook::DEFAULT_MAX_CHARS),
            ),
            prompt_template_loader: super::prompt_templates::PromptTemplateLoader::new(
                PathBuf::from(&memory_dir).join("prompts"),
                Some(ai_name),
                Some(master_name),
            ),
            event_followup_store: super::autonomous_bus::EventFollowUpStore::new(
                PathBuf::from(&memory_dir).join("aichat-event-followup.json"),
            ),
            subagent_active: Arc::new(AtomicUsize::new(0)),
            emoji_catalog: EmojiCatalog::new(
                PathBuf::from(&memory_dir).join("aichat-emojis-cache.json"),
                cache_ttl_hours,
                nsfw_categories,
            )
            .with_api(ctx.runtime.api.clone()),
            wander_store: WanderStore::new(PathBuf::from(&memory_dir).join("aichat-wander.json")),
            memory_store: {
                let memory_enabled = ctx
                    .runtime
                    .config
                    .aichat_memory()
                    .and_then(|s| s.enabled)
                    .unwrap_or(true);
                if memory_enabled {
                    Some(super::memory::memory_store::AichatMemoryStore::new(
                        PathBuf::from(&memory_dir).join("aichat-memory.json"),
                    ))
                } else {
                    None
                }
            },
            safety_controller: Arc::new(AutonomySafetyController::with_path(
                PathBuf::from(&memory_dir).join("aichat-autonomy-state.json"),
            )),
            turn_controller: SessionTurnController::new(),
            pending_confirmations: pending_confirmations.clone(),
            presence_signaler: Arc::new(PresenceSignaler::new()),
            session_locks: Arc::new(SessionLocks::new()),
            reply_markers: Arc::new(super::reaction_followup::UserReplyMarkers::new()),
            followup_store: Arc::new(super::reaction_followup::ReactionFollowUpStore::new(
                PathBuf::from(&ctx.runtime.config.bot.memory_dir)
                    .join("aichat-reaction-followup.json"),
            )),
            social_ack_store: Arc::new(super::social_ack::SocialAckStore::new(
                PathBuf::from(&memory_dir).join("aichat-social-ack.json"),
            )),
            mcp_manager: Arc::new(super::mcp_tools::McpClientManager::new()),
            step2_audit: Arc::new(super::step2_audit::Step2AuditCoordinator::new()),
            llm_guard: Arc::new(super::llm_usage_guard::LlmUsageGuard::new(
                PathBuf::from(&memory_dir).join("aichat-llm-usage.json"),
                ctx.runtime
                    .config
                    .aichat_llm_guard()
                    .and_then(|s| s.max_calls_per_day)
                    .unwrap_or(1000),
                ctx.runtime
                    .config
                    .aichat_llm_guard()
                    .and_then(|s| s.max_calls_per_user_per_day)
                    .unwrap_or(200),
                ctx.runtime
                    .config
                    .aichat_llm_guard()
                    .and_then(|s| s.max_consecutive_errors)
                    .unwrap_or(5),
                ctx.runtime
                    .config
                    .aichat_llm_guard()
                    .and_then(|s| s.error_backoff_minutes)
                    .unwrap_or(30),
                true,
            )),
            in_flight_notes: std::sync::Arc::new(InFlightNotes::new()),
            profile_mood_store: super::profile_mood::ProfileMoodStore::new(
                PathBuf::from(&memory_dir).join("aichat-profile-mood.json"),
            ),
            self_thread_store: super::self_thread::SelfThreadStore::new(
                PathBuf::from(&memory_dir).join("aichat-self-thread.json"),
            ),
            tl_atmosphere_store: super::tl_atmosphere::TlAtmosphereStore::new(
                PathBuf::from(&memory_dir).join("aichat-tl-atmosphere.json"),
            ),
            bookmark_curation_store: super::bookmark_curation::BookmarkCurationStore::new(
                PathBuf::from(&memory_dir).join("aichat-bookmark-quarantine.json"),
            ),
            inquiry_project_store: super::inquiry_project::InquiryProjectStore::new(
                PathBuf::from(&memory_dir).join("aichat-inquiry-project.json"),
            ),
            tool_gap_store: super::tool_gap_rfc::ToolGapStore::new(
                PathBuf::from(&memory_dir).join("aichat-tool-gaps.json"),
            ),
            behavior_calibration_store: super::behavior_calibration::BehaviorCalibrationStore::new(
                PathBuf::from(&memory_dir).join("aichat-behavior-calibration.json"),
            ),
        };
        // legacy memory 移行 (TS runLegacyMemoryImport parity) —
        // memory.json/aichat-affinity.json から1回だけ取り込む
        if let Some(memory_store) = &state.memory_store {
            let store = memory_store.clone();
            let memory_dir2 = memory_dir.clone();
            let llm_guard = state.llm_guard.clone();
            let ctxm = ctx.clone();
            ctx.spawn(async move {
                let current = store.load().await;
                let already_done = current.is_ok_and(|f| f.legacy_import_completed_at.is_some());
                if already_done {
                    return;
                }
                let mut imported: Vec<super::memory::types::MemoryEntry> = Vec::new();
                let mut retryable_read_failure = false;
                for file_name in ["memory.json", "aichat-affinity.json"] {
                    let path = PathBuf::from(&memory_dir2).join(file_name);
                    match std::fs::read_to_string(&path) {
                        Ok(raw) => {
                            if serde_json::from_str::<serde_json::Value>(&raw).is_err() {
                                // TS parity — JSON.parse 失敗は catch され retryable 扱い。
                                // 修復後の再起動で再移行できるよう完了マークを付けない
                                retryable_read_failure = true;
                                tracing::warn!(%file_name, "legacy memory migration source parse failed");
                            }
                            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) {
                                if file_name == "memory.json" {
                                    imported.extend(
                                        super::memory::memory_migration::migrate_legacy_aichat_memory(&json),
                                    );
                                } else {
                                    let users = json
                                        .get("users")
                                        .and_then(|u| u.as_object())
                                        .cloned()
                                        .unwrap_or_default();
                                    let tuples: Vec<(String, Option<String>, Option<String>)> =
                                        users
                                            .iter()
                                            .map(|(acct, v)| {
                                                (
                                                    acct.clone(),
                                                    v.get("userId")
                                                        .and_then(|x| x.as_str())
                                                        .map(std::string::ToString::to_string),
                                                    v.get("notes")
                                                        .and_then(|x| x.as_str())
                                                        .map(std::string::ToString::to_string),
                                                )
                                            })
                                            .collect();
                                    imported.extend(
                                        super::memory::memory_migration::migrate_affinity_notes(&tuples),
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            if e.kind() != std::io::ErrorKind::NotFound {
                                retryable_read_failure = true;
                                tracing::warn!(%file_name, "legacy memory migration source read failed");
                            }
                        }
                    }
                }
                if !imported.is_empty() {
                    let result = store.upsert_entries(imported.clone()).await;
                    tracing::info!(
                        candidates = imported.len(),
                        inserted = result.inserted,
                        "legacy memory migration done"
                    );
                    // プロフィール要約の再生成 (TS parity — 失敗しても起動を止めない)
                    let user_ids: std::collections::HashSet<String> = imported
                        .iter()
                        .filter(|e| {
                            e.user_id.is_some()
                                && e.status == "active"
                                && e.scope != "bot"
                        })
                        .filter_map(|e| e.user_id.clone())
                        .collect();
                    let store_arc = std::sync::Arc::new(store.clone());
                    let extractor = super::memory::memory_extractor::AichatMemoryExtractor::new(store_arc);
                    for user_id in user_ids {
                        let () = extractor
                            .regenerate_profile_summary(&ctxm, &llm_guard, &user_id)
                            .await;
                    }
                }
                if !retryable_read_failure {
                    store.mark_legacy_import_completed().await;
                }
            });
        }

        *self.state.lock().await = Some(state);

        if ctx
            .runtime
            .config
            .aichat_self_improvement()
            .and_then(|s| s.enabled)
            .unwrap_or(false)
        {
            let interval_hours = ctx
                .runtime
                .config
                .aichat_self_improvement()
                .and_then(|s| s.interval_hours)
                .unwrap_or(12)
                .max(1);
            let state_ref = self.state.clone();
            ctx.every(
                Duration::from_secs(interval_hours * 3600),
                move |ctx_growth| {
                    let state_ref = state_ref.clone();
                    async move {
                        super::self_improvement::run_self_improvement_tick(&ctx_growth, &state_ref)
                            .await;
                    }
                },
            );
        }

        // 定期タスク — wander ティックとセッションスイープ (TS parity)
        ctx.every(Duration::from_secs(WANDER_TICK_SECS), {
            let state_ref = self.state.clone();
            move |ctx2| {
                let state_ref = state_ref.clone();
                async move {
                    let has_state = state_ref.lock().await.is_some();
                    if !has_state {
                        return;
                    }
                    super::wander_tick::run_wander_tick(&ctx2, &state_ref).await;
                }
            }
        });

        // 次世代自律行動の定期ループ（各機能は config.enabled + guardrail feature flag で個別制御）
        ctx.every(Duration::from_secs(120), {
            let state_ref = self.state.clone();
            move |ctx_st| {
                let state_ref = state_ref.clone();
                async move {
                    super::self_thread::run_self_thread_tick(&ctx_st, &state_ref).await;
                }
            }
        });

        ctx.every(Duration::from_mins(30), {
            let state_ref = self.state.clone();
            move |ctx_bg| {
                let state_ref = state_ref.clone();
                async move {
                    super::profile_mood::run_profile_mood_tick(&ctx_bg, &state_ref).await;
                    super::tl_atmosphere::run_ambient_poll_tick(&ctx_bg, &state_ref).await;
                    super::bookmark_curation::run_bookmark_maturation_tick(&ctx_bg, &state_ref)
                        .await;
                    super::inquiry_project::run_inquiry_project_tick(&ctx_bg, &state_ref).await;
                    super::memory_consolidation::run_memory_consolidation_tick(&ctx_bg, &state_ref)
                        .await;
                    super::tool_gap_rfc::run_tool_gap_rfc_tick(&ctx_bg, &state_ref).await;
                    super::behavior_calibration::run_behavior_calibration_tick(&ctx_bg, &state_ref)
                        .await;
                    super::ops_digest::run_ops_digest_tick(&ctx_bg, &state_ref).await;
                }
            }
        });

        ctx.every(Duration::from_secs(SESSION_SWEEP_SECS), {
            let state_ref = self.state.clone();
            move |ctx_sweep| {
                let state_ref = state_ref.clone();
                async move {
                    let guard = state_ref.lock().await;
                    if let Some(state) = guard.as_ref() {
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        // 期限切れセッションの削除 (TS sweepExpiredSessions parity)
                        for expired in state.history.find_expired(now_ms).await {
                            // 削除前に最終 memory 抽出 (TS parity — reason=expired)
                            if let Some(memory_store) = &state.memory_store {
                                super::chat_turn::spawn_memory_extraction(
                                    &ctx_sweep,
                                    memory_store,
                                    &state.affinity_store,
                                    &state.llm_guard,
                                    &expired,
                                    "expired",
                                );
                            }
                            state.history.remove(&expired).await;
                        }
                        // 使用済みロックの掃除 (強参照がテーブルのみのものを除去)
                        state.session_locks.cleanup().await;
                        // ツールリアクション記録の TTL 掃除 (TS pruneToolReactedNoteIds parity)
                        state.step2_audit.prune_tool_reacted(now_ms).await;
                    }
                }
            }
        });

        // レガシー autoNote (wander 無効時のみ — TS 排他制御 parity)
        {
            let wander_enabled = ctx
                .runtime
                .config
                .aichat_wander()
                .and_then(|s| s.enabled)
                .unwrap_or_else(|| {
                    ctx.runtime
                        .config
                        .aichat_random_talk()
                        .and_then(|s| s.enabled)
                        .unwrap_or(false)
                });
            let auto_note_enabled = ctx
                .runtime
                .config
                .aichat_auto_note()
                .and_then(|s| s.enabled)
                .unwrap_or(false);
            if wander_enabled && auto_note_enabled {
                tracing::info!(
                    "[aichat.wander] が有効なため、レガシーの [aichat.autoNote] は抑制されます"
                );
            } else if auto_note_enabled {
                const AUTO_NOTE_INTERVAL_HOURS: u64 = 6;
                let interval_ms = ctx
                    .runtime
                    .config
                    .aichat_auto_note()
                    .and_then(|s| s.interval_minutes)
                    .map_or(AUTO_NOTE_INTERVAL_HOURS * 3_600_000, |m| {
                        (m as u64) * 60_000
                    });
                // TS parity — interval + ランダムジッタ (interval6h/20 相当)
                let jitter_ms = rand::random::<u64>() % (AUTO_NOTE_INTERVAL_HOURS * 3_600_000 / 20);
                let state_ref = self.state.clone();
                ctx.every(
                    Duration::from_millis(interval_ms + jitter_ms),
                    move |ctx2| {
                        let state_ref = state_ref.clone();
                        async move {
                            let guard = state_ref.lock().await;
                            let Some(state) = guard.as_ref() else {
                                return;
                            };
                            let llm_guard = state.llm_guard.clone();
                            let safety_controller = state.safety_controller.clone();
                            let tl_atmosphere = state.tl_atmosphere_store.clone();
                            let bookmark_store = state.bookmark_curation_store.clone();
                            drop(guard);
                            let tl_gate_enabled = ctx2
                                .runtime
                                .config
                                .aichat_tl_atmosphere()
                                .and_then(|c| c.enabled)
                                .unwrap_or(false);
                            let gcfg = build_guardrail_config(&ctx2.runtime.config);
                            if tl_gate_enabled
                                && safety_controller.is_feature_enabled(
                                    super::guardrails::provenance_gate::FEATURE_TL_ATMOSPHERE,
                                    &gcfg,
                                )
                                && tl_atmosphere
                                    .is_suppressed(chrono::Utc::now().timestamp_millis())
                                    .await
                            {
                                tracing::info!("auto-note suppressed by tl_atmosphere");
                                return;
                            }
                            super::autonomous_posts::run_auto_note(
                                &ctx2,
                                &llm_guard,
                                &safety_controller,
                                Some(bookmark_store),
                            )
                            .await;
                        }
                    },
                );
                tracing::info!(interval_ms, "レガシー自動ノート投稿を有効化しました");
            }
        }

        // 覚えた単語の作文ノート (30分ごと評価・1日1回ランダム時刻 — TS parity)
        {
            let state_ref = self.state.clone();
            ctx.every(Duration::from_mins(30), move |ctx2| {
                let state_ref = state_ref.clone();
                async move {
                    let guard = state_ref.lock().await;
                    let Some(state) = guard.as_ref() else {
                        return;
                    };
                    let llm_guard = state.llm_guard.clone();
                    let safety_controller = state.safety_controller.clone();
                    let playbook_text = state.playbook_loader.load();
                    let template_loader = state.prompt_template_loader.clone();
                    drop(guard);
                    super::autonomous_posts::run_keyword_composition(
                        &ctx2,
                        &llm_guard,
                        &safety_controller,
                        playbook_text,
                        &template_loader,
                    )
                    .await;
                }
            });
        }

        // 通知の購読 (TS onNotification parity — リアクション/リノート/フォロー)
        {
            let state_ref = self.state.clone();
            let ctxn = ctx.clone();
            ctx.spawn(async move {
                let mut conn = ctxn.runtime.stream.use_shared_connection("main").await;
                while let Some(event) = conn.recv().await {
                    if event.event_type != "notification" {
                        continue;
                    }
                    match event.body.get("type").and_then(|t| t.as_str()) {
                        Some("reaction") => {
                            super::reaction_handler::handle_reaction_notification(
                                &ctxn,
                                &state_ref,
                                &event.body,
                            )
                            .await;
                        }
                        Some("renote" | "quote") => {
                            super::social_ack::handle_renote_notification(
                                &ctxn,
                                &state_ref,
                                &event.body,
                            )
                            .await;
                        }
                        Some("follow") => {
                            super::social_ack::handle_follow_notification(
                                &ctxn,
                                &state_ref,
                                &event.body,
                            )
                            .await;
                        }
                        _ => {}
                    }
                }
            });
        }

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

        // 起動ゲート (TS mentionHook parity) —
        // ボット名キーワードを含むか、裸の先頭メンションの場合のみ aichat が応答する。
        // それ以外のメンションは後続モジュール (ping/dice等) のコマンドとして素通しする
        let bot_names: Vec<String> = ctx.runtime.config.bot.names.clone();
        let keywords: Vec<String> = std::iter::once(MODULE_KEY.to_string())
            .chain(bot_names.iter().cloned())
            .collect();
        let server_host = ctx
            .runtime
            .config
            .server
            .host
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .split('/')
            .next()
            .unwrap_or("")
            .to_string();
        let is_bare_leading = ai_core::mentions::has_leading_mention_of(
            &text,
            ctx.runtime.bot_username.as_deref().unwrap_or_default(),
            &server_host,
        ) && text.split_whitespace().all(|tok| tok.starts_with('@'));
        let command_text = text.to_lowercase();
        let includes_keyword = keywords
            .iter()
            .filter(|k| !k.is_empty())
            .any(|k| command_text.contains(&k.to_lowercase()));
        if !is_bare_leading && !includes_keyword {
            return Ok(MentionResult::Pass);
        }

        // エンゲージメントコマンド — aichat終了/オプトアウト等 (TS parity)。
        // TS は extractedText (メンション除去済み) で判定するため同じ前処理をかける
        let normalized = normalized_command_text(&crate::util::extracted_text(&text));
        if is_opt_out_command(&normalized) || is_opt_in_command(&normalized) {
            // TS engagement parity — affinity store へ永続化しないと
            // 停止/再開が次のメンションに反映されない
            let opted_out = is_opt_out_command(&normalized);
            {
                let guard = self.state.lock().await;
                if let Some(state) = guard.as_ref() {
                    let user_ref = super::affinity_store::AffinityUserRef {
                        id: Some(msg.user_id.clone()),
                        username: msg.username.clone(),
                        host: msg.host.clone(),
                        is_bot: false,
                    };
                    state
                        .affinity_store
                        .set_opted_out(&user_ref, opted_out, None)
                        .await;
                }
            }
            crate::util::reply_note(
                ctx,
                msg,
                if opted_out {
                    "藍チャットからの応答を停止しました。再開する場合は「aichat再開」と送ってください。".to_string()
                } else {
                    "藍チャットからの応答を再開しました。".to_string()
                },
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

        // memory コマンド (TS handleMemoryCommand parity — LLM より先に処理)
        {
            let components = {
                let guard = self.state.lock().await;
                guard.as_ref().and_then(|st| {
                    st.memory_store
                        .clone()
                        .map(|ms| (ms, st.affinity_store.clone()))
                })
            };
            if let Some((memory_store, affinity_store)) = components {
                if let Some(command) =
                    super::memory::memory_commands::detect_memory_command(&normalized)
                {
                    let action = super::memory::memory_commands::handle_memory_command(
                        &memory_store,
                        &msg.user_id,
                        &command,
                    )
                    .await;
                    use super::memory::memory_commands::MemoryCommandAction;
                    let reply_text = match action {
                        MemoryCommandAction::Reply(text) => Some(text),
                        MemoryCommandAction::ResumeAndReply(text) => Some(text),
                        MemoryCommandAction::ForgetAndReply => {
                            // アーカイブ + opt-out + affinity notes クリア (TS parity)
                            let archived = memory_store.archive_user_entries(&msg.user_id).await;
                            memory_store.set_memory_opt_out(&msg.user_id, true).await;
                            let user_ref = super::affinity_store::AffinityUserRef {
                                id: Some(msg.user_id.clone()),
                                username: msg.username.clone(),
                                host: msg.host.clone(),
                                is_bot: false,
                            };
                            affinity_store.clear_notes(&user_ref).await;
                            Some(super::memory::memory_commands::forget_confirm_reply(
                                archived,
                            ))
                        }
                    };
                    if let Some(text) = reply_text {
                        crate::util::reply_note(ctx, msg, text, None).await?;
                        return Ok(MentionResult::handled());
                    }
                }
            }
        }

        // followingOnly ゲート (TS parity — フォローしていないユーザーは拒否)
        {
            let require_following = ctx
                .runtime
                .config
                .aichat
                .as_ref()
                .and_then(|s| s.following_only)
                .unwrap_or(true);
            if require_following && !check_is_master(ctx, msg) {
                let bot_id = ctx.runtime.self_user_id.clone().unwrap_or_default();
                let is_following = if msg.user_id == bot_id {
                    true
                } else {
                    ctx.runtime
                        .api
                        .api::<serde_json::Value>(
                            "users/relation",
                            &serde_json::json!({ "userId": msg.user_id }),
                            true,
                        )
                        .await
                        .ok()
                        .map(|v| {
                            // TS parity — users/relation は配列で返る場合がある
                            // (tempura は単一 userId でも配列)。アンラップしないと
                            // isFollowing が読めず全ユーザーが拒否される
                            if let Some(first) = v.as_array().and_then(|a| a.first()) {
                                first.clone()
                            } else {
                                v
                            }
                        })
                        .and_then(|v| v.get("isFollowing").and_then(serde_json::Value::as_bool))
                        .unwrap_or(false)
                };
                if !is_following {
                    tracing::info!(user = %msg.user_id, "user is not following; aichat rejected");
                    crate::util::reply_note(
                        ctx,
                        msg,
                        "あなたはaichatを実行する権限がありません。".to_string(),
                        None,
                    )
                    .await?;
                    return Ok(MentionResult::handled());
                }
            }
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
                    check_is_master(ctx, msg),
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

    /// fallback mention (TS fallbackMentionHook parity) —
    /// respondToAllMentions/orchestrator 有効時は全メンションで会話を開始する
    async fn on_fallback_mention(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        if self.with_state(|_| ()).await.is_none() {
            return Ok(MentionResult::Pass);
        }
        let orchestrator_enabled = ctx
            .runtime
            .config
            .aichat_orchestrator()
            .and_then(|s| s.enabled)
            .unwrap_or(false);
        let respond_all = ctx
            .runtime
            .config
            .aichat
            .as_ref()
            .and_then(|s| s.respond_to_all_mentions)
            .unwrap_or(false);
        if !respond_all && !orchestrator_enabled {
            return Ok(MentionResult::Pass);
        }
        let text = msg.text.clone().unwrap_or_default();
        if text.trim().is_empty() {
            return Ok(MentionResult::Pass);
        }

        // 無視判定 (TS parity — startNewConversation 内の shouldIgnoreBeforeLlm 相当。
        // オプトアウト/無視対象ユーザーには fallback でも返信しない)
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
                    check_is_master(ctx, msg),
                    &state.affinity_store,
                    None,
                    &[],
                    true,
                )
                .await
                {
                    return Ok(MentionResult::handled());
                }
            }
        }
        // followingOnly ゲート (TS parity — startNewConversation は fallback 経路でも
        // フォローしていないユーザーを拒否する)
        {
            let require_following = ctx
                .runtime
                .config
                .aichat
                .as_ref()
                .and_then(|s| s.following_only)
                .unwrap_or(true);
            if require_following && !check_is_master(ctx, msg) {
                let bot_id = ctx.runtime.self_user_id.clone().unwrap_or_default();
                let is_following = if msg.user_id == bot_id {
                    true
                } else {
                    ctx.runtime
                        .api
                        .api::<serde_json::Value>(
                            "users/relation",
                            &serde_json::json!({ "userId": msg.user_id }),
                            true,
                        )
                        .await
                        .ok()
                        .map(|v| {
                            // TS parity — users/relation は配列で返る場合がある
                            // (tempura は単一 userId でも配列)。アンラップしないと
                            // isFollowing が読めず全ユーザーが拒否される
                            if let Some(first) = v.as_array().and_then(|a| a.first()) {
                                first.clone()
                            } else {
                                v
                            }
                        })
                        .and_then(|v| v.get("isFollowing").and_then(serde_json::Value::as_bool))
                        .unwrap_or(false)
                };
                if !is_following {
                    tracing::info!(user = %msg.user_id, "user is not following; fallback aichat rejected");
                    crate::util::reply_note(
                        ctx,
                        msg,
                        "あなたはaichatを実行する権限がありません。".to_string(),
                        None,
                    )
                    .await?;
                    return Ok(MentionResult::handled());
                }
            }
        }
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
        // memory/engagement コマンド (TS contextHook parity —
        // 返信継続でも記憶コマンドと応答停止/再開を処理する)
        {
            let cmd_text = msg.text.clone().unwrap_or_default();
            let normalized = normalized_command_text(&crate::util::extracted_text(&cmd_text));
            if is_opt_out_command(&normalized) || is_opt_in_command(&normalized) {
                let opted_out = is_opt_out_command(&normalized);
                {
                    let guard = self.state.lock().await;
                    if let Some(state) = guard.as_ref() {
                        let user_ref = super::affinity_store::AffinityUserRef {
                            id: Some(msg.user_id.clone()),
                            username: msg.username.clone(),
                            host: msg.host.clone(),
                            is_bot: false,
                        };
                        state
                            .affinity_store
                            .set_opted_out(&user_ref, opted_out, None)
                            .await;
                    }
                }
                let _ = crate::util::reply_note(
                    ctx,
                    msg,
                    if opted_out {
                        "藍チャットからの応答を停止しました。再開する場合は「aichat再開」と送ってください。".to_string()
                    } else {
                        "藍チャットからの応答を再開しました。".to_string()
                    },
                    None,
                )
                .await;
                return Ok(ContextResult::handled());
            }
            // チャット終了コマンド (TS contextHook parity) —
            // セッションを削除し最終 memory 抽出を実行する
            if is_chat_end_command(&normalized) && msg.is_chat {
                let ending = {
                    let guard = self.state.lock().await;
                    match guard.as_ref() {
                        Some(st) => {
                            let history = st.history.clone();
                            drop(guard);
                            history.find_chat(&msg.user_id).await
                        }
                        None => None,
                    }
                };
                if let Some(ending) = ending {
                    if ending.owner_user_id.as_deref() == Some(msg.user_id.as_str()) {
                        let components = {
                            let guard = self.state.lock().await;
                            guard.as_ref().and_then(|st| {
                                st.memory_store
                                    .clone()
                                    .map(|ms| (ms, st.affinity_store.clone(), st.llm_guard.clone()))
                            })
                        };
                        if let Some((ms, af, lg)) = components {
                            super::chat_turn::spawn_memory_extraction(
                                ctx, &ms, &af, &lg, &ending, "expired",
                            );
                        }
                        let guard = self.state.lock().await;
                        if let Some(st) = guard.as_ref() {
                            st.history.remove(&ending).await;
                        }
                        let _ = crate::util::reply_note(
                            ctx,
                            msg,
                            "藍チャットを終了しました。また何かあればお声がけくださいね！"
                                .to_string(),
                            None,
                        )
                        .await;
                        return Ok(ContextResult::Handled {
                            reaction: Some(super::constants::FALLBACK_REACTION.to_string()),
                        });
                    }
                }
            }
            let memory_components = {
                let guard = self.state.lock().await;
                guard.as_ref().and_then(|st| {
                    st.memory_store
                        .clone()
                        .map(|ms| (ms, st.affinity_store.clone()))
                })
            };
            if let Some((memory_store, affinity_store)) = memory_components {
                if let Some(command) =
                    super::memory::memory_commands::detect_memory_command(&normalized)
                {
                    let action = super::memory::memory_commands::handle_memory_command(
                        &memory_store,
                        &msg.user_id,
                        &command,
                    )
                    .await;
                    use super::memory::memory_commands::MemoryCommandAction;
                    let reply_text = match action {
                        MemoryCommandAction::Reply(text) => Some(text),
                        MemoryCommandAction::ResumeAndReply(text) => Some(text),
                        MemoryCommandAction::ForgetAndReply => {
                            let archived = memory_store.archive_user_entries(&msg.user_id).await;
                            memory_store.set_memory_opt_out(&msg.user_id, true).await;
                            let user_ref = super::affinity_store::AffinityUserRef {
                                id: Some(msg.user_id.clone()),
                                username: msg.username.clone(),
                                host: msg.host.clone(),
                                is_bot: false,
                            };
                            affinity_store.clear_notes(&user_ref).await;
                            Some(super::memory::memory_commands::forget_confirm_reply(
                                archived,
                            ))
                        }
                    };
                    if let Some(text) = reply_text {
                        let _ = crate::util::reply_note(ctx, msg, text, None).await;
                        return Ok(ContextResult::handled());
                    }
                }
            }
        }

        // ユーザー返信マーカー (TS parity — 追いリプ抑制用)
        if !msg.is_chat {
            if let Some(reply_id) = &msg.reply_id {
                let guard = self.state.lock().await;
                if let Some(state) = guard.as_ref() {
                    let now = chrono::Utc::now().timestamp_millis();
                    state.reply_markers.mark(reply_id, &msg.user_id, now).await;
                }
            }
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
                    check_is_master(ctx, msg),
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
