//! ゆるい定点観測・自由研究ループ。
//! 同時アクティブ最大1件のテーマを週単位で観測し、public タイムラインの全体語彙カウントのみ
//! （個人識別子・原文は一切保持しない）を記録する。期間満了かつサンプル下限達成時だけ
//! 「言えること／言えないこと」を緩く共有し、因果の断定は行わない。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use ai_core::ModuleContext;
use ai_misskey::CreateNote;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::autonomous_posts::{gen_simple_text, resolve_llm};
use super::guardrails::provenance_gate::{AutonomyActionDecision, FEATURE_INQUIRY_PROJECT};
use super::json_file_store::JsonFileStore;
use super::module::{build_guardrail_config, AichatState};
use super::types::AiChat;

const DEFAULT_DURATION_DAYS: u64 = 7;
const DEFAULT_MIN_SAMPLES: usize = 30;

struct InquiryTheme {
    id: &'static str,
    title: &'static str,
    keywords: &'static [&'static str],
}

const PRESET_THEMES: &[InquiryTheme] = &[
    InquiryTheme {
        id: "afternoon_rest",
        title: "時間帯ごとの「眠い・ひと休み」語彙の出やすさ",
        keywords: &["眠い", "ねむい", "ひと休み", "休憩", "昼寝"],
    },
    InquiryTheme {
        id: "warm_drinks",
        title: "朝と夜で温かい飲み物トークはどれくらい違うか",
        keywords: &["コーヒー", "お茶", "紅茶", "ココア", "白湯"],
    },
    InquiryTheme {
        id: "evening_food",
        title: "夕方〜夜のごはん・甘いもの話題のピーク時間帯",
        keywords: &["ごはん", "晩ごはん", "ラーメン", "甘いもの", "お菓子"],
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum InquiryPhase {
    #[default]
    Idle,
    Observing,
    Concluded,
    Archived,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ActiveInquiry {
    pub theme_id: String,
    pub title: String,
    pub phase: InquiryPhase,
    pub started_at_ms: i64,
    pub ends_at_ms: i64,
    pub total_notes_observed: usize,
    /// 時間帯バケット ("morning" | "afternoon" | "evening" | "night") -> マッチ数
    #[serde(default)]
    pub bucket_hits: HashMap<String, usize>,
    #[serde(default)]
    pub bucket_totals: HashMap<String, usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct InquiryProjectState {
    pub active: Option<ActiveInquiry>,
    #[serde(default)]
    pub next_theme_index: usize,
    #[serde(default)]
    pub completed_count: usize,
}

fn normalize_state(raw: serde_json::Value) -> InquiryProjectState {
    serde_json::from_value(raw).unwrap_or_default()
}

pub fn hour_bucket_jst(hour_jst: u32) -> &'static str {
    match hour_jst {
        6..=11 => "morning",
        12..=17 => "afternoon",
        18..=22 => "evening",
        _ => "night",
    }
}

#[derive(Clone)]
pub struct InquiryProjectStore {
    store: Arc<JsonFileStore<InquiryProjectState>>,
}

impl InquiryProjectStore {
    pub fn new(file_path: PathBuf) -> Self {
        Self {
            store: Arc::new(JsonFileStore::new(
                file_path,
                InquiryProjectState::default,
                normalize_state,
                false,
            )),
        }
    }

    pub async fn load(&self) -> InquiryProjectState {
        self.store.load().await.unwrap_or_default()
    }

    /// 公開テキスト群の全体語彙カウントのみを記録する（個人ID・本文は一切保存しない）。
    pub async fn observe_public_texts(
        &self,
        texts: &[String],
        hour_jst: u32,
        now_ms: i64,
        duration_days: u64,
    ) {
        if texts.is_empty() {
            return;
        }
        let dur_ms = (duration_days.max(1) as i64) * 86_400_000;
        let bucket = hour_bucket_jst(hour_jst).to_string();
        let texts_owned = texts.to_vec();
        let _ =
            self.store
                .update(|st| {
                    if st.active.as_ref().is_some_and(|a| {
                        a.phase == InquiryPhase::Observing && now_ms >= a.ends_at_ms
                    }) {
                        if let Some(mut finished) = st.active.take() {
                            finished.phase = InquiryPhase::Concluded;
                            st.completed_count += 1;
                        }
                    }
                    if st.active.is_none() {
                        let theme = &PRESET_THEMES[st.next_theme_index % PRESET_THEMES.len()];
                        st.next_theme_index = st.next_theme_index.wrapping_add(1);
                        st.active = Some(ActiveInquiry {
                            theme_id: theme.id.to_string(),
                            title: theme.title.to_string(),
                            phase: InquiryPhase::Observing,
                            started_at_ms: now_ms,
                            ends_at_ms: now_ms + dur_ms,
                            total_notes_observed: 0,
                            bucket_hits: HashMap::new(),
                            bucket_totals: HashMap::new(),
                        });
                    }
                    let Some(active) = st.active.as_mut() else {
                        return ((), false);
                    };
                    if active.phase != InquiryPhase::Observing || now_ms >= active.ends_at_ms {
                        return ((), false);
                    }
                    let keywords = PRESET_THEMES
                        .iter()
                        .find(|t| t.id == active.theme_id)
                        .map_or(&[][..], |t| t.keywords);
                    let mut hits = 0usize;
                    for text in &texts_owned {
                        if keywords.iter().any(|kw| text.contains(kw)) {
                            hits += 1;
                        }
                    }
                    active.total_notes_observed += texts_owned.len();
                    *active.bucket_totals.entry(bucket.clone()).or_insert(0) += texts_owned.len();
                    *active.bucket_hits.entry(bucket.clone()).or_insert(0) += hits;
                    ((), true)
                })
                .await;
    }

    pub async fn take_matured_project(&self, now_ms: i64) -> Option<ActiveInquiry> {
        self.store
            .update(|st| {
                let is_due = st
                    .active
                    .as_ref()
                    .is_some_and(|a| a.phase == InquiryPhase::Observing && now_ms >= a.ends_at_ms);
                if !is_due {
                    return (None, false);
                }
                let mut finished = st.active.take().unwrap();
                finished.phase = InquiryPhase::Concluded;
                st.completed_count += 1;
                (Some(finished), true)
            })
            .await
            .ok()
            .flatten()
    }

    pub async fn peek_matured_project(&self, now_ms: i64) -> Option<ActiveInquiry> {
        let st = self.load().await;
        st.active
            .filter(|a| a.phase == InquiryPhase::Observing && now_ms >= a.ends_at_ms)
    }

    pub async fn finish_matured_project(&self, now_ms: i64) {
        let _ =
            self.store
                .update(|st| {
                    let is_due = st.active.as_ref().is_some_and(|a| {
                        a.phase == InquiryPhase::Observing && now_ms >= a.ends_at_ms
                    });
                    if !is_due {
                        return ((), false);
                    }
                    let mut finished = st.active.take().unwrap();
                    finished.phase = InquiryPhase::Concluded;
                    st.completed_count += 1;
                    ((), true)
                })
                .await;
    }
}

pub fn format_inquiry_stats(project: &ActiveInquiry) -> String {
    let mut lines = vec![
        format!("テーマ: {}", project.title),
        format!("観測ノート総数: {}", project.total_notes_observed),
    ];
    for bucket in ["morning", "afternoon", "evening", "night"] {
        let total = project.bucket_totals.get(bucket).copied().unwrap_or(0);
        let hits = project.bucket_hits.get(bucket).copied().unwrap_or(0);
        let pct = if total > 0 {
            (hits as f64 / total as f64) * 100.0
        } else {
            0.0
        };
        lines.push(format!("- {bucket}: {hits}/{total} ({pct:.1}%)"));
    }
    lines.join("\n")
}

pub async fn run_inquiry_project_tick(
    ctx: &ModuleContext,
    state_ref: &Arc<Mutex<Option<AichatState>>>,
) {
    let Some(cfg) = ctx.runtime.config.aichat_inquiry_project() else {
        return;
    };
    if !cfg.enabled.unwrap_or(false) {
        return;
    }
    let min_samples = cfg.min_samples.unwrap_or(DEFAULT_MIN_SAMPLES).max(10);

    let (store, safety_controller, llm_guard, tl_atmosphere) = {
        let guard = state_ref.lock().await;
        let Some(state) = guard.as_ref() else {
            return;
        };
        (
            state.inquiry_project_store.clone(),
            state.safety_controller.clone(),
            state.llm_guard.clone(),
            state.tl_atmosphere_store.clone(),
        )
    };

    let gcfg = build_guardrail_config(&ctx.runtime.config);
    if !safety_controller.is_feature_enabled(FEATURE_INQUIRY_PROJECT, &gcfg) {
        return;
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    if tl_atmosphere.is_suppressed(now_ms).await {
        return;
    }
    let Some(project) = store.peek_matured_project(now_ms).await else {
        return;
    };

    if project.total_notes_observed < min_samples {
        tracing::info!(
            theme = %project.theme_id,
            samples = project.total_notes_observed,
            min_samples,
            "inquiry_project archived without posting: insufficient samples"
        );
        store.finish_matured_project(now_ms).await;
        return;
    }

    if !cfg.post_results.unwrap_or(true) {
        store.finish_matured_project(now_ms).await;
        return;
    }

    match safety_controller.check_autonomous_action(FEATURE_INQUIRY_PROJECT, None, true, &gcfg) {
        AutonomyActionDecision::Blocked(reason) => {
            tracing::debug!(reason, "inquiry_project blocked");
            return;
        }
        AutonomyActionDecision::Allowed { dry_run: true } => {
            tracing::info!(theme = %project.theme_id, "inquiry_project dryRun: skipping post");
            return;
        }
        AutonomyActionDecision::Allowed { dry_run: false } => {}
    }

    let stats = format_inquiry_stats(&project);
    let prompt = format!(
        "以下の公開タイムラインのざっくり語彙集計結果を見て、ゆるい自由研究のまとめを1〜2文（120文字以内）で書いてください。\n\
         因果関係は断定せず、「〜な気がする」「あくまでざっくり集計だけど」のように控えめにしてください。\n\
         特定の人への言及・@メンション・URLは禁止です。\n\n{stats}"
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
    let Some(text) = gen_simple_text(ctx, &llm_guard, &ai_chat).await else {
        return;
    };
    let text = text.trim();
    if text.is_empty() || text.contains('@') || text.contains("http") {
        return;
    }

    // 生成中に空気・kill switch が変わっていたら投稿せず、次回へ持ち越す。
    let now_ms = chrono::Utc::now().timestamp_millis();
    if tl_atmosphere.is_suppressed(now_ms).await
        || !safety_controller.is_feature_enabled(FEATURE_INQUIRY_PROJECT, &gcfg)
    {
        return;
    }
    if matches!(
        safety_controller.check_autonomous_action(FEATURE_INQUIRY_PROJECT, None, false, &gcfg),
        AutonomyActionDecision::Blocked(_)
    ) {
        return;
    }

    let note = CreateNote {
        text: Some(text.chars().take(150).collect()),
        visibility: Some("public".to_string()),
        ..Default::default()
    };
    if let Err(e) = ctx.runtime.api.create_note(note).await {
        tracing::warn!(error = %e, "inquiry_project failed to post summary");
    } else {
        store.finish_matured_project(now_ms).await;
        tracing::info!(theme = %project.theme_id, "inquiry_project posted summary");
    }
}

pub fn resolved_duration_days(config: &ai_config::Config) -> u64 {
    config
        .aichat_inquiry_project()
        .and_then(|c| c.duration_days)
        .unwrap_or(DEFAULT_DURATION_DAYS)
        .max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp_path(label: &str) -> PathBuf {
        static C: AtomicU64 = AtomicU64::new(0);
        let n = C.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!(
            "ai-rs-inquiry-{}-{label}-{n}.json",
            std::process::id()
        ))
    }

    #[tokio::test]
    async fn observes_counts_only_and_concludes_after_duration() {
        let p = tmp_path("obs");
        let store = InquiryProjectStore::new(p.clone());
        let t0 = 1_700_000_000_000i64;
        store
            .observe_public_texts(
                &[
                    "午後めっちゃ眠い".to_string(),
                    "普通に作業してる".to_string(),
                ],
                14,
                t0,
                7,
            )
            .await;
        assert!(store.take_matured_project(t0 + 86_400_000).await.is_none());
        let done = store.take_matured_project(t0 + 8 * 86_400_000).await;
        assert!(done.is_some());
        let proj = done.unwrap();
        assert_eq!(proj.total_notes_observed, 2);
        assert_eq!(proj.bucket_hits.get("afternoon").copied(), Some(1));
        let _ = std::fs::remove_file(p);
    }
}
