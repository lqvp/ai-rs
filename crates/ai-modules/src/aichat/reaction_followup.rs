//! reaction-followup.ts の移植。リアクションへの自律フォローアップ。
//! ゲート判定・状態永続化・返信マーカーまで TS parity。

use super::json_file_store::JsonFileStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

pub const RESTRICTED_VISIBILITIES: [&str; 3] = ["home", "specified", "followers"];
/// 会話終了シグナルとみなすリアクション (TS parity)
pub const CONVERSATION_ENDER_REACTIONS: [&str; 5] = ["👍", "👌", "✅", "👀", "like"];
const USER_REPLY_MARKER_TTL_MS: i64 = 60 * 60 * 1000;

pub fn reaction_followup_template_name(invited_only: bool) -> &'static str {
    if invited_only {
        "reaction-followup"
    } else {
        "reaction-followup-legacy"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactionFollowUpState {
    pub version: i64,
    #[serde(rename = "userLastFollowUpAt", default)]
    pub user_last_follow_up_at: HashMap<String, i64>,
}

fn create_default_state() -> ReactionFollowUpState {
    ReactionFollowUpState {
        version: 1,
        user_last_follow_up_at: HashMap::new(),
    }
}

fn normalize_state(raw: serde_json::Value) -> ReactionFollowUpState {
    serde_json::from_value(raw).unwrap_or_else(|_| create_default_state())
}

pub struct ReactionFollowUpStore {
    store: Arc<JsonFileStore<ReactionFollowUpState>>,
}

impl ReactionFollowUpStore {
    pub fn new(file_path: PathBuf) -> Self {
        Self {
            store: Arc::new(JsonFileStore::new(
                file_path,
                create_default_state,
                normalize_state,
                false,
            )),
        }
    }

    pub async fn last_follow_up_at(&self, user_id: &str) -> Option<i64> {
        self.store
            .load()
            .await
            .ok()
            .and_then(|s| s.user_last_follow_up_at.get(user_id).copied())
    }

    pub(super) async fn is_on_cooldown(
        &self,
        user_id: &str,
        config: Option<&ai_config::AichatReactionFollowUp>,
    ) -> bool {
        let cooldown_ms = config.and_then(|s| s.user_cooldown_minutes).unwrap_or(360) * 60_000;
        self.last_follow_up_at(user_id)
            .await
            .is_some_and(|last| chrono::Utc::now().timestamp_millis() - last < cooldown_ms)
    }

    pub async fn record_follow_up_at(&self, user_id: &str, now_ms: i64) {
        let user_id = user_id.to_string();
        let _ = self
            .store
            .update(|state| {
                state.user_last_follow_up_at.insert(user_id.clone(), now_ms);
                ((), true)
            })
            .await;
    }
}

pub struct ReactionFollowUpConfig {
    pub enabled: bool,
    pub min_affinity: i64,
    pub probability: f64,
    pub delay_seconds: i64,
    pub user_cooldown_minutes: i64,
    pub note_max_age_minutes: i64,
}

impl Default for ReactionFollowUpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_affinity: 0,
            probability: 1.0,
            delay_seconds: 30,
            user_cooldown_minutes: 360,
            note_max_age_minutes: 30,
        }
    }
}

/// LLM判定結果のパース (TS parseReactionFollowUpDecision parity)
pub fn parse_reaction_follow_up_decision(obj: &serde_json::Value) -> (bool, Option<String>) {
    let should_reply = obj
        .get("shouldReply")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let text = if should_reply {
        obj.get("text")
            .and_then(|t| t.as_str())
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    } else {
        None
    };
    (should_reply && text.is_some(), text)
}

/// ユーザーの返信マーカー (リアクションフォロー抑制用 — TS userReplyMarkers parity)
pub struct UserReplyMarkers {
    inner: Mutex<HashMap<String, i64>>,
}

impl Default for UserReplyMarkers {
    fn default() -> Self {
        Self::new()
    }
}

impl UserReplyMarkers {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }

    pub async fn mark(&self, note_id: &str, user_id: &str, now_ms: i64) {
        let mut map = self.inner.lock().await;
        map.retain(|_, ts| now_ms - *ts <= USER_REPLY_MARKER_TTL_MS);
        map.insert(format!("{note_id}:{user_id}"), now_ms);
    }

    pub async fn has(&self, note_id: &str, user_id: &str) -> bool {
        self.inner
            .lock()
            .await
            .contains_key(&format!("{note_id}:{user_id}"))
    }
}

