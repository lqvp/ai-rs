//! Tool Gap 検知とプラグイン試作 RFC 提案サイクル（Human-in-the-Loop）。
//! T0/T1 の繰り返し失敗カテゴリを構造化記録し、閾値到達時にプラグイン設計案＋テスト雛形を
//! RFC Markdown として生成し master へ承認依頼する。
//! **自動デプロイ・自動 `reload_tools` は絶対に行わない（ADR 0004 厳守）。**

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use ai_core::ModuleContext;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::guardrails::provenance_gate::{
    AutonomyActionDecision, AutonomySafetyController, FEATURE_TOOL_GAP_RFC,
};
use super::json_file_store::JsonFileStore;
use super::module::{build_guardrail_config, AichatState};

const DEFAULT_THRESHOLD_COUNT: usize = 3;
const DEFAULT_WINDOW_DAYS: u64 = 7;
const DEFAULT_MAX_PROPOSALS_PER_WEEK: usize = 1;
const DEFAULT_REJECT_COOLDOWN_DAYS: u64 = 30;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolGapEvent {
    pub category: String,
    pub summary: String,
    pub at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolRfcProposal {
    pub id: String,
    pub category: String,
    pub created_at_ms: i64,
    pub path: String,
    #[serde(default)]
    pub approved: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ToolGapState {
    #[serde(default)]
    pub events: Vec<ToolGapEvent>,
    #[serde(default)]
    pub proposals: Vec<ToolRfcProposal>,
    #[serde(default)]
    pub rejected_until_ms: HashMap<String, i64>,
}

fn normalize_state(raw: serde_json::Value) -> ToolGapState {
    serde_json::from_value(raw).unwrap_or_default()
}

#[derive(Clone)]
pub struct ToolGapStore {
    store: Arc<JsonFileStore<ToolGapState>>,
}

impl ToolGapStore {
    pub fn new(file_path: PathBuf) -> Self {
        Self {
            store: Arc::new(JsonFileStore::new(
                file_path,
                ToolGapState::default,
                normalize_state,
                false,
            )),
        }
    }

    pub async fn load(&self) -> ToolGapState {
        self.store.load().await.unwrap_or_default()
    }

    pub async fn pending_rfc_count(&self) -> usize {
        self.load()
            .await
            .proposals
            .iter()
            .filter(|p| !p.approved)
            .count()
    }

    /// T0/T1 の繰り返し失敗・ツール不足イベントを記録する。
    pub async fn record_gap(&self, category: &str, summary: &str, now_ms: i64, window_days: u64) {
        let cat = sanitize_category(category);
        if cat.is_empty() {
            return;
        }
        let window_ms = (window_days.max(1) as i64) * 86_400_000;
        let ev = ToolGapEvent {
            category: cat,
            summary: summary.chars().take(160).collect(),
            at_ms: now_ms,
        };
        let _ = self
            .store
            .update(|st| {
                st.events
                    .retain(|e| now_ms.saturating_sub(e.at_ms) <= window_ms);
                st.events.push(ev.clone());
                if st.events.len() > 100 {
                    let excess = st.events.len() - 100;
                    st.events.drain(0..excess);
                }
                ((), true)
            })
            .await;
    }

    /// master が却下したカテゴリにクールダウンを設定する。
    pub async fn reject_category(&self, category: &str, now_ms: i64, cooldown_days: u64) {
        let cat = sanitize_category(category);
        if cat.is_empty() {
            return;
        }
        let until = now_ms + (cooldown_days.max(1) as i64) * 86_400_000;
        let _ = self
            .store
            .update(|st| {
                st.rejected_until_ms.insert(cat.clone(), until);
                ((), true)
            })
            .await;
    }

    /// 閾値に達した未提案カテゴリを1つ抽出する。
    pub async fn find_candidate_category(
        &self,
        now_ms: i64,
        threshold: usize,
        window_days: u64,
        max_per_week: usize,
    ) -> Option<(String, Vec<String>)> {
        let st = self.load().await;
        let week_ms = 7 * 86_400_000i64;
        let recent_proposals = st
            .proposals
            .iter()
            .filter(|p| now_ms.saturating_sub(p.created_at_ms) <= week_ms)
            .count();
        if recent_proposals >= max_per_week.max(1) {
            return None;
        }
        let window_ms = (window_days.max(1) as i64) * 86_400_000;
        let mut counts: HashMap<String, Vec<String>> = HashMap::new();
        for ev in &st.events {
            if now_ms.saturating_sub(ev.at_ms) > window_ms {
                continue;
            }
            if st
                .rejected_until_ms
                .get(&ev.category)
                .is_some_and(|&until| until > now_ms)
            {
                continue;
            }
            if st.proposals.iter().any(|p| {
                p.category == ev.category
                    && !p.approved
                    && now_ms.saturating_sub(p.created_at_ms) <= 30 * 86_400_000i64
            }) {
                continue;
            }
            counts
                .entry(ev.category.clone())
                .or_default()
                .push(ev.summary.clone());
        }
        counts
            .into_iter()
            .filter(|(_, items)| items.len() >= threshold.max(2))
            .max_by_key(|(_, items)| items.len())
    }
}

fn sanitize_category(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(40)
        .collect::<String>()
        .to_ascii_lowercase()
}

pub fn render_draft_rfc(category: &str, summaries: &[String]) -> String {
    let bullets = summaries
        .iter()
        .take(5)
        .map(|s| format!("- {s}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "# Tool Gap Draft RFC: `plugin_{category}`\n\n\
         - 状態: **未承認（自動反映禁止・master 確認待ち）**\n\
         - 発生回数: {} 件\n\n\
         ## 観測された詰まり\n{bullets}\n\n\
         ## 推奨プラグイン雛形 (`/workspace/plugins/{category}.py`)\n\
         ```python\n\
         # agent-toolbox plugin draft (要 InstaBox サンドボックス検証 & master 承認)\n\
         TOOL_SPEC = {{\n\
             \"name\": \"plugin_{category}\",\n\
             \"description\": \"Deterministically handle {category} tasks.\",\n\
             \"inputSchema\": {{\"type\": \"object\", \"properties\": {{\"input\": {{\"type\": \"string\"}}}}, \"required\": [\"input\"]}},\n\
         }}\n\n\
         def run(args: dict) -> dict:\n    return {{\"ok\": True, \"result\": args.get(\"input\", \"\")}}\n\
         ```\n\n\
         ## 承認手順\n\
         1. 内容と権限境界を確認する。\n\
         2. 必要なら InstaBox VM 上で単体テストを実行する。\n\
         3. master が明示承認した場合のみ `/workspace/plugins/` へ配置して `reload_tools` を実行する。\n",
        summaries.len()
    )
}

pub async fn run_tool_gap_rfc_tick(
    ctx: &ModuleContext,
    state_ref: &Arc<Mutex<Option<AichatState>>>,
) {
    let Some(cfg) = ctx.runtime.config.aichat_tool_gap_rfc() else {
        return;
    };
    if !cfg.enabled.unwrap_or(false) {
        return;
    }

    let (store, safety_controller) = {
        let guard = state_ref.lock().await;
        let Some(state) = guard.as_ref() else {
            return;
        };
        (
            state.tool_gap_store.clone(),
            state.safety_controller.clone(),
        )
    };

    let gcfg = build_guardrail_config(&ctx.runtime.config);
    if !safety_controller.is_feature_enabled(FEATURE_TOOL_GAP_RFC, &gcfg) {
        return;
    }
    if AutonomySafetyController::is_dry_run(&gcfg) {
        return;
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let threshold = cfg.threshold_count.unwrap_or(DEFAULT_THRESHOLD_COUNT);
    let window_days = cfg.window_days.unwrap_or(DEFAULT_WINDOW_DAYS);
    let max_per_week = cfg
        .max_proposals_per_week
        .unwrap_or(DEFAULT_MAX_PROPOSALS_PER_WEEK);

    let Some((category, summaries)) = store
        .find_candidate_category(now_ms, threshold, window_days, max_per_week)
        .await
    else {
        return;
    };

    let dry_run =
        match safety_controller.check_autonomous_action(FEATURE_TOOL_GAP_RFC, None, false, &gcfg) {
            AutonomyActionDecision::Blocked(reason) => {
                tracing::debug!(reason, "tool_gap_rfc blocked");
                return;
            }
            AutonomyActionDecision::Allowed { dry_run } => dry_run,
        };

    let rfc_body = render_draft_rfc(&category, &summaries);
    if dry_run {
        tracing::info!(category = %category, rfc = %rfc_body, "tool_gap_rfc dryRun: skipping write and notify");
        return;
    }

    let rfc_dir = PathBuf::from(&ctx.runtime.config.bot.memory_dir).join("tool-rfcs");
    let _ = std::fs::create_dir_all(&rfc_dir);
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let rfc_id = format!("rfc-{category}-{stamp}");
    let rfc_path = rfc_dir.join(format!("{rfc_id}.md"));
    if let Err(e) = std::fs::write(&rfc_path, &rfc_body) {
        tracing::warn!(error = %e, "tool_gap_rfc failed to write RFC file");
        return;
    }

    let proposal = ToolRfcProposal {
        id: rfc_id.clone(),
        category: category.clone(),
        created_at_ms: now_ms,
        path: rfc_path.display().to_string(),
        approved: false,
    };
    if let Err(e) = store
        .store
        .update(|st| {
            st.proposals.push(proposal.clone());
            ((), true)
        })
        .await
    {
        tracing::warn!(error = %e, "tool_gap_rfc failed to record proposal; removing generated RFC");
        let _ = std::fs::remove_file(&rfc_path);
        return;
    }

    if let Some(master_id) = ctx
        .runtime
        .config
        .bot
        .master_user_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let notice = format!(
            "[Tool Gap Draft RFC] `{category}` の詰まりを {} 件検知したため、プラグイン試作案を `{}` に保存しました（未適用・確認待ち）。",
            summaries.len(),
            rfc_path.display()
        );
        if let Err(e) = ctx
            .runtime
            .api
            .create_chat_message(master_id, &notice)
            .await
        {
            tracing::warn!(error = %e, "tool_gap_rfc failed to notify master");
        }
    }
}

pub fn resolved_reject_cooldown_days(config: &ai_config::Config) -> u64 {
    config
        .aichat_tool_gap_rfc()
        .and_then(|c| c.reject_cooldown_days)
        .unwrap_or(DEFAULT_REJECT_COOLDOWN_DAYS)
        .max(1)
}

/// ツール実行結果がエラーだった場合に、ツール名だけの安全な要約で失敗カテゴリを記録する。
/// エラー本文やユーザー入力を含めない（RFC へ個人情報を流さないため）。
pub async fn record_tool_gap(
    state_ref: &Arc<Mutex<Option<AichatState>>>,
    config: &ai_config::Config,
    tool_name: &str,
    result: &str,
) {
    let structured_error = serde_json::from_str::<serde_json::Value>(result)
        .ok()
        .and_then(|v| {
            v.get("status")
                .and_then(|s| s.as_str())
                .map(|s| s.eq_ignore_ascii_case("error"))
        })
        .unwrap_or(false);
    if !result.starts_with("Error") && !structured_error {
        return;
    }
    let Some(cfg) = config.aichat_tool_gap_rfc() else {
        return;
    };
    if !cfg.enabled.unwrap_or(false) {
        return;
    }
    let Some((store, safety_controller)) = ({
        let guard = state_ref.lock().await;
        guard
            .as_ref()
            .map(|st| (st.tool_gap_store.clone(), st.safety_controller.clone()))
    }) else {
        return;
    };
    let gcfg = build_guardrail_config(config);
    if !safety_controller.is_feature_enabled(FEATURE_TOOL_GAP_RFC, &gcfg) {
        return;
    }
    let window_days = cfg.window_days.unwrap_or(DEFAULT_WINDOW_DAYS);
    let summary = format!("tool {tool_name} failed");
    store
        .record_gap(
            tool_name,
            &summary,
            chrono::Utc::now().timestamp_millis(),
            window_days,
        )
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp_path(label: &str) -> PathBuf {
        static C: AtomicU64 = AtomicU64::new(0);
        let n = C.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!(
            "ai-rs-toolgap-{}-{label}-{n}.json",
            std::process::id()
        ))
    }

    #[tokio::test]
    async fn triggers_at_threshold_and_respects_reject_cooldown() {
        let p = tmp_path("thr");
        let store = ToolGapStore::new(p.clone());
        let now = 1_700_000_000_000i64;
        store.record_gap("tz_convert", "JST変換ズレ1", now, 7).await;
        store
            .record_gap("tz_convert", "JST変換ズレ2", now + 1000, 7)
            .await;
        assert!(store
            .find_candidate_category(now + 2000, 3, 7, 1)
            .await
            .is_none());

        store
            .record_gap("tz_convert", "JST変換ズレ3", now + 3000, 7)
            .await;
        let cand = store.find_candidate_category(now + 4000, 3, 7, 1).await;
        assert_eq!(cand.as_ref().map(|(c, _)| c.as_str()), Some("tz_convert"));

        store.reject_category("tz_convert", now + 5000, 30).await;
        assert!(store
            .find_candidate_category(now + 6000, 3, 7, 1)
            .await
            .is_none());
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn draft_rfc_keeps_python_return_indent() {
        let rfc = render_draft_rfc("tz_convert", &["JST変換ズレ".to_string()]);
        assert!(rfc.contains("def run(args: dict) -> dict:\n    return"));
    }
}
