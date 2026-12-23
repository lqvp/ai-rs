//! 自己スレッドでの「言いそびれ・余韻」。
//! 自身の単発独り言に対して10〜15%の低確率で、3〜25分後（夜間帯は翌朝）に
//! 他人からの返信が付いていない場合のみ、最大1階層だけ自己リプをぶら下げる。

use std::path::PathBuf;
use std::sync::Arc;

use ai_core::ModuleContext;
use ai_misskey::CreateNote;
use rand::RngExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::autonomous_posts::{gen_simple_text, resolve_llm};
use super::guardrails::provenance_gate::{AutonomyActionDecision, FEATURE_SELF_THREAD};
use super::json_file_store::JsonFileStore;
use super::module::{build_guardrail_config, AichatState};
use super::types::AiChat;

const DEFAULT_PROBABILITY: f64 = 0.12;
const DEFAULT_MIN_DELAY_MINUTES: u64 = 3;
const DEFAULT_MAX_DELAY_MINUTES: u64 = 25;
const MAX_PENDING_CANDIDATES: usize = 8;
const CANDIDATE_TTL_MS: i64 = 18 * 60 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingSelfThread {
    pub note_id: String,
    pub original_text: String,
    /// 元投稿の公開範囲。返信でも同じ公開範囲を継承する。
    #[serde(default = "default_self_thread_visibility")]
    pub visibility: String,
    /// 元投稿が連合しない設定だったかを継承する。
    #[serde(default)]
    pub local_only: bool,
    pub created_at_ms: i64,
    pub fire_after_ms: i64,
    /// 失敗時の再試行回数。
    #[serde(default)]
    pub attempts: u32,
}

fn default_self_thread_visibility() -> String {
    "home".to_string()
}

