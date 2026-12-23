//! プロフィールの静かな衣替え。
//! 表示名・アイコン・バイオ本文は一切変更せず、カスタムフィールド1枠だけを
//! 日次気分 (`moodLabel` / `moodEnergy`) に連動して1日最大1回だけ静かに更新する。

use std::path::PathBuf;
use std::sync::Arc;

use ai_core::ModuleContext;
use rand::RngExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::guardrails::provenance_gate::{AutonomyActionDecision, FEATURE_PROFILE_MOOD};
use super::json_file_store::JsonFileStore;
use super::module::{build_guardrail_config, AichatState};

const DEFAULT_FIELD_NAME: &str = "いまの調子";
const DEFAULT_MAX_UPDATES_PER_DAY: usize = 1;
const MAX_MISSKEY_FIELDS: usize = 4;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProfileMoodState {
    #[serde(default)]
    pub day: String,
    #[serde(default)]
    pub updates_today: usize,
    #[serde(default)]
    pub last_value: Option<String>,
}

fn normalize_state(raw: serde_json::Value) -> ProfileMoodState {
    serde_json::from_value(raw).unwrap_or_default()
}

#[derive(Clone)]
pub struct ProfileMoodStore {
    store: Arc<JsonFileStore<ProfileMoodState>>,
}

impl ProfileMoodStore {
    pub fn new(file_path: PathBuf) -> Self {
        Self {
            store: Arc::new(JsonFileStore::new(
                file_path,
                ProfileMoodState::default,
                normalize_state,
                false,
            )),
        }
    }

    pub async fn load(&self) -> ProfileMoodState {
        self.store.load().await.unwrap_or_default()
    }

    pub async fn record_update(&self, day: &str, value: &str) {
        let day = day.to_string();
        let value = value.to_string();
        let _ = self
            .store
            .update(|st| {
                if st.day != day {
                    st.day = day.clone();
                    st.updates_today = 0;
                }
                st.updates_today += 1;
                st.last_value = Some(value.clone());
                ((), true)
            })
            .await;
    }
}

/// 日次気分とエネルギーから静かな1行ステータス文を組み立てる。
pub fn format_mood_field_value(mood_label: &str, mood_energy: f64, hour_jst: u32) -> String {
    let base = mood_label.trim();
    if mood_energy <= 0.35 {
        return if base.is_empty() {
            "のんびり省エネ中".to_string()
        } else {
            format!("{base}（省エネ中）")
        };
    }
    if hour_jst < 6 {
        return "夜ふかし気味・静かにしてる".to_string();
    }
    if mood_energy >= 0.9 {
        return if base.is_empty() {
            "けっこう元気".to_string()
        } else {
            format!("{base}・調子よさげ")
        };
    }
    if base.is_empty() {
        "ふつう".to_string()
    } else {
        base.to_string()
    }
}

/// 既存のプロフィール fields 配列を保ちつつ、指定 `field_name` の1枠だけを更新する。
pub fn merge_profile_field(
    existing: &[serde_json::Value],
    field_name: &str,
    field_value: &str,
) -> Vec<serde_json::Value> {
    let mut out: Vec<serde_json::Value> = Vec::new();
    let mut replaced = false;
    for item in existing {
        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if name == field_name {
            if !replaced {
                out.push(serde_json::json!({ "name": field_name, "value": field_value }));
                replaced = true;
            }
        } else {
            // 名前が空・値が非文字列の既存項目も触らずそのまま残す。
            out.push(item.clone());
        }
    }
    if !replaced {
        if out.len() >= MAX_MISSKEY_FIELDS {
            // 既存フィールドを黙って削らない。空きがない場合は更新を諦める。
            return out;
        }
        out.push(serde_json::json!({ "name": field_name, "value": field_value }));
    }
    out
}