/// フォロー通知の初期ゲート (TS handleNotification 前半の parity)
#[allow(clippy::too_many_arguments)]
pub fn passes_notification_gate(
    reactor_is_self: bool,
    reactor_is_bot: bool,
    note_visibility: &str,
    reactor_is_blocked: bool,
    affinity_opted_out: bool,
    affinity_score: i64,
    config: &ReactionFollowUpConfig,
) -> bool {
    if !config.enabled {
        return false;
    }
    if reactor_is_self || reactor_is_bot {
        return false;
    }
    if RESTRICTED_VISIBILITIES.contains(&note_visibility) {
        return false;
    }
    if reactor_is_blocked || affinity_opted_out {
        return false;
    }
    if affinity_score < config.min_affinity {
        return false;
    }
    true
}

/// 追いリプ実行のコアロジック (TS executeFollowUpInner parity)
#[allow(clippy::too_many_arguments)]
pub async fn execute_follow_up(
    ctx: &ai_core::context::ModuleContext,
    in_flight_notes: &std::sync::Arc<super::session_lifecycle::InFlightNotes>,
    followup_locks: &super::session_lifecycle::SessionLocks,
    history_repo: &super::history_repository::ChatHistoryRepository,
    playbook_loader: &super::playbook::PlaybookLoader,
    llm_guard: &Arc<super::llm_usage_guard::LlmUsageGuard>,
    safety_controller: &super::guardrails::provenance_gate::AutonomySafetyController,
    session_id: &str,
    note_id: &str,
    note_text: &str,
    note_visibility: &str,
    reactor_id: &str,
    reactor_username: &str,
    reactor_host: Option<&str>,
    reaction: &str,
    markers: &UserReplyMarkers,
    followup_store: &ReactionFollowUpStore,
    guardrail_config: &super::guardrails::provenance_gate::AutonomyGuardrailConfig,
    now_ms: i64,
) -> bool {
    // セッション検証 (TS parity — 最新投稿へのリアクションのみ・followUpUsed なし)
    let session = history_repo
        .find_by_session_id(session_id)
        .await
        .or(history_repo.find_by_post_id(note_id).await);
    let Some(session) = session else {
        return false;
    };
    if session.is_chat.unwrap_or(false) || session.follow_up_used.unwrap_or(false) {
        return false;
    }
    let latest_id = session
        .latest_post_id
        .clone()
        .unwrap_or_else(|| session.post_id.clone());
    if latest_id != note_id || markers.has(note_id, reactor_id).await {
        return false;
    }

    // ユーザーごとのロック (TS followUpLocks parity — 同時リアクションで
    // followUpUsed チェックをすり抜けるTOCTOUを防ぐ)
    // チャットターンのロックと衝突しないよう prefix を付ける
    let lock = followup_locks
        .get_lock(&format!("followup:{reactor_id}"))
        .await;
    let _user_guard = lock.lock().await;

    // 待機中に別セッションの追いリプが投稿されている可能性がある。
    if followup_store
        .is_on_cooldown(reactor_id, ctx.runtime.config.aichat_reaction_follow_up())
        .await
    {
        return false;
    }

    // ノート単位の single-flight — 別ユーザーの同時リアクションでも
    // 1ノート1追いリプに制限する (TS より厳しい hardening)
    if !in_flight_notes.try_acquire(note_id).await {
        return false;
    }
    let result = execute_follow_up_inner(
        ctx,
        history_repo,
        playbook_loader,
        llm_guard,
        safety_controller,
        session_id,
        note_id,
        note_text,
        note_visibility,
        reactor_id,
        reactor_username,
        reactor_host,
        reaction,
        markers,
        followup_store,
        guardrail_config,
        now_ms,
    )
    .await;
    in_flight_notes.release(note_id).await;
    result
}