fn normalize_self_thread_visibility(raw: &str) -> String {
    match raw {
        "public" | "home" | "followers" => raw.to_string(),
        _ => "home".to_string(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SelfThreadState {
    #[serde(default)]
    pub pending: Vec<PendingSelfThread>,
    #[serde(default)]
    pub completed_note_ids: Vec<String>,
}

fn normalize_state(raw: serde_json::Value) -> SelfThreadState {
    serde_json::from_value(raw).unwrap_or_default()
}

#[derive(Clone)]
pub struct SelfThreadStore {
    store: Arc<JsonFileStore<SelfThreadState>>,
}

pub struct EnqueueParams<'a> {
    pub note_id: &'a str,
    pub text: &'a str,
    pub visibility: &'a str,
    pub local_only: bool,
    pub now_ms: i64,
    pub probability: f64,
    pub min_delay_min: u64,
    pub max_delay_min: u64,
    pub roll: f64,
    pub delay_roll: f64,
}

impl SelfThreadStore {
    pub fn new(file_path: PathBuf) -> Self {
        Self {
            store: Arc::new(JsonFileStore::new(
                file_path,
                SelfThreadState::default,
                normalize_state,
                false,
            )),
        }
    }

    pub async fn load(&self) -> SelfThreadState {
        self.store.load().await.unwrap_or_default()
    }

    /// 独り言投稿直後に候補を確率抽選して登録する。
    pub async fn maybe_enqueue(&self, params: &EnqueueParams<'_>) -> bool {
        let p = params.probability.clamp(0.0, 0.5);
        if params.roll >= p || params.text.trim().is_empty() || params.note_id.trim().is_empty() {
            return false;
        }
        let min_m = params.min_delay_min.max(1);
        let max_m = params.max_delay_min.max(min_m);
        let span_ms = ((max_m - min_m) * 60_000) as f64;
        let delay_ms =
            (min_m * 60_000) as i64 + (span_ms * params.delay_roll.clamp(0.0, 1.0)) as i64;
        let fire_after_ms = defer_if_night_jst(params.now_ms + delay_ms);

        let entry = PendingSelfThread {
            note_id: params.note_id.to_string(),
            original_text: params.text.chars().take(400).collect(),
            visibility: normalize_self_thread_visibility(params.visibility),
            local_only: params.local_only,
            created_at_ms: params.now_ms,
            fire_after_ms,
            attempts: 0,
        };
        let note_id_owned = params.note_id.to_string();
        self.store
            .update(|st| {
                if st.completed_note_ids.contains(&note_id_owned)
                    || st.pending.iter().any(|p| p.note_id == note_id_owned)
                {
                    return (false, false);
                }
                st.pending.push(entry.clone());
                if st.pending.len() > MAX_PENDING_CANDIDATES {
                    let excess = st.pending.len() - MAX_PENDING_CANDIDATES;
                    st.pending.drain(0..excess);
                }
                (true, true)
            })
            .await
            .unwrap_or(false)
    }

    pub async fn pop_due(&self, now_ms: i64) -> Option<PendingSelfThread> {
        self.store
            .update(|st| {
                st.pending
                    .retain(|p| now_ms.saturating_sub(p.created_at_ms) <= CANDIDATE_TTL_MS);
                let Some(idx) = st.pending.iter().position(|p| p.fire_after_ms <= now_ms) else {
                    return (None, true);
                };
                let item = st.pending.remove(idx);
                (Some(item), true)
            })
            .await
            .ok()
            .flatten()
    }

    pub async fn has_due(&self, now_ms: i64) -> bool {
        let st = self.load().await;
        st.pending.iter().any(|p| {
            p.fire_after_ms <= now_ms && now_ms.saturating_sub(p.created_at_ms) <= CANDIDATE_TTL_MS
        })
    }

    pub async fn mark_completed(&self, note_id: &str) {
        let note_id = note_id.to_string();
        let _ = self
            .store
            .update(|st| {
                if !st.completed_note_ids.contains(&note_id) {
                    st.completed_note_ids.push(note_id.clone());
                    if st.completed_note_ids.len() > 100 {
                        let excess = st.completed_note_ids.len() - 100;
                        st.completed_note_ids.drain(0..excess);
                    }
                }
                ((), true)
            })
            .await;
    }

    /// 失敗した候補を遅延付きで戻す。上限回数に達したら false を返す。
    pub async fn requeue(&self, item: PendingSelfThread, now_ms: i64, delay_ms: i64) -> bool {
        let mut item = item;
        item.attempts = item.attempts.saturating_add(1);
        if item.attempts >= 3 {
            return false;
        }
        item.created_at_ms = now_ms;
        item.fire_after_ms = defer_if_night_jst(now_ms + delay_ms);
        self.store
            .update(|st| {
                if st.completed_note_ids.contains(&item.note_id)
                    || st.pending.iter().any(|p| p.note_id == item.note_id)
                {
                    return (false, false);
                }
                st.pending.push(item.clone());
                if st.pending.len() > MAX_PENDING_CANDIDATES {
                    let excess = st.pending.len() - MAX_PENDING_CANDIDATES;
                    st.pending.drain(0..excess);
                }
                (true, true)
            })
            .await
            .unwrap_or(false)
    }
}

/// 予定時刻が JST 0:00〜6:59 なら、同日 JST 7:30 へ繰り延べる。
pub fn defer_if_night_jst(target_ms: i64) -> i64 {
    let Some(utc) = chrono::DateTime::from_timestamp_millis(target_ms) else {
        return target_ms;
    };
    let jst = utc.with_timezone(&chrono_tz::Asia::Tokyo);
    let hour = chrono::Timelike::hour(&jst);
    if hour < 7 {
        let morning = jst
            .date_naive()
            .and_hms_opt(7, 30, 0)
            .and_then(|naive| naive.and_local_timezone(chrono_tz::Asia::Tokyo).single());
        if let Some(m) = morning {
            return m.timestamp_millis();
        }
    }
    target_ms
}

pub async fn enqueue_from_post(
    ctx: &ModuleContext,
    store: &SelfThreadStore,
    note_id: &str,
    text: &str,
    visibility: &str,
    local_only: bool,
    calibration_scale: f64,
) {
    let Some(cfg) = ctx.runtime.config.aichat_self_thread() else {
        return;
    };
    if !cfg.enabled.unwrap_or(false) {
        return;
    }
    let base_prob = cfg.probability.unwrap_or(DEFAULT_PROBABILITY);
    let prob = (base_prob * calibration_scale).clamp(0.0, 0.35);
    let min_delay = cfg.min_delay_minutes.unwrap_or(DEFAULT_MIN_DELAY_MINUTES);
    let max_delay = cfg.max_delay_minutes.unwrap_or(DEFAULT_MAX_DELAY_MINUTES);
    let now_ms = chrono::Utc::now().timestamp_millis();
    let (roll, delay_roll) = {
        let mut rng = rand::rng();
        (rng.random::<f64>(), rng.random::<f64>())
    };
    let _ = store
        .maybe_enqueue(&EnqueueParams {
            note_id,
            text,
            visibility,
            local_only,
            now_ms,
            probability: prob,
            min_delay_min: min_delay,
            max_delay_min: max_delay,
            roll,
            delay_roll,
        })
        .await;
}

pub async fn run_self_thread_tick(
    ctx: &ModuleContext,
    state_ref: &Arc<Mutex<Option<AichatState>>>,
) {
    let Some(cfg) = ctx.runtime.config.aichat_self_thread() else {
        return;
    };
    if !cfg.enabled.unwrap_or(false) {
        return;
    }

    let (store, safety_controller, llm_guard, tl_atmosphere) = {
        let guard = state_ref.lock().await;
        let Some(state) = guard.as_ref() else {
            return;
        };
        (
            state.self_thread_store.clone(),
            state.safety_controller.clone(),
            state.llm_guard.clone(),
            state.tl_atmosphere_store.clone(),
        )
    };

    let gcfg = build_guardrail_config(&ctx.runtime.config);
    if !safety_controller.is_feature_enabled(FEATURE_SELF_THREAD, &gcfg) {
        return;
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let tl_gate_enabled = ctx
        .runtime
        .config
        .aichat_tl_atmosphere()
        .and_then(|c| c.enabled)
        .unwrap_or(false)
        && safety_controller.is_feature_enabled(
            super::guardrails::provenance_gate::FEATURE_TL_ATMOSPHERE,
            &gcfg,
        );
    if tl_gate_enabled && tl_atmosphere.is_suppressed(now_ms).await {
        return;
    }
    if !store.has_due(now_ms).await {
        return;
    }

    match safety_controller.check_autonomous_action(FEATURE_SELF_THREAD, None, true, &gcfg) {
        AutonomyActionDecision::Blocked(reason) => {
            tracing::debug!(reason, "self_thread blocked by guardrail");
            return;
        }
        AutonomyActionDecision::Allowed { dry_run: true } => {
            tracing::info!("self_thread dryRun: skipping without consuming candidates");
            return;
        }
        AutonomyActionDecision::Allowed { dry_run: false } => {}
    }

    let Some(candidate) = store.pop_due(now_ms).await else {
        return;
    };

    // 他人からの返信がすでに付いている場合は割り込まずスキップする。
    let children = match ctx
        .runtime
        .api
        .api::<Vec<serde_json::Value>>(
            "notes/children",
            &serde_json::json!({ "noteId": candidate.note_id, "limit": 5 }),
            true,
        )
        .await
    {
        Ok(children) => children,
        Err(e) => {
            tracing::warn!(error = %e, note_id = %candidate.note_id, "self_thread failed to fetch children; skipping");
            if !store.requeue(candidate, now_ms, 30 * 60_000).await {
                tracing::debug!("self_thread retry limit reached");
            }
            return;
        }
    };
    if !children.is_empty() {
        tracing::debug!(note_id = %candidate.note_id, "self_thread skipped: replies exist");
        store.mark_completed(&candidate.note_id).await;
        return;
    }

    let prompt = format!(
        "あなたはさっき自分のタイムラインに次の独り言を投稿しました。\n\
         元の投稿: 「{}」\n\
         少し時間が経ってから、言いそびれた小さな補足・照れ隠し・軽い自己ツッコミを1〜2文（80文字以内）で書いてください。\n\
         特定の人へのメンション(@)、URL、大げさな宣言は禁止です。自然な普段の口調で本文だけを出力してください。",
        candidate.original_text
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
        if !store.requeue(candidate, now_ms, 30 * 60_000).await {
            tracing::debug!("self_thread retry limit reached");
        }
        return;
    };
    let text = text.trim();
    if text.is_empty()
        || text.contains('@')
        || text.contains("http://")
        || text.contains("https://")
    {
        if !store.requeue(candidate, now_ms, 30 * 60_000).await {
            tracing::debug!("self_thread retry limit reached");
        }
        return;
    }

    // 生成中に空気・返信・kill switch が変わっていたら投稿しない。
    if (tl_gate_enabled
        && tl_atmosphere
            .is_suppressed(chrono::Utc::now().timestamp_millis())
            .await)
        || !safety_controller.is_feature_enabled(FEATURE_SELF_THREAD, &gcfg)
        || matches!(
            safety_controller.check_autonomous_action(FEATURE_SELF_THREAD, None, false, &gcfg),
            AutonomyActionDecision::Blocked(_)
        )
    {
        if !store.requeue(candidate, now_ms, 30 * 60_000).await {
            tracing::debug!("self_thread retry limit reached");
        }
        return;
    }
    let children_after = match ctx
        .runtime
        .api
        .api::<Vec<serde_json::Value>>(
            "notes/children",
            &serde_json::json!({ "noteId": candidate.note_id, "limit": 5 }),
            true,
        )
        .await
    {
        Ok(children) => children,
        Err(e) => {
            tracing::warn!(error = %e, note_id = %candidate.note_id, "self_thread failed to re-fetch children; skipping");
            if !store.requeue(candidate, now_ms, 30 * 60_000).await {
                tracing::debug!("self_thread retry limit reached");
            }
            return;
        }
    };
    if !children_after.is_empty() {
        store.mark_completed(&candidate.note_id).await;
        return;
    }

    let note = CreateNote {
        text: Some(text.chars().take(120).collect()),
        reply_id: Some(candidate.note_id.clone()),
        visibility: Some(candidate.visibility.clone()),
        local_only: Some(candidate.local_only),
        ..Default::default()
    };
    if let Err(e) = ctx.runtime.api.create_note(note).await {
        tracing::warn!(error = %e, "self_thread failed to post reply");
        if !store.requeue(candidate, now_ms, 30 * 60_000).await {
            tracing::debug!("self_thread retry limit reached");
        }
    } else {
        store.mark_completed(&candidate.note_id).await;
        tracing::info!(note_id = %candidate.note_id, "self_thread posted follow-up");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp_path(label: &str) -> PathBuf {
        static C: AtomicU64 = AtomicU64::new(0);
        let n = C.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!(
            "ai-rs-self-thread-{}-{label}-{n}.json",
            std::process::id()
        ))
    }

    #[tokio::test]
    async fn enqueue_and_pop_due_is_single_shot() {
        let p = tmp_path("single");
        let store = SelfThreadStore::new(p.clone());
        let noon_jst = chrono::DateTime::parse_from_rfc3339("2026-12-23T12:00:00+09:00")
            .unwrap()
            .timestamp_millis();
        let ok = store
            .maybe_enqueue(&EnqueueParams {
                note_id: "n1",
                text: "お茶いれる",
                visibility: "public",
                local_only: true,
                now_ms: noon_jst,
                probability: 0.2,
                min_delay_min: 5,
                max_delay_min: 10,
                roll: 0.05,
                delay_roll: 0.0,
            })
            .await;
        assert!(ok);
        assert!(store.pop_due(noon_jst + 60_000).await.is_none());
        let popped = store.pop_due(noon_jst + 6 * 60_000).await;
        let popped = popped.expect("due candidate");
        assert_eq!(popped.note_id, "n1");
        assert!(popped.local_only);
        store.mark_completed("n1").await;
        // 同じ note_id は再登録されない
        let dup = store
            .maybe_enqueue(&EnqueueParams {
                note_id: "n1",
                text: "お茶いれる",
                visibility: "public",
                local_only: false,
                now_ms: noon_jst,
                probability: 0.2,
                min_delay_min: 5,
                max_delay_min: 10,
                roll: 0.01,
                delay_roll: 0.0,
            })
            .await;
        assert!(!dup);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn defer_night_moves_to_morning_730_jst() {
        let night = chrono::DateTime::parse_from_rfc3339("2026-12-23T02:15:00+09:00")
            .unwrap()
            .timestamp_millis();
        let deferred = defer_if_night_jst(night);
        let dt = chrono::DateTime::from_timestamp_millis(deferred)
            .unwrap()
            .with_timezone(&chrono_tz::Asia::Tokyo);
        assert_eq!(chrono::Timelike::hour(&dt), 7);
        assert_eq!(chrono::Timelike::minute(&dt), 30);
    }

    #[test]
    fn visibility_is_inherited_and_unknown_defaults_home() {
        assert_eq!(normalize_self_thread_visibility("public"), "public");
        assert_eq!(normalize_self_thread_visibility("home"), "home");
        assert_eq!(normalize_self_thread_visibility("followers"), "followers");
        assert_eq!(normalize_self_thread_visibility("specified"), "home");
    }
}