pub async fn run_profile_mood_tick(
    ctx: &ModuleContext,
    state_ref: &Arc<Mutex<Option<AichatState>>>,
) {
    let Some(cfg) = ctx.runtime.config.aichat_profile_mood() else {
        return;
    };
    if !cfg.enabled.unwrap_or(false) {
        return;
    }
    let field_name = cfg
        .field_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_FIELD_NAME);
    let max_per_day = cfg
        .max_updates_per_day
        .unwrap_or(DEFAULT_MAX_UPDATES_PER_DAY)
        .max(1);

    let (wander_store, safety_controller, mood_store) = {
        let guard = state_ref.lock().await;
        let Some(state) = guard.as_ref() else {
            return;
        };
        (
            state.wander_store.clone(),
            state.safety_controller.clone(),
            state.profile_mood_store.clone(),
        )
    };

    let gcfg = build_guardrail_config(&ctx.runtime.config);
    if !safety_controller.is_feature_enabled(FEATURE_PROFILE_MOOD, &gcfg) {
        return;
    }

    let now_jst = chrono::Utc::now().with_timezone(&chrono_tz::Asia::Tokyo);
    let today = now_jst.format("%Y-%m-%d").to_string();
    let hour_jst = chrono::Timelike::hour(&now_jst);
    // 深夜の固定文言で1日の更新枠を消費しないよう、朝になるまで更新しない。
    if hour_jst < 7 {
        return;
    }

    let st = mood_store.load().await;
    if st.day == today && st.updates_today >= max_per_day {
        return;
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let rng_val = rand::rng().random::<f64>();
    let mood = wander_store.ensure_daily_mood(now_ms, rng_val).await;
    let next_value = format_mood_field_value(&mood.label, mood.energy, hour_jst);
    if st.last_value.as_deref() == Some(next_value.as_str()) {
        return;
    }

    match safety_controller.check_autonomous_action(FEATURE_PROFILE_MOOD, None, true, &gcfg) {
        AutonomyActionDecision::Blocked(reason) => {
            tracing::debug!(reason, "profile_mood blocked by guardrail");
            return;
        }
        AutonomyActionDecision::Allowed { dry_run: true } => {
            tracing::info!(
                field = field_name,
                value = %next_value,
                "profile_mood dryRun: skipping i/update"
            );
            return;
        }
        AutonomyActionDecision::Allowed { dry_run: false } => {}
    }

    let existing_fields = match ctx
        .runtime
        .api
        .api::<serde_json::Value>("i", &serde_json::json!({}), true)
        .await
    {
        Ok(me) => me
            .get("fields")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default(),
        Err(e) => {
            tracing::warn!(error = %e, "profile_mood failed to fetch /api/i");
            return;
        }
    };

    let merged = merge_profile_field(&existing_fields, field_name, &next_value);
    if !merged.iter().any(|f| {
        f.get("name").and_then(|v| v.as_str()) == Some(field_name)
            && f.get("value").and_then(|v| v.as_str()) == Some(next_value.as_str())
    }) {
        tracing::info!(
            field = field_name,
            "profile_mood skipped: no free field slot"
        );
        return;
    }
    if let Err(e) = ctx
        .runtime
        .api
        .api::<serde_json::Value>("i/update", &serde_json::json!({ "fields": merged }), false)
        .await
    {
        tracing::warn!(error = %e, "profile_mood failed to call i/update");
        return;
    }

    mood_store.record_update(&today, &next_value).await;
    tracing::info!(field = field_name, value = %next_value, "profile_mood updated");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_profile_field_preserves_other_fields_and_updates_target() {
        let existing = vec![
            serde_json::json!({"name": "管理人", "value": "@admin"}),
            serde_json::json!({"name": "いまの調子", "value": "ふつう"}),
        ];
        let merged = merge_profile_field(&existing, "いまの調子", "眠い（省エネ中）");
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0]["name"], "管理人");
        assert_eq!(merged[1]["value"], "眠い（省エネ中）");
    }

    #[test]
    fn merge_profile_field_caps_at_four_fields() {
        let existing = vec![
            serde_json::json!({"name": "a", "value": "1"}),
            serde_json::json!({"name": "b", "value": "2"}),
            serde_json::json!({"name": "c", "value": "3"}),
            serde_json::json!({"name": "d", "value": "4"}),
        ];
        let merged = merge_profile_field(&existing, "いまの調子", "元気");
        assert_eq!(merged.len(), 4);
        // 既存4枠を削らず、空きが無いので追加しない
        assert_eq!(merged[3]["name"], "d");
        assert_eq!(merged[3]["value"], "4");
    }

    #[test]
    fn merge_profile_field_preserves_unknown_items() {
        let existing = vec![
            serde_json::json!({"name": "", "value": "空名"}),
            serde_json::json!({"name": "a", "value": 123}),
        ];
        let merged = merge_profile_field(&existing, "いまの調子", "元気");
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0], existing[0]);
        assert_eq!(merged[1], existing[1]);
        assert_eq!(merged[2]["name"], "いまの調子");
    }

    #[test]
    fn format_mood_reflects_low_energy_and_late_night() {
        assert_eq!(
            format_mood_field_value("しずか", 0.3, 14),
            "しずか（省エネ中）"
        );
        assert_eq!(
            format_mood_field_value("ふつう", 0.7, 3),
            "夜ふかし気味・静かにしてる"
        );
        assert_eq!(
            format_mood_field_value("ごきげん", 0.95, 12),
            "ごきげん・調子よさげ"
        );
    }
}
