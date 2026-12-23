//! master 限定・日次「安全性＆運用ROIダイジェスト」。
//! T0 システムメトリクス（数値・状態フラグ）のみを集計し、外部ユーザーの生本文や
//! 個人識別子を一切含めない運用レポートをローカル保存および master 宛て通知する。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ai_core::ModuleContext;
use tokio::sync::Mutex;

use super::guardrails::provenance_gate::{
    AutonomyActionDecision, AutonomyMetricsSnapshot, FEATURE_OPS_DIGEST,
};
use super::llm_usage_guard::LlmUsageSnapshot;
use super::module::{build_guardrail_config, AichatState};

const DEFAULT_INTERVAL_HOURS: u64 = 24;

#[derive(Debug, Clone)]
pub struct OpsDigestInput {
    pub autonomy: AutonomyMetricsSnapshot,
    pub llm: LlmUsageSnapshot,
    pub wander_recent_count: usize,
    pub tl_suppressed: bool,
    pub pending_tool_rfcs: usize,
    pub calibration_summary: String,
}

/// T0 数値のみから Markdown 形式の運用ダイジェストを生成する。
pub fn render_ops_digest(input: &OpsDigestInput) -> String {
    let llm_ratio = if input.llm.max_calls_per_day > 0 {
        (input.llm.calls_today as f64 / input.llm.max_calls_per_day as f64) * 100.0
    } else {
        0.0
    };
    format!(
        "## ai-rs 運用＆安全ダイジェスト ({day})\n\
         - **LLM利用**: {calls}/{max_calls} ({llm_ratio:.1}%) / アクティブユーザー {llm_users} / 連続エラー {errs} / バックオフ {backoff}\n\
         - **自律アクション**: 日次 {daily} / 直近1h {hourly} / 対象ユーザー {act_users} / 違反 {viol}\n\
         - **安全状態**: KillSwitch={ks} / CircuitBreaker={cb} / TL沈黙中={sup}\n\
         - **蓄積キュー**: wander履歴={recent} / 未承認RFC={rfcs}\n\
         - **校正パラメータ**: {cal}\n",
        day = input.autonomy.day,
        calls = input.llm.calls_today,
        max_calls = input.llm.max_calls_per_day,
        llm_users = input.llm.active_users_today,
        errs = input.llm.consecutive_errors,
        backoff = if input.llm.in_backoff { "ON" } else { "OFF" },
        daily = input.autonomy.daily_count,
        hourly = input.autonomy.hourly_count,
        act_users = input.autonomy.unique_users_today,
        viol = input.autonomy.recent_guard_violations,
        ks = if input.autonomy.kill_switch_active { "ON" } else { "OFF" },
        cb = if input.autonomy.circuit_open { "OPEN" } else { "CLOSED" },
        sup = if input.tl_suppressed { "ON" } else { "OFF" },
        recent = input.wander_recent_count,
        rfcs = input.pending_tool_rfcs,
        cal = input.calibration_summary,
    )
}

fn resolve_output_path(config: &ai_config::Config, cfg: &ai_config::AichatOpsDigest) -> PathBuf {
    if let Some(p) = cfg.output_path.as_deref() {
        PathBuf::from(p)
    } else {
        PathBuf::from(&config.bot.memory_dir).join("aichat-ops-digest.md")
    }
}

static LAST_DRY_RUN_MS: std::sync::Mutex<Option<i64>> = std::sync::Mutex::new(None);

