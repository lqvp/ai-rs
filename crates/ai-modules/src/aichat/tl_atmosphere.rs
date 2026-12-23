//! ローカルTLの空気・速度同調（意図的沈黙）と匿名集計お題poll (`ambient_pulse_poll`)。
//! 個別ユーザーの投稿本文や識別子は保存せず、決定論的な語彙カウント（1ユーザー最大1票・
//! ユニークユーザー数下限 N>=3）だけで場の温度感と穏やかな共通モチーフを扱う。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use ai_core::ModuleContext;
use ai_misskey::types::CreatePoll;
use ai_misskey::CreateNote;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::autonomous_posts::{gen_simple_text, resolve_llm};
use super::guardrails::provenance_gate::{
    AutonomyActionDecision, FEATURE_AMBIENT_POLL, FEATURE_TL_ATMOSPHERE,
};
use super::json_file_store::JsonFileStore;
use super::module::{build_guardrail_config, AichatState};
use super::types::AiChat;

const DEFAULT_SUPPRESS_MAX_HOURS: u64 = 4;
const DEFAULT_AMBIENT_POLL_MAX_PER_DAY: usize = 1;
const DEFAULT_MIN_UNIQUE_USERS: usize = 3;
const TOPIC_TTL_MS: i64 = 24 * 60 * 60 * 1000;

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

