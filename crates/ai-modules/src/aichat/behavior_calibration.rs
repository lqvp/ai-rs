//! 衛生指標に基づく行動パラメータ自己校正。
//! いいね数・返信数などのバズ指標は一切目的関数にせず、
//! 「投稿時間の衝突」「語彙重複」「連続無反応」といった衛生指標だけから
//! ハードクランプ範囲内（1回 ±15% 以内）でクールダウン倍率・自粛係数を微調整する。

use std::path::PathBuf;
use std::sync::Arc;

use ai_core::ModuleContext;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::guardrails::provenance_gate::{AutonomyActionDecision, FEATURE_BEHAVIOR_CALIBRATION};
use super::json_file_store::JsonFileStore;
use super::module::{build_guardrail_config, AichatState};

const DEFAULT_INTERVAL_DAYS: u64 = 7;
const DEFAULT_MAX_DELTA_RATIO: f64 = 0.15;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CalibrationParams {
    /// 独り言クールダウン倍率 [0.8, 1.5]
    pub post_cooldown_multiplier: f64,
    /// 自己スレッド確率係数 [0.5, 1.3]
    pub self_thread_probability_scale: f64,
    /// 低エネルギー時自粛係数 [0.5, 1.2]
    pub low_energy_restraint_scale: f64,
}

