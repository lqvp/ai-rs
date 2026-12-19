//! reaction-followup.ts の移植。リアクションへの自律フォローアップ。
//! ゲート判定・状態永続化・返信マーカーまで TS parity。

use super::json_file_store::JsonFileStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

pub const RESTRICTED_VISIBILITIES: [&str; 2] = ["specified", "followers"];
/// 会話終了シグナルとみなすリアクション (TS parity)
pub const CONVERSATION_ENDER_REACTIONS: [&str; 5] = ["👍", "👌", "✅", "👀", "like"];
const USER_REPLY_MARKER_TTL_MS: i64 = 60 * 60 * 1000;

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
        .and_then(|s| s.as_bool())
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
