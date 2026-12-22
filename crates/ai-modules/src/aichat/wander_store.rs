//! wander-store.ts の移植。TL巡回の状態永続化。
//! recent/actedNoteIds/クールダウン/絵文字履歴の保持まで TS parity。

use super::json_file_store::JsonFileStore;
use super::wander_scheduler::{
    decide_wander_tick, WanderScheduleDecision, WanderScheduleState, WanderSchedulerOptions,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

const MAX_RECENT: usize = 10;
const MAX_ACTED_NOTES: usize = 100;
const MAX_RECENT_EMOJIS: usize = 5;
const COOLDOWN_RETENTION_MS: i64 = 7 * 86_400_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WanderRecentItem {
    pub at: String,
    pub kind: String, // 'react' | 'reply' | 'post' | 'noop'
    #[serde(rename = "targetAcct", skip_serializing_if = "Option::is_none")]
    pub target_acct: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WanderSchedule {
    pub hour: String,
    #[serde(default)]
    pub slots: Vec<i64>,
    #[serde(rename = "executedSlots", skip_serializing_if = "Option::is_none")]
    pub executed_slots: Option<Vec<i64>>,
    #[serde(rename = "boundsKey", skip_serializing_if = "Option::is_none")]
    pub bounds_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WanderState {
    pub version: i64,
    #[serde(rename = "lastPostAt")]
    pub last_post_at: Option<String>,
    #[serde(rename = "lastRunAt")]
    pub last_run_at: Option<i64>,
    pub schedule: Option<WanderSchedule>,
    #[serde(default)]
    pub recent: Vec<WanderRecentItem>,
    #[serde(rename = "actedNoteIds", default)]
    pub acted_note_ids: Vec<String>,
    #[serde(rename = "userLastReplyAt", default)]
    pub user_last_reply_at: HashMap<String, i64>,
    #[serde(rename = "userLastReactAt", default)]
    pub user_last_react_at: HashMap<String, i64>,
    /// 無反応だったbot起点リプライ後の一時停止期限
    #[serde(rename = "userNoResponseUntil", default)]
    pub user_no_response_until: HashMap<String, i64>,
    #[serde(rename = "recentEmojis", default)]
    pub recent_emojis: Vec<String>,
    /// poll 投稿の日次カウント (TS wander.ts pollCountDay/pollCountToday parity。
    /// TS はインメモリだが Rust 版は永続化 — 再起動でリセットされない分だけ厳格)
    #[serde(rename = "pollCountDay", default)]
    pub poll_count_day: Option<String>,
    #[serde(rename = "pollCountToday", default)]
    pub poll_count_today: i64,
    /// 日ごとの気分 (1日1回だけ決めて、その日の反応量にムラを持たせる)
    #[serde(rename = "moodDay", default)]
    pub mood_day: Option<String>,
    #[serde(rename = "moodEnergy", default = "default_mood_energy")]
    pub mood_energy: f64,
    #[serde(rename = "moodLabel", default = "default_mood_label")]
    pub mood_label: String,
}

fn default_mood_energy() -> f64 {
    0.7
}

fn default_mood_label() -> String {
    "ふつう".to_string()
}

fn create_default_state() -> WanderState {
    WanderState {
        version: 1,
        last_post_at: None,
        last_run_at: None,
        schedule: None,
        recent: Vec::new(),
        acted_note_ids: Vec::new(),
        user_last_reply_at: HashMap::new(),
        user_last_react_at: HashMap::new(),
        user_no_response_until: HashMap::new(),
        recent_emojis: Vec::new(),
        poll_count_day: None,
        poll_count_today: 0,
        mood_day: None,
        mood_energy: default_mood_energy(),
        mood_label: default_mood_label(),
    }
}

fn normalize_state(raw: serde_json::Value) -> WanderState {
    serde_json::from_value(raw).unwrap_or_else(|_| create_default_state())
}

#[derive(Clone)]
pub struct WanderStore {
    store: Arc<JsonFileStore<WanderState>>,
}

pub struct RecordActionsParams {
    pub now_ms: i64,
    pub last_post_at: Option<String>,
    pub recent_items: Vec<WanderRecentItem>,
    pub acted_note_ids: Vec<String>,
    pub replied_accts: Vec<String>,
    pub reacted_accts: Vec<String>,
    pub used_emojis: Vec<String>,
    /// この tick で poll 付き投稿が実際に成功したか (日次上限のカウント用)
    pub poll_posted: bool,
}

impl WanderStore {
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

    pub async fn load(&self) -> WanderState {
        self.store
            .load()
            .await
            .unwrap_or_else(|_| create_default_state())
    }

    /// その日の気分を取得する。日付が変わっていれば新しくサンプルして永続化する。
    pub async fn ensure_daily_mood(
        &self,
        now_ms: i64,
        rng: f64,
    ) -> super::reaction_policy::DailyMood {
        let today = super::reaction_policy::jst_day_key(now_ms);
        let state = self.load().await;
        if state.mood_day.as_deref() == Some(today.as_str()) {
            return super::reaction_policy::DailyMood {
                day: today,
                energy: state.mood_energy,
                label: state.mood_label,
            };
        }
        let mood = super::reaction_policy::sample_daily_mood(now_ms, rng);
        let to_store = mood.clone();
        if let Err(e) = self
            .store
            .update(|state| {
                state.mood_day = Some(to_store.day.clone());
                state.mood_energy = to_store.energy;
                state.mood_label = to_store.label.clone();
                ((), true)
            })
            .await
        {
            tracing::warn!(error = %e, "failed to persist daily mood");
        }
        mood
    }

    /// ティック判定と状態コミットを不可分に行う (TS checkAndCommitScheduleTick parity)
    pub async fn check_and_commit_schedule_tick(
        &self,
        now_ms: i64,
        options: &WanderSchedulerOptions,
        mut rng: impl FnMut() -> f64 + Send,
    ) -> WanderScheduleDecision {
        // rng はFnMutなのでupdate内で共有できない — 事前に乱数を必要数生成する方式は
        // TS の呼び出しパターンと回数が変わるため、ここでは update 外で判定し
        // 結果をコミットする2フェーズにする (状態競合は store の直列化で防ぐ)
        let decision = {
            let state = self.load().await;
            decide_wander_tick(
                now_ms,
                &WanderScheduleState {
                    hour: state.schedule.as_ref().map(|s| s.hour.clone()),
                    slots: state.schedule.as_ref().map(|s| s.slots.clone()),
                    executed_slots: state
                        .schedule
                        .as_ref()
                        .and_then(|s| s.executed_slots.clone()),
                    bounds_key: state.schedule.as_ref().and_then(|s| s.bounds_key.clone()),
                    last_run_at: state.last_run_at,
                },
                options,
                &mut rng,
            )
        };

        let _ = self
            .store
            .update(|state| {
                let new_schedule =
                    if decision.state.hour.is_some() && decision.state.slots.is_some() {
                        Some(WanderSchedule {
                            hour: decision.state.hour.clone().unwrap_or_default(),
                            slots: decision.state.slots.clone().unwrap_or_default(),
                            executed_slots: decision.state.executed_slots.clone(),
                            bounds_key: decision.state.bounds_key.clone(),
                        })
                    } else {
                        state.schedule.clone()
                    };

                let schedule_changed = match (&new_schedule, &state.schedule) {
                    (Some(a), Some(b)) => {
                        a.hour != b.hour
                            || a.bounds_key != b.bounds_key
                            || a.slots != b.slots
                            || a.executed_slots != b.executed_slots
                    }
                    (None, None) => false,
                    _ => true,
                };
                let last_run_changed = decision.state.last_run_at != state.last_run_at;

                if !schedule_changed && !last_run_changed {
                    return ((), false);
                }
                state.last_run_at = decision.state.last_run_at;
                state.schedule = new_schedule;
                ((), true)
            })
            .await;
        decision
    }

    /// 無反応バックオフの記録 (TS recordNoResponse parity)
    pub async fn record_no_response(&self, acct: &str, until: i64, now_ms: i64) {
        let acct = acct.to_string();
        let _ = self
            .store
            .update(|state| {
                state.user_no_response_until.retain(|_, u| *u > now_ms);
                state.user_no_response_until.insert(acct.clone(), until);
                ((), true)
            })
            .await;
    }

    /// アクション結果の記録 (TS recordActions parity)
    pub async fn record_actions(&self, params: &RecordActionsParams) {
        let p = params;
        let _ = self
            .store
            .update(|state| {
                let mut merged: Vec<WanderRecentItem> = state.recent.clone();
                merged.extend(p.recent_items.iter().cloned());
                if merged.len() > MAX_RECENT {
                    merged = merged[merged.len() - MAX_RECENT..].to_vec();
                }
                state.recent = merged;

                // actedNoteIds — 挿入順維持で上限 (TS parity)
                let mut acted: Vec<String> = state.acted_note_ids.clone();
                for id in &p.acted_note_ids {
                    acted.retain(|x| x != id);
                    acted.push(id.clone());
                }
                if acted.len() > MAX_ACTED_NOTES {
                    acted = acted[acted.len() - MAX_ACTED_NOTES..].to_vec();
                }
                state.acted_note_ids = acted;

                let cutoff = p.now_ms - COOLDOWN_RETENTION_MS;
                state.user_last_reply_at.retain(|_, ts| *ts >= cutoff);
                for acct in &p.replied_accts {
                    state.user_last_reply_at.insert(acct.clone(), p.now_ms);
                }
                state.user_last_react_at.retain(|_, ts| *ts >= cutoff);
                for acct in &p.reacted_accts {
                    state.user_last_react_at.insert(acct.clone(), p.now_ms);
                }
                state.user_no_response_until.retain(|_, u| *u > p.now_ms);

                let mut emojis: Vec<String> = state.recent_emojis.clone();
                for emoji in &p.used_emojis {
                    emojis.retain(|x| x != emoji);
                    emojis.push(emoji.clone());
                }
                if emojis.len() > MAX_RECENT_EMOJIS {
                    emojis = emojis[emojis.len() - MAX_RECENT_EMOJIS..].to_vec();
                }
                state.recent_emojis = emojis;

                // poll 日次カウント (TS pollCountDay/pollCountToday parity)
                if p.poll_posted {
                    let today = chrono::DateTime::from_timestamp_millis(p.now_ms).map_or_else(
                        String::new,
                        |d| {
                            d.with_timezone(&chrono_tz::Asia::Tokyo)
                                .format("%Y-%m-%d")
                                .to_string()
                        },
                    );
                    if state.poll_count_day.as_deref() != Some(today.as_str()) {
                        state.poll_count_day = Some(today);
                        state.poll_count_today = 0;
                    }
                    state.poll_count_today += 1;
                }

                if p.last_post_at.is_some() {
                    state.last_post_at = p.last_post_at.clone();
                }
                ((), true)
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_state_without_mood_fields_uses_defaults() {
        let state = normalize_state(serde_json::json!({ "version": 1 }));
        assert!(state.mood_day.is_none());
        assert!((state.mood_energy - 0.7).abs() < f64::EPSILON);
        assert_eq!(state.mood_label, "ふつう");
    }
}