impl Default for CalibrationParams {
    fn default() -> Self {
        Self {
            post_cooldown_multiplier: 1.0,
            self_thread_probability_scale: 1.0,
            low_energy_restraint_scale: 1.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HygieneTelemetry {
    #[serde(default)]
    pub posts_total: usize,
    /// 直前の自律投稿から30分以内に重なった回数
    #[serde(default)]
    pub time_collisions: usize,
    /// 直近投稿との語彙重複率が高かった回数
    #[serde(default)]
    pub repetitive_posts: usize,
    #[serde(default)]
    pub last_post_at_ms: i64,
    #[serde(default)]
    pub last_post_head: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BehaviorCalibrationState {
    #[serde(default)]
    pub params: CalibrationParams,
    #[serde(default)]
    pub previous_params: Option<CalibrationParams>,
    #[serde(default)]
    pub telemetry: HygieneTelemetry,
    #[serde(default)]
    pub last_calibrated_at_ms: i64,
}

fn normalize_state(raw: serde_json::Value) -> BehaviorCalibrationState {
    serde_json::from_value(raw).unwrap_or_default()
}

/// 衛生指標から次週のパラメータを計算する（ハードクランプ＋最大変化幅制限）。
pub fn compute_next_params(
    current: &CalibrationParams,
    telemetry: &HygieneTelemetry,
    max_delta_ratio: f64,
) -> CalibrationParams {
    let delta = max_delta_ratio.clamp(0.05, 0.15);
    let mut next = current.clone();
    if telemetry.posts_total < 3 {
        return next;
    }
    let collision_rate = telemetry.time_collisions as f64 / telemetry.posts_total as f64;
    let repeat_rate = telemetry.repetitive_posts as f64 / telemetry.posts_total as f64;

    if collision_rate > 0.25 {
        next.post_cooldown_multiplier =
            (current.post_cooldown_multiplier * (1.0 + delta)).clamp(0.8, 1.5);
        next.self_thread_probability_scale =
            (current.self_thread_probability_scale * (1.0 - delta * 0.5)).clamp(0.5, 1.3);
    } else if collision_rate == 0.0 && repeat_rate == 0.0 {
        // 問題がなければ基準値 1.0 側へ緩やかに戻す
        next.post_cooldown_multiplier =
            limited_step(current.post_cooldown_multiplier, 1.0, delta).clamp(0.8, 1.5);
        next.self_thread_probability_scale =
            limited_step(current.self_thread_probability_scale, 1.0, delta).clamp(0.5, 1.3);
    }

    if repeat_rate > 0.20 {
        next.low_energy_restraint_scale =
            (current.low_energy_restraint_scale * (1.0 - delta)).clamp(0.5, 1.2);
    } else if repeat_rate == 0.0 {
        next.low_energy_restraint_scale =
            limited_step(current.low_energy_restraint_scale, 1.0, delta).clamp(0.5, 1.2);
    }
    next
}

fn limited_step(current: f64, target: f64, delta: f64) -> f64 {
    let max_step = current.abs() * delta;
    current + (target - current).clamp(-max_step, max_step)
}

#[derive(Clone)]
pub struct BehaviorCalibrationStore {
    store: Arc<JsonFileStore<BehaviorCalibrationState>>,
}

impl BehaviorCalibrationStore {
    pub fn new(file_path: PathBuf) -> Self {
        Self {
            store: Arc::new(JsonFileStore::new(
                file_path,
                BehaviorCalibrationState::default,
                normalize_state,
                false,
            )),
        }
    }

    pub async fn load(&self) -> BehaviorCalibrationState {
        self.store.load().await.unwrap_or_default()
    }

    pub async fn params(&self) -> CalibrationParams {
        self.load().await.params
    }

    pub async fn summary_line(&self) -> String {
        let p = self.params().await;
        format!(
            "post_cooldown={:.2}x / self_thread={:.2}x / low_energy={:.2}x",
            p.post_cooldown_multiplier,
            p.self_thread_probability_scale,
            p.low_energy_restraint_scale
        )
    }

    /// 自律投稿の衛生イベントを記録する（時間衝突・冒頭重複のみ）。
    pub async fn record_autonomous_post(&self, text: &str, now_ms: i64) {
        let head: String = text.trim().chars().take(12).collect();
        let _ = self
            .store
            .update(|st| {
                st.telemetry.posts_total += 1;
                if st.telemetry.last_post_at_ms > 0
                    && now_ms.saturating_sub(st.telemetry.last_post_at_ms) < 30 * 60_000
                {
                    st.telemetry.time_collisions += 1;
                }
                if !head.is_empty() && st.telemetry.last_post_head == head {
                    st.telemetry.repetitive_posts += 1;
                }
                st.telemetry.last_post_at_ms = now_ms;
                st.telemetry.last_post_head = head.clone();
                ((), true)
            })
            .await;
    }

    /// 前週のパラメータへワンステップでロールバックする。
    pub async fn rollback(&self) -> Result<bool, String> {
        self.store
            .update(|st| {
                let Some(prev) = st.previous_params.take() else {
                    return (false, false);
                };
                st.params = prev;
                (true, true)
            })
            .await
    }
}

pub async fn run_behavior_calibration_tick(
    ctx: &ModuleContext,
    state_ref: &Arc<Mutex<Option<AichatState>>>,
) {
    let Some(cfg) = ctx.runtime.config.aichat_behavior_calibration() else {
        return;
    };

    let (store, safety_controller) = {
        let guard = state_ref.lock().await;
        let Some(state) = guard.as_ref() else {
            return;
        };
        (
            state.behavior_calibration_store.clone(),
            state.safety_controller.clone(),
        )
    };

    // 運用者が置いたマーカーファイルで前週値へワンステップ戻す（機能の有効/無効に関わらず実行）。
    let rollback_marker = PathBuf::from(&ctx.runtime.config.bot.memory_dir)
        .join("aichat-behavior-calibration.rollback");
    if rollback_marker.exists() {
        match store.rollback().await {
            Ok(true) => {
                let _ = std::fs::remove_file(&rollback_marker);
                tracing::info!("behavior_calibration rolled back by marker");
            }
            Ok(false) => {
                let _ = std::fs::remove_file(&rollback_marker);
                tracing::warn!("behavior_calibration rollback marker found but no previous params");
            }
            Err(e) => {
                tracing::warn!(error = %e, "behavior_calibration failed to persist rollback; keeping marker");
            }
        }
        return;
    }

    if !cfg.enabled.unwrap_or(false) {
        return;
    }

    let gcfg = build_guardrail_config(&ctx.runtime.config);
    if !safety_controller.is_feature_enabled(FEATURE_BEHAVIOR_CALIBRATION, &gcfg) {
        return;
    }

    let interval_ms =
        (cfg.interval_days.unwrap_or(DEFAULT_INTERVAL_DAYS).max(1) as i64) * 86_400_000;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let st = store.load().await;
    if st.last_calibrated_at_ms > 0 && now_ms.saturating_sub(st.last_calibrated_at_ms) < interval_ms
    {
        return;
    }

    let max_delta = cfg.max_delta_ratio.unwrap_or(DEFAULT_MAX_DELTA_RATIO);
    let next = compute_next_params(&st.params, &st.telemetry, max_delta);

    match safety_controller.check_autonomous_action(
        FEATURE_BEHAVIOR_CALIBRATION,
        None,
        false,
        &gcfg,
    ) {
        AutonomyActionDecision::Blocked(reason) => {
            tracing::debug!(reason, "behavior_calibration blocked");
            return;
        }
        AutonomyActionDecision::Allowed { dry_run: true } => {
            tracing::info!(?next, "behavior_calibration dryRun: skipping update");
            return;
        }
        AutonomyActionDecision::Allowed { dry_run: false } => {}
    }

    let _ = store
        .store
        .update(|s| {
            s.previous_params = Some(s.params.clone());
            s.params = next.clone();
            s.last_calibrated_at_ms = now_ms;
            s.telemetry = HygieneTelemetry::default();
            ((), true)
        })
        .await;
    tracing::info!(?next, "behavior_calibration updated");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_and_adjusts_on_high_collision_rate() {
        let cur = CalibrationParams::default();
        let tel = HygieneTelemetry {
            posts_total: 4,
            time_collisions: 2,
            repetitive_posts: 1,
            ..Default::default()
        };
        let next = compute_next_params(&cur, &tel, 0.15);
        assert!(next.post_cooldown_multiplier > 1.0 && next.post_cooldown_multiplier <= 1.15);
        assert!(next.low_energy_restraint_scale < 1.0 && next.low_energy_restraint_scale >= 0.85);
    }

    #[test]
    fn return_to_baseline_respects_max_delta() {
        let cur = CalibrationParams {
            post_cooldown_multiplier: 1.5,
            low_energy_restraint_scale: 0.5,
            ..Default::default()
        };
        let tel = HygieneTelemetry {
            posts_total: 3,
            time_collisions: 0,
            repetitive_posts: 0,
            ..Default::default()
        };
        let next = compute_next_params(&cur, &tel, 0.15);
        assert!((next.post_cooldown_multiplier - 1.275).abs() < 1e-9);
        assert!(next.low_energy_restraint_scale > 0.5 && next.low_energy_restraint_scale < 1.0);
    }
}