#[allow(clippy::too_many_arguments)]
async fn execute_follow_up_inner(
    ctx: &ai_core::context::ModuleContext,
    history_repo: &super::history_repository::ChatHistoryRepository,
    playbook_loader: &super::playbook::PlaybookLoader,
    llm_guard: &Arc<super::llm_usage_guard::LlmUsageGuard>,
    safety_controller: &super::guardrails::provenance_gate::AutonomySafetyController,
    session_id: &str,
    note_id: &str,
    note_text: &str,
    note_visibility: &str,
    reactor_id: &str,
    reactor_username: &str,
    reactor_host: Option<&str>,
    reaction: &str,
    markers: &UserReplyMarkers,
    followup_store: &ReactionFollowUpStore,
    guardrail_config: &super::guardrails::provenance_gate::AutonomyGuardrailConfig,
    now_ms: i64,
) -> bool {
    use super::types::ChatHistoryItem;

    // セッション再検証 — ロック取得中に状態が変わっている可能性がある
    let session = history_repo
        .find_by_session_id(session_id)
        .await
        .or(history_repo.find_by_post_id(note_id).await);
    let Some(session) = session else {
        return false;
    };
    if session.follow_up_used.unwrap_or(false) {
        return false;
    }
    // 通知ハンドラのゲートに加えてここでも不変条件を確認する
    let invited_only = ctx
        .runtime
        .config
        .aichat_reaction_follow_up()
        .is_none_or(ai_config::AichatReactionFollowUp::invited_only_enabled);
    if invited_only && !super::reaction_policy::note_invites_follow_up(note_text) {
        return false;
    }

    // LLM 判定 (TS parity — playbook + テンプレ + JSON出力)
    let playbook_text = playbook_loader.load();
    let task_instructions =
        super::prompt_templates::default_template(reaction_followup_template_name(invited_only))
            .unwrap_or("");
    let system_prompt = format!(
        "{}\n\n{}\n\n{}\n\n{}\n\n{}\n\n{}\n【固定出力要件】必ずJSON1つだけを返してください。",
        super::prompt_builder::SAFETY_CONSTRAINTS,
        super::prompt_builder::format_temporal_context(
            chrono::DateTime::from_timestamp_millis(now_ms)
                .unwrap_or_else(chrono::Utc::now)
                .with_timezone(&chrono_tz::Asia::Tokyo),
        ),
        super::prompt_builder::FACTUAL_GROUNDING_RULES,
        super::prompt_builder::MISSKEY_FORMAT_CONSTRAINTS,
        playbook_text,
        task_instructions,
    );
    let recent: Vec<&ChatHistoryItem> = session
        .history
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let user_payload = serde_json::json!({
        "reaction": reaction,
        "my_last_note": note_text.chars().take(200).collect::<String>(),
        "recent_history": recent,
    })
    .to_string();
    let options = super::structured_llm::StructuredCallOptions {
        system: system_prompt,
        user: user_payload,
        user_content: None,
        max_tokens: 256,
        timeout_ms: Some(15_000),
        temperature: None,
    };
    let Some(json) = super::structured_llm::call_structured_json(ctx, llm_guard, &options).await
    else {
        return false;
    };
    let (should_reply, text) = parse_reaction_follow_up_decision(&serde_json::Value::Object(json));
    let Some(text) = text.filter(|_| should_reply) else {
        return false;
    };

    // 再検証 (TS parity — LLM 応答待ちの間に状態が変わっていないか)
    let fresh = history_repo
        .find_by_session_id(session_id)
        .await
        .or(history_repo.find_by_post_id(note_id).await);
    let Some(fresh) = fresh else {
        return false;
    };
    let fresh_latest = fresh
        .latest_post_id
        .clone()
        .unwrap_or_else(|| fresh.post_id.clone());
    if fresh.follow_up_used.unwrap_or(false)
        || fresh_latest != note_id
        || markers.has(note_id, reactor_id).await
    {
        return false;
    }

    // 返信投稿 (TS parity — mention prefix + visibility 継承)
    let mention_prefix = if let Some(host) = reactor_host {
        format!("@{reactor_username}@{host}")
    } else {
        format!("@{reactor_username}")
    };
    let body = text.trim();
    let reply_text = if body.starts_with(&mention_prefix) {
        body.to_string()
    } else {
        format!("{mention_prefix} {body}")
    };
    let post_not_public = ctx.runtime.api.force_non_public();
    let visibility = if post_not_public || note_visibility == "home" {
        "home"
    } else {
        "public"
    };

    // ガードレール (TS parity)
    let d = safety_controller.check_autonomous_action(
        "reactionFollowUp",
        Some(reactor_id),
        true,
        guardrail_config,
    );
    match d {
        super::guardrails::provenance_gate::AutonomyActionDecision::Allowed { dry_run } => {
            if dry_run {
                return false;
            }
        }
        super::guardrails::provenance_gate::AutonomyActionDecision::Blocked(_) => {
            return false;
        }
    }

    let result = ctx
        .runtime
        .api
        .create_note(ai_misskey::CreateNote {
            text: Some(reply_text.clone()),
            reply_id: Some(note_id.to_string()),
            visibility: Some(visibility.to_string()),
            ..Default::default()
        })
        .await;
    let Ok(created) = result else {
        return false;
    };
    followup_store
        .record_follow_up_at(reactor_id, chrono::Utc::now().timestamp_millis())
        .await;

    // 履歴更新 (TS parity — followUpUsed + postId/latestPostId/postIds/
    // snapshots/expiresAt/history すべて更新し、追いリプ本文も履歴に残す)
    let mut updated = fresh.clone();
    let mut next_history: Vec<super::types::ChatHistoryItem> =
        fresh.history.clone().unwrap_or_default();
    next_history.push(super::types::ChatHistoryItem {
        role: "model".to_string(),
        content: body.to_string(),
        speaker_user_id: None,
        context_only: None,
        at: Some(now_ms),
        system_note: None,
        external_content_seen: None,
    });
    while next_history.len() > super::constants::DEFAULT_MAX_HISTORY_LENGTH {
        next_history.remove(0);
    }
    let mut post_ids: Vec<String> = fresh
        .post_ids
        .clone()
        .unwrap_or_else(|| vec![fresh.post_id.clone()]);
    post_ids.push(created.id.clone());
    while post_ids.len() > 3 {
        post_ids.remove(0);
    }
    let mut snapshots = std::collections::HashMap::new();
    for pid in &post_ids {
        if let Some(snap) = fresh.history_snapshots.as_ref().and_then(|sn| sn.get(pid)) {
            snapshots.insert(pid.clone(), snap.clone());
        }
    }
    snapshots.insert(created.id.clone(), next_history.clone());
    updated.follow_up_used = Some(true);
    updated.post_id = created.id.clone();
    updated.latest_post_id = Some(created.id.clone());
    updated.post_ids = Some(post_ids);
    updated.history = Some(next_history);
    updated.history_snapshots = Some(snapshots);
    updated.updated_at = Some(now_ms);
    updated.expires_at = Some(now_ms + super::constants::TIMEOUT_TIME_MS);
    history_repo.update(&updated).await;

    let doc = ai_store::models::ContextDoc {
        module: "aichat".to_string(),
        key: Some(session_id.to_string()),
        is_chat: false,
        target_id: created.id.clone(),
        data: Some(serde_json::json!({ "sessionId": session_id })),
        created_at: now_ms,
        expires_at: Some(now_ms + super::constants::TIMEOUT_TIME_MS),
    };
    if let Err(e) = ctx.runtime.store.save_context(&doc).await {
        tracing::warn!(error = %e, "failed to save reaction-followup context");
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cooldown_uses_latest_timestamp_for_each_reactor() {
        let path =
            std::env::temp_dir().join(format!("reaction-followup-{}.json", uuid::Uuid::new_v4()));
        let store = ReactionFollowUpStore::new(path.clone());
        let now = chrono::Utc::now().timestamp_millis();
        store
            .record_follow_up_at("reactor", now - 60 * 60_000)
            .await;
        assert!(store.is_on_cooldown("reactor", None).await);

        let config = ai_config::AichatReactionFollowUp {
            user_cooldown_minutes: Some(30),
            ..Default::default()
        };
        assert!(!store.is_on_cooldown("reactor", Some(&config)).await);
        store.record_follow_up_at("reactor", now).await;
        assert!(store.is_on_cooldown("reactor", Some(&config)).await);
        assert!(!store.is_on_cooldown("other", Some(&config)).await);
        tokio::fs::remove_file(path).await.unwrap();
    }
}