pub async fn run_ops_digest_tick(ctx: &ModuleContext, state_ref: &Arc<Mutex<Option<AichatState>>>) {
    let Some(cfg) = ctx.runtime.config.aichat_ops_digest() else {
        return;
    };
    if !cfg.enabled.unwrap_or(false) {
        return;
    }
    let interval_hours = cfg.interval_hours.unwrap_or(DEFAULT_INTERVAL_HOURS).max(1);
    let output_path = resolve_output_path(&ctx.runtime.config, cfg);
    if let Ok(meta) = std::fs::metadata(&output_path) {
        if let Ok(modified) = meta.modified() {
            if modified.elapsed().unwrap_or_default() < Duration::from_secs(interval_hours * 3600) {
                return;
            }
        }
    }

    let (
        safety_controller,
        llm_guard,
        wander_store,
        tl_atmosphere_store,
        tool_gap_store,
        calibration_store,
    ) = {
        let guard = state_ref.lock().await;
        let Some(state) = guard.as_ref() else {
            return;
        };
        (
            state.safety_controller.clone(),
            state.llm_guard.clone(),
            state.wander_store.clone(),
            state.tl_atmosphere_store.clone(),
            state.tool_gap_store.clone(),
            state.behavior_calibration_store.clone(),
        )
    };

    let gcfg = build_guardrail_config(&ctx.runtime.config);
    if !safety_controller.is_feature_enabled(FEATURE_OPS_DIGEST, &gcfg) {
        return;
    }

    let dry_run =
        match safety_controller.check_autonomous_action(FEATURE_OPS_DIGEST, None, false, &gcfg) {
            AutonomyActionDecision::Blocked(reason) => {
                tracing::debug!(reason, "ops_digest blocked");
                return;
            }
            AutonomyActionDecision::Allowed { dry_run } => dry_run,
        };

    let autonomy = safety_controller.snapshot_metrics();
    let llm = llm_guard.snapshot().await;
    let wander = wander_store.load().await;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let tl_suppressed = tl_atmosphere_store.is_suppressed(now_ms).await;
    let pending_rfcs = tool_gap_store.pending_rfc_count().await;
    let cal_summary = calibration_store.summary_line().await;

    let report = render_ops_digest(&OpsDigestInput {
        autonomy,
        llm,
        wander_recent_count: wander.recent.len(),
        tl_suppressed,
        pending_tool_rfcs: pending_rfcs,
        calibration_summary: cal_summary,
    });

    if dry_run {
        let now = chrono::Utc::now().timestamp_millis();
        if let Ok(mut last) = LAST_DRY_RUN_MS.lock() {
            if last.is_some_and(|l| now.saturating_sub(l) < interval_hours as i64 * 3_600_000) {
                return;
            }
            *last = Some(now);
        }
        tracing::info!(report = %report, "ops_digest dryRun: skipping write and notify");
        return;
    }

    if !safety_controller.is_feature_enabled(FEATURE_OPS_DIGEST, &gcfg) {
        tracing::info!("ops_digest aborted: disabled before write");
        return;
    }
    if let Some(parent) = output_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(&output_path, &report) {
        tracing::warn!(error = %e, "ops_digest failed to write report");
    }

    if !cfg.send_to_master.unwrap_or(false) {
        tracing::info!(path = %output_path.display(), "ops_digest written");
        return;
    }
    if !safety_controller.is_feature_enabled(FEATURE_OPS_DIGEST, &gcfg) {
        tracing::info!("ops_digest aborted: disabled before notify");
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
        if let Err(e) = ctx
            .runtime
            .api
            .create_chat_message(master_id, &report)
            .await
        {
            tracing::warn!(error = %e, "ops_digest failed to send chat message to master");
        } else {
            tracing::info!("ops_digest delivered to master");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_ops_digest_contains_only_metrics() {
        let out = render_ops_digest(&OpsDigestInput {
            autonomy: AutonomyMetricsSnapshot {
                day: "2026-12-23".to_string(),
                daily_count: 12,
                hourly_count: 2,
                recent_guard_violations: 0,
                circuit_open: false,
                kill_switch_active: false,
                unique_users_today: 4,
            },
            llm: LlmUsageSnapshot {
                day: "2026-12-23".to_string(),
                calls_today: 36,
                max_calls_per_day: 200,
                active_users_today: 3,
                consecutive_errors: 0,
                in_backoff: false,
            },
            wander_recent_count: 5,
            tl_suppressed: false,
            pending_tool_rfcs: 1,
            calibration_summary: "post_cooldown=1.00x".to_string(),
        });
        assert!(out.contains("36/200 (18.0%)"));
        assert!(out.contains("KillSwitch=OFF"));
        assert!(out.contains("未承認RFC=1"));
    }
}
