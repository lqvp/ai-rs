//! autonomous-bus.ts の移植。イベント記憶への自律フォローアップ。

use super::json_file_store::JsonFileStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

const HOUR_MS: i64 = 60 * 60 * 1000;
const DAY_MS: i64 = 24 * HOUR_MS;

/// 愚痴・深刻な不調・荒れ気味の投稿では差し控える (TS parity)
fn sensitive_or_vent_pattern() -> regex::Regex {
    regex::Regex::new(r"(?:死にたい|消えたい|限界|つらい|辛い|しんどい|最悪|ムカつく|許せない|泣いた|病院|救急|訃報|葬式|事故|炎上)").unwrap()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventFollowUpState {
    pub version: i64,
    /// 1回限りで消化済みの memory_id -> consumedAt(ms)
    #[serde(rename = "consumedMemoryIds", default)]
    pub consumed_memory_ids: HashMap<String, i64>,
    /// 同一ユーザーへの最終フォロー時刻
    #[serde(rename = "userLastFollowUpAt", default)]
    pub user_last_follow_up_at: HashMap<String, i64>,
    pub day: String,
    #[serde(rename = "dailyCount", default)]
    pub daily_count: i64,
}

fn today_key() -> String {
    chrono::Utc::now()
        .with_timezone(&chrono_tz::Asia::Tokyo)
        .format("%Y-%m-%d")
        .to_string()
}

fn create_default_state() -> EventFollowUpState {
    EventFollowUpState {
        version: 1,
        consumed_memory_ids: HashMap::new(),
        user_last_follow_up_at: HashMap::new(),
        day: today_key(),
        daily_count: 0,
    }
}

fn normalize_state(raw: serde_json::Value) -> EventFollowUpState {
    serde_json::from_value(raw).unwrap_or_else(|_| create_default_state())
}

pub struct EventFollowUpStore {
    store: Arc<JsonFileStore<EventFollowUpState>>,
}

impl EventFollowUpStore {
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

    pub async fn load(&self) -> EventFollowUpState {
        self.store
            .load()
            .await
            .unwrap_or_else(|_| create_default_state())
    }

    /// 消化記録 (TS markConsumed parity)
    pub async fn mark_consumed(&self, memory_id: &str, user_id: &str, now_ms: i64) {
        let memory_id = memory_id.to_string();
        let user_id = user_id.to_string();
        let _ = self
            .store
            .update(|state| {
                let today = today_key();
                if state.day != today {
                    state.day = today;
                    state.daily_count = 0;
                }
                state.consumed_memory_ids.insert(memory_id.clone(), now_ms);
                state.user_last_follow_up_at.insert(user_id.clone(), now_ms);
                state.daily_count += 1;
                ((), true)
            })
            .await;
    }
}

pub struct EventFollowUpConfig {
    pub user_cooldown_hours: i64,
    pub max_per_day: i64,
    pub min_age_hours: i64,
    pub max_age_days: i64,
}

impl Default for EventFollowUpConfig {
    fn default() -> Self {
        Self {
            user_cooldown_hours: 72,
            max_per_day: 3,
            min_age_hours: 12,
            max_age_days: 7,
        }
    }
}

/// イベント記憶がフォロー対象になりうるか (TS parity)
#[allow(clippy::too_many_arguments)]
pub fn is_eligible_event_memory(
    status: &str,
    scope: &str,
    kind: &str,
    provenance_is_direct: bool,
    summary: &str,
    created_at_ms: i64,
    now_ms: i64,
    config: &EventFollowUpConfig,
) -> bool {
    if status != "active" || scope != "user" || kind != "event" {
        return false;
    }
    if !provenance_is_direct {
        return false;
    }
    if sensitive_or_vent_pattern().is_match(summary) {
        return false;
    }
    let age = now_ms - created_at_ms;
    if age < config.min_age_hours * HOUR_MS {
        return false;
    }
    if age > config.max_age_days * DAY_MS {
        return false;
    }
    true
}

/// ユーザー/日次のフォロー制限チェック (TS parity)
pub fn can_follow_up_user(
    state: &EventFollowUpState,
    user_id: &str,
    now_ms: i64,
    config: &EventFollowUpConfig,
) -> bool {
    let today = today_key();
    let daily_count = if state.day == today {
        state.daily_count
    } else {
        0
    };
    if daily_count >= config.max_per_day {
        return false;
    }
    if let Some(last) = state.user_last_follow_up_at.get(user_id) {
        if now_ms - last < config.user_cooldown_hours * HOUR_MS {
            return false;
        }
    }
    true
}

/// ノートがイベントフォローの安全な対象か (TS isSafeSurfaceNoteForFollowUp parity)
pub fn is_safe_surface_note_for_follow_up(
    is_renote: bool,
    is_reply: bool,
    visibility: &str,
    is_sensitive: bool,
    text: Option<&str>,
) -> bool {
    if is_renote || is_reply {
        return false;
    }
    if visibility != "public" && visibility != "home" {
        return false;
    }
    if is_sensitive {
        return false;
    }
    if let Some(t) = text {
        if sensitive_or_vent_pattern().is_match(t) {
            return false;
        }
    }
    true
}

/// マッチしたイベントフォロー候補 (TS MatchedEventFollowUp parity)
#[derive(Debug, Clone)]
pub struct MatchedEventFollowUp {
    pub memory_id: String,
    pub user_id: String,
    pub summary: String,
    pub last_confirmed_at: i64,
}

impl Clone for EventFollowUpStore {
    fn clone(&self) -> Self {
        Self {
            store: Arc::clone(&self.store),
        }
    }
}

/// TL 巡回で見かけたユーザー投稿に対する1回限りのイベント記憶フォロー候補を返す
/// (TS matchActiveUserEventFollowUp parity)。
/// 呼び出し側でノートの safe-surface 判定を済ませていること
#[allow(clippy::too_many_arguments)]
pub async fn match_active_user_event_follow_up(
    memory_store: &super::memory::memory_store::AichatMemoryStore,
    followup_store: &EventFollowUpStore,
    user_id: &str,
    enabled: bool,
    max_per_day: i64,
    user_cooldown_hours: i64,
    min_age_hours: i64,
    max_age_days: i64,
    now_ms: i64,
) -> Option<MatchedEventFollowUp> {
    if !enabled {
        return None;
    }
    let config = EventFollowUpConfig {
        user_cooldown_hours,
        max_per_day,
        min_age_hours,
        max_age_days,
    };
    let state = followup_store.load().await;
    if !can_follow_up_user(&state, user_id, now_ms, &config) {
        return None;
    }

    let entries = memory_store.get_entries().await;
    let mut eligible: Vec<&super::memory::types::MemoryEntry> = entries
        .iter()
        .filter(|entry| {
            if entry.user_id.as_deref() != Some(user_id) {
                return false;
            }
            if entry.visibility.as_deref() != Some("public") {
                return false;
            }
            // 直接会話 (T1) 由来のみ — migration/bot 観測は使わない (TS parity)
            if entry.source.extraction != "conversation-extraction" {
                return false;
            }
            if state.consumed_memory_ids.contains_key(&entry.id) {
                return false;
            }
            if !is_eligible_event_memory(
                &entry.status,
                &entry.scope,
                &entry.kind,
                true,
                &entry.content,
                entry.last_confirmed_at,
                now_ms,
                &config,
            ) {
                return false;
            }
            if let Some(exp) = entry.expires_at {
                if exp <= now_ms {
                    return false;
                }
            }
            true
        })
        .collect();
    eligible.sort_by(|a, b| {
        b.importance
            .cmp(&a.importance)
            .then(b.last_confirmed_at.cmp(&a.last_confirmed_at))
    });
    let best = eligible.first()?;
    Some(MatchedEventFollowUp {
        memory_id: best.id.clone(),
        user_id: user_id.to_string(),
        summary: best.content.clone(),
        last_confirmed_at: best.last_confirmed_at,
    })
}