/// 無害な生活・季節・気分モチーフ辞書（固有名詞・政治・医療・センシティブ語を排除）。
const SAFE_AMBIENT_TOPICS: &[&str] = &[
    "眠い",
    "コーヒー",
    "お茶",
    "紅茶",
    "寒い",
    "暑い",
    "雨",
    "雪",
    "晴れ",
    "ラーメン",
    "ごはん",
    "晩ごはん",
    "お菓子",
    "甘いもの",
    "お風呂",
    "湯船",
    "散歩",
    "音楽",
    "ゲーム",
    "読書",
    "作業",
    "ひと休み",
    "昼寝",
    "おやすみ",
    "おはよう",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AtmosphereMood {
    #[default]
    Calm,
    Lively,
    TenseOrSerious,
    Quiet,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AmbientTopicEntry {
    pub topic: String,
    pub unique_users: usize,
    pub observed_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TlAtmosphereState {
    #[serde(default)]
    pub mood: AtmosphereMood,
    #[serde(default)]
    pub suppress_until_ms: i64,
    #[serde(default)]
    pub last_observed_at_ms: i64,
    #[serde(default)]
    pub topics: Vec<AmbientTopicEntry>,
    #[serde(default)]
    pub ambient_poll_day: String,
    #[serde(default)]
    pub ambient_poll_count: usize,
    #[serde(default)]
    pub recent_poll_topics: Vec<String>,
}

fn normalize_state(raw: serde_json::Value) -> TlAtmosphereState {
    serde_json::from_value(raw).unwrap_or_default()
}

/// 公開ノート群 `(user_id, text)` から決定論的に空気感と匿名共通モチーフを抽出する。
pub fn analyze_public_batch(
    notes: &[(String, String)],
    min_unique_users: usize,
) -> (AtmosphereMood, Vec<(String, usize)>) {
    let mut tense_users: HashSet<&str> = HashSet::new();
    let mut topic_users: HashMap<&'static str, HashSet<&str>> = HashMap::new();

    for (uid, text) in notes {
        if uid.trim().is_empty() {
            continue;
        }
        if TENSE_KEYWORDS.iter().any(|kw| text.contains(kw)) {
            tense_users.insert(uid.as_str());
        }
        // 1ユーザーにつき各トピック最大1票（Sybil・連投耐性）
        for &topic in SAFE_AMBIENT_TOPICS {
            if text.contains(topic) {
                topic_users.entry(topic).or_default().insert(uid.as_str());
            }
        }
    }

    let min_u = min_unique_users.max(2);
    let mood = if tense_users.len() >= 2 {
        AtmosphereMood::TenseOrSerious
    } else if notes.len() >= 15 {
        AtmosphereMood::Lively
    } else if notes.len() <= 2 {
        AtmosphereMood::Quiet
    } else {
        AtmosphereMood::Calm
    };

    let mut qualifying: Vec<(String, usize)> = topic_users
        .into_iter()
        .filter_map(|(topic, users)| {
            if users.len() >= min_u {
                Some((topic.to_string(), users.len()))
            } else {
                None
            }
        })
        .collect();
    qualifying.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    qualifying.truncate(5);

    (mood, qualifying)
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
        let _ = self
            .store
            .update(|st| {
                st.mood = AtmosphereMood::TenseOrSerious;
                st.suppress_until_ms = st.suppress_until_ms.max(until);
                ((), true)
            })
            .await;
    }

    /// 公開タイムラインのバッチを観測し、匿名集計と沈黙フラグだけを更新する。
    pub async fn observe_public_notes(
        &self,
        notes: &[(String, String)],
        now_ms: i64,
        suppress_max_hours: u64,
        min_unique_users: usize,
    ) -> AtmosphereMood {
        let (mood, topics) = analyze_public_batch(notes, min_unique_users);
        let capped_hours = suppress_max_hours.clamp(1, 6);
        let _ = self
            .store
            .update(|st| {
                st.mood = mood;
                st.last_observed_at_ms = now_ms;
                if mood == AtmosphereMood::TenseOrSerious {
                    let until = now_ms + (capped_hours as i64) * 3_600_000;
                    st.suppress_until_ms = st.suppress_until_ms.max(until);
                }
                st.topics
                    .retain(|t| now_ms.saturating_sub(t.observed_at_ms) <= TOPIC_TTL_MS);
                for (topic, cnt) in &topics {
                    if let Some(existing) = st.topics.iter_mut().find(|t| t.topic == *topic) {
                        existing.unique_users = existing.unique_users.max(*cnt);
                        existing.observed_at_ms = now_ms;
                    } else {
                        st.topics.push(AmbientTopicEntry {
                            topic: topic.clone(),
                            unique_users: *cnt,
                            observed_at_ms: now_ms,
                        });
                    }
                }
                st.topics.sort_by_key(|a| std::cmp::Reverse(a.unique_users));
                st.topics.truncate(12);
                ((), true)
            })
            .await;
        mood
    }

    pub async fn pick_poll_topics(&self, now_ms: i64) -> Vec<String> {
        let st = self.load().await;
        st.topics
            .into_iter()
            .filter(|t| {
                now_ms.saturating_sub(t.observed_at_ms) <= TOPIC_TTL_MS
                    && !st.recent_poll_topics.contains(&t.topic)
            })
            .take(4)
            .map(|t| t.topic)
            .collect()
    }

    pub async fn record_ambient_poll(&self, day: &str, used_topics: &[String]) {
        let day = day.to_string();
        let used = used_topics.to_vec();
        let _ = self
            .store
            .update(|st| {
                if st.ambient_poll_day != day {
                    st.ambient_poll_day = day.clone();
                    st.ambient_poll_count = 0;
                }
                st.ambient_poll_count += 1;
                for t in &used {
                    if !st.recent_poll_topics.contains(t) {
                        st.recent_poll_topics.push(t.clone());
                    }
                }
                if st.recent_poll_topics.len() > 16 {
                    let excess = st.recent_poll_topics.len() - 16;
                    st.recent_poll_topics.drain(0..excess);
                }
                ((), true)
            })
            .await;
    }
}

/// 匿名集計された無害一般名詞3〜4語のみから低コストのお題pollを生成・投稿する。
pub async fn run_ambient_poll_tick(
    ctx: &ModuleContext,
    state_ref: &Arc<Mutex<Option<AichatState>>>,
) {
    let Some(cfg) = ctx.runtime.config.aichat_tl_atmosphere() else {
        return;
    };
    if !cfg.enabled.unwrap_or(false) || !cfg.ambient_poll_enabled.unwrap_or(false) {
        return;
    }
    let max_per_day = cfg
        .ambient_poll_max_per_day
        .unwrap_or(DEFAULT_AMBIENT_POLL_MAX_PER_DAY)
        .max(1);

    let (store, safety_controller, llm_guard) = {
        let guard = state_ref.lock().await;
        let Some(state) = guard.as_ref() else {
            return;
        };
        (
            state.tl_atmosphere_store.clone(),
            state.safety_controller.clone(),
            state.llm_guard.clone(),
        )
    };

    let gcfg = build_guardrail_config(&ctx.runtime.config);
    if !safety_controller.is_feature_enabled(FEATURE_TL_ATMOSPHERE, &gcfg)
        || !safety_controller.is_feature_enabled(FEATURE_AMBIENT_POLL, &gcfg)
    {
        return;
    }

    let now_jst = chrono::Utc::now().with_timezone(&chrono_tz::Asia::Tokyo);
    let hour = chrono::Timelike::hour(&now_jst);
    if !(8..=22).contains(&hour) {
        return;
    }
    let today = now_jst.format("%Y-%m-%d").to_string();
    let now_ms = chrono::Utc::now().timestamp_millis();

    let st = store.load().await;
    if st.suppress_until_ms > now_ms {
        return;
    }
    if st.ambient_poll_day == today && st.ambient_poll_count >= max_per_day {
        return;
    }

    let topics = store.pick_poll_topics(now_ms).await;
    if topics.len() < 2 {
        return;
    }

    match safety_controller.check_autonomous_action(FEATURE_AMBIENT_POLL, None, true, &gcfg) {
        AutonomyActionDecision::Blocked(reason) => {
            tracing::debug!(reason, "ambient_poll blocked");
            return;
        }
        AutonomyActionDecision::Allowed { dry_run: true } => {
            tracing::info!(?topics, "ambient_poll dryRun: skipping poll post");
            return;
        }
        AutonomyActionDecision::Allowed { dry_run: false } => {}
    }

    let joined = topics.join(" / ");
    let prompt = format!(
        "今日のタイムライン全体でふわっと増えていた一般ワード: [{joined}]\n\
         これらの言葉の雰囲気だけから、特定の人や投稿を一切指さないゆるい1行の問いかけ文（60文字以内）と、\n\
         3つの短い投票選択肢（各15文字以内）を JSON で返してください。\n\
         フォーマット: {{\"text\": \"...\", \"choices\": [\"...\", \"...\", \"...\"]}}\n\
         @メンション・URL・固有名詞は禁止です。"
    );
    let (api_url, api_key) = resolve_llm(&ctx.runtime.config);
    let ai_chat = AiChat {
        question: String::new(),
        prompt,
        api: api_url,
        key: api_key,
        from_mention: false,
        friend_name: None,
        grounding: None,
        history: None,
        timeline_context: None,
        playbook_text: None,
        affinity_context: None,
        memory_context: None,
        allow_web_tools: Some(false),
        allow_sentinels: Some(false),
        turn_notice: None,
    };
    let Some(raw) = gen_simple_text(ctx, &llm_guard, &ai_chat).await else {
        return;
    };
    let Some((text, choices)) = parse_ambient_poll_json(&raw) else {
        return;
    };

    let note = CreateNote {
        text: Some(text),
        visibility: Some("public".to_string()),
        poll: Some(CreatePoll {
            choices,
            multiple: Some(false),
            expires_at: None,
            expired_after: Some(12 * 60 * 60 * 1000),
        }),
        ..Default::default()
    };
    if let Err(e) = ctx.runtime.api.create_note(note).await {
        tracing::warn!(error = %e, "ambient_poll failed to post");
    } else {
        store.record_ambient_poll(&today, &topics).await;
        tracing::info!(?topics, "ambient_poll posted");
    }
}

pub fn parse_ambient_poll_json(raw: &str) -> Option<(String, Vec<String>)> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end <= start {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(&raw[start..=end]).ok()?;
    let text = val.get("text")?.as_str()?.trim().to_string();
    if text.is_empty()
        || text.contains('@')
        || text.contains("http://")
        || text.contains("https://")
    {
        return None;
    }
    let choices: Vec<String> = val
        .get("choices")?
        .as_array()?
        .iter()
        .filter_map(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('@') && !s.contains("http"))
        .take(4)
        .map(|s| s.chars().take(25).collect())
        .collect();
    if choices.len() < 2 {
        return None;
    }
    Some((text.chars().take(120).collect(), choices))
}

pub fn resolved_suppress_max_hours(config: &ai_config::Config) -> u64 {
    config
        .aichat_tl_atmosphere()
        .and_then(|c| c.suppress_max_hours)
        .unwrap_or(DEFAULT_SUPPRESS_MAX_HOURS)
        .clamp(1, 6)
}

pub fn resolved_min_unique_users(config: &ai_config::Config) -> usize {
    config
        .aichat_tl_atmosphere()
        .and_then(|c| c.min_unique_users)
        .unwrap_or(DEFAULT_MIN_UNIQUE_USERS)
        .max(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyze_enforces_sybil_resistance_and_detects_tense_mood() {
        // 同一ユーザーの連投は1票に上限化される
        let spam = vec![
            ("u1".to_string(), "コーヒーおいしい".to_string()),
            ("u1".to_string(), "コーヒーもう一杯".to_string()),
            ("u1".to_string(), "コーヒー最高".to_string()),
        ];
        let (mood, topics) = analyze_public_batch(&spam, 3);
        assert_eq!(mood, AtmosphereMood::Calm);
        assert_eq!(topics, vec![]);

        // 3人のユニークユーザーなら採用
        let organic = vec![
            ("u1".to_string(), "コーヒー飲みたい".to_string()),
            ("u2".to_string(), "眠いからコーヒー".to_string()),
            ("u3".to_string(), "寒いしコーヒー淹れる".to_string()),
        ];
        let (_, topics2) = analyze_public_batch(&organic, 3);
        assert_eq!(topics2, vec![("コーヒー".to_string(), 3)]);

        // 複数ユーザーから緊急語が出たら TenseOrSerious
        let tense = vec![
            ("u1".to_string(), "地震きた！".to_string()),
            ("u2".to_string(), "緊急地震速報鳴った".to_string()),
        ];
        let (mood3, _) = analyze_public_batch(&tense, 3);
        assert_eq!(mood3, AtmosphereMood::TenseOrSerious);
    }

    #[test]
    fn parse_ambient_poll_rejects_mentions_and_urls() {
        assert!(
            parse_ambient_poll_json(r#"{"text":"@someone どう？","choices":["A","B"]}"#).is_none()
        );
        let ok = parse_ambient_poll_json(
            r#"{"text":"今日は温かい飲み物が恋しいね。今ほしいのは？","choices":["コーヒー","紅茶","白湯"]}"#,
        );
        assert!(ok.is_some());
        let (_, choices) = ok.unwrap();
        assert_eq!(choices.len(), 3);
    }
}
