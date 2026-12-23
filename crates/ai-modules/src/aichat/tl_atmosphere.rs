//! ローカルTLの空気・速度同調（意図的沈黙）。
//! 個別ユーザーの投稿本文や識別子は保存せず、決定論的な語彙判定だけで
//! 場の温度感と沈黙フラグを扱う。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::json_file_store::JsonFileStore;

const DEFAULT_SUPPRESS_MAX_HOURS: u64 = 4;

const TENSE_KEYWORDS: &[&str] = &[
    "地震",
    "緊急地震速報",
    "津波",
    "停電",
    "訃報",
    "亡くなっ",
    "ご冥福",
    "サーバー落ち",
    "障害発生",
    "大規模障害",
    "避難警報",
    "大火事",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AtmosphereMood {
    #[default]
    Calm,
    Lively,
    TenseOrSerious,
    Quiet,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TlAtmosphereState {
    #[serde(default)]
    pub mood: AtmosphereMood,
    #[serde(default)]
    pub suppress_until_ms: i64,
    #[serde(default)]
    pub last_observed_at_ms: i64,
}

fn normalize_state(raw: serde_json::Value) -> TlAtmosphereState {
    serde_json::from_value(raw).unwrap_or_default()
}

/// 公開ノート群 `(user_id, text)` から決定論的に空気感を判定する。
pub fn analyze_public_batch(notes: &[(String, String)]) -> AtmosphereMood {
    let mut tense_users: HashSet<&str> = HashSet::new();

    for (uid, text) in notes {
        if uid.trim().is_empty() {
            continue;
        }
        if TENSE_KEYWORDS.iter().any(|kw| text.contains(kw)) {
            tense_users.insert(uid.as_str());
        }
    }

    if tense_users.len() >= 2 {
        AtmosphereMood::TenseOrSerious
    } else if notes.len() >= 15 {
        AtmosphereMood::Lively
    } else if notes.len() <= 2 {
        AtmosphereMood::Quiet
    } else {
        AtmosphereMood::Calm
    }
}

#[derive(Clone)]
pub struct TlAtmosphereStore {
    store: Arc<JsonFileStore<TlAtmosphereState>>,
}

impl TlAtmosphereStore {
    pub fn new(file_path: PathBuf) -> Self {
        Self {
            store: Arc::new(JsonFileStore::new(
                file_path,
                TlAtmosphereState::default,
                normalize_state,
                false,
            )),
        }
    }

    pub async fn load(&self) -> TlAtmosphereState {
        self.store.load().await.unwrap_or_default()
    }

    pub async fn is_suppressed(&self, now_ms: i64) -> bool {
        let st = self.load().await;
        st.suppress_until_ms > now_ms
    }

    /// 地震速報など外部モジュールからの緊張シグナルでも沈黙を伸ばせるようにする。
    pub async fn trigger_suppression(&self, now_ms: i64, hours: u64) {
        let capped_hours = hours.clamp(1, 6);
        let until = now_ms + (capped_hours as i64) * 3_600_000;
        if let Err(e) = self
            .store
            .update(|st| {
                st.mood = AtmosphereMood::TenseOrSerious;
                st.suppress_until_ms = st.suppress_until_ms.max(until);
                ((), true)
            })
            .await
        {
            tracing::warn!(error = %e, "tl_atmosphere failed to persist suppression");
        }
    }

    /// 公開タイムラインのバッチを観測し、沈黙フラグだけを更新する。
    pub async fn observe_public_notes(
        &self,
        notes: &[(String, String)],
        now_ms: i64,
        suppress_max_hours: u64,
    ) -> AtmosphereMood {
        let mood = analyze_public_batch(notes);
        let capped_hours = suppress_max_hours.clamp(1, 6);
        if let Err(e) = self
            .store
            .update(|st| {
                st.mood = mood;
                st.last_observed_at_ms = now_ms;
                if mood == AtmosphereMood::TenseOrSerious {
                    let until = now_ms + (capped_hours as i64) * 3_600_000;
                    st.suppress_until_ms = st.suppress_until_ms.max(until);
                }
                ((), true)
            })
            .await
        {
            tracing::warn!(error = %e, "tl_atmosphere failed to persist observation");
        }
        mood
    }
}

pub fn resolved_suppress_max_hours(config: &ai_config::Config) -> u64 {
    config
        .aichat_tl_atmosphere()
        .and_then(|c| c.suppress_max_hours)
        .unwrap_or(DEFAULT_SUPPRESS_MAX_HOURS)
        .clamp(1, 6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyze_detects_tense_mood_from_multiple_users() {
        let calm = vec![
            ("u1".to_string(), "コーヒー飲みたい".to_string()),
            ("u2".to_string(), "眠い".to_string()),
            ("u3".to_string(), "おはよう".to_string()),
        ];
        assert_eq!(analyze_public_batch(&calm), AtmosphereMood::Calm);

        let tense = vec![
            ("u1".to_string(), "地震きた！".to_string()),
            ("u2".to_string(), "緊急地震速報鳴った".to_string()),
        ];
        assert_eq!(analyze_public_batch(&tense), AtmosphereMood::TenseOrSerious);

        // 同一ユーザーの連投だけでは緊張と判定しない
        let one_user = vec![
            ("u1".to_string(), "地震きた".to_string()),
            ("u1".to_string(), "地震こわい".to_string()),
        ];
        assert_eq!(analyze_public_batch(&one_user), AtmosphereMood::Quiet);
    }

    #[test]
    fn analyze_handles_lively_and_quiet() {
        let lively: Vec<(String, String)> = (0..15)
            .map(|i| (format!("u{i}"), "今日はいい天気".to_string()))
            .collect();
        assert_eq!(analyze_public_batch(&lively), AtmosphereMood::Lively);
        assert_eq!(analyze_public_batch(&[]), AtmosphereMood::Quiet);
    }
}
