//! llm-usage-guard.ts の移植。LLM 呼び出し予算管理。
//! 日次上限 + 連続エラーバックオフを JSON ファイルで永続化する。
//! structured 系の失敗は独立にカウントし通常生成へ波及させない (TS parity)。

use super::json_file_store::JsonFileStore;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmUsageState {
    pub version: i64,
    #[serde(default)]
    pub day: String,
    #[serde(default)]
    pub calls: i64,
    #[serde(rename = "consecutiveErrors", default)]
    pub consecutive_errors: i64,
    #[serde(rename = "backoffUntil", default)]
    pub backoff_until: i64,
    /// 構造化JSON専用の連続失敗。通常文章生成へは波及させない
    #[serde(rename = "structuredConsecutiveErrors", default)]
    pub structured_consecutive_errors: i64,
    #[serde(rename = "structuredBackoffUntil", default)]
    pub structured_backoff_until: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmFailureKind {
    General,
    Structured,
}

pub enum LlmBudgetDecision {
    Allowed,
    BlockedDailyLimit,
    BlockedErrorBackoff,
}

fn today_key() -> String {
    chrono::Utc::now()
        .with_timezone(&chrono_tz::Asia::Tokyo)
        .format("%Y-%m-%d")
        .to_string()
}

fn create_default_usage_state() -> LlmUsageState {
    LlmUsageState {
        version: 1,
        day: today_key(),
        calls: 0,
        consecutive_errors: 0,
        backoff_until: 0,
        structured_consecutive_errors: 0,
        structured_backoff_until: 0,
    }
}

fn normalize_usage_state(raw: serde_json::Value) -> LlmUsageState {
    serde_json::from_value(raw).unwrap_or_else(|_| create_default_usage_state())
}

fn rollover(state: &mut LlmUsageState, day: &str) {
    if state.day != day {
        state.day = day.to_string();
        state.calls = 0;
    }
}

pub struct LlmUsageGuard {
    store: Arc<JsonFileStore<LlmUsageState>>,
    max_calls_per_day: i64,
    max_consecutive_errors: i64,
    error_backoff_ms: i64,
    enabled: bool,
}

impl LlmUsageGuard {
    pub fn new(
        file_path: PathBuf,
        max_calls_per_day: i64,
        max_consecutive_errors: i64,
        error_backoff_minutes: i64,
        enabled: bool,
    ) -> Self {
        Self {
            store: Arc::new(JsonFileStore::new(
                file_path,
                create_default_usage_state,
                normalize_usage_state,
                false,
            )),
            // 負値は巨大値キャストを防ぐため 0 に丸める。
            // 0 は「全呼び出しを止める」という TS 版の意味論 (callsToday >= 0 は常に真)。
            max_calls_per_day: max_calls_per_day.max(0),
            max_consecutive_errors: max_consecutive_errors.max(1),
            error_backoff_ms: error_backoff_minutes.max(1) * 60_000,
            enabled,
        }
    }

    fn now_ms() -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    pub async fn try_acquire(&self, failure_kind: LlmFailureKind) -> LlmBudgetDecision {
        if !self.enabled {
            return LlmBudgetDecision::Allowed;
        }
        let now_ms = Self::now_ms();
        let day = today_key();
        let max_calls = self.max_calls_per_day;

        let result = self
            .store
            .update(|state| {
                rollover(state, &day);
                if state.backoff_until > now_ms {
                    return (LlmBudgetDecision::BlockedErrorBackoff, true);
                }
                if failure_kind == LlmFailureKind::Structured
                    && state.structured_backoff_until > now_ms
                {
                    return (LlmBudgetDecision::BlockedErrorBackoff, true);
                }
                if state.calls >= max_calls {
                    return (LlmBudgetDecision::BlockedDailyLimit, true);
                }
                state.calls += 1;
                (LlmBudgetDecision::Allowed, true)
            })
            .await;

        match result {
            Ok(decision) => decision,
            Err(e) => {
                // TS parity: 状態更新に失敗しても今回は継続する
                tracing::warn!(error = %e, "llm budget state update failed, continuing");
                LlmBudgetDecision::Allowed
            }
        }
    }

    pub async fn record_outcome(&self, success: bool, failure_kind: LlmFailureKind) {
        if !self.enabled {
            return;
        }
        let now_ms = Self::now_ms();
        let day = today_key();
        let max_errors = self.max_consecutive_errors;
        let backoff_ms = self.error_backoff_ms;

        let _ = self
            .store
            .update(|state| {
                rollover(state, &day);
                if success {
                    state.consecutive_errors = 0;
                    if failure_kind == LlmFailureKind::Structured {
                        state.structured_consecutive_errors = 0;
                    }
                    return ((), true);
                }
                if failure_kind == LlmFailureKind::Structured {
                    state.structured_consecutive_errors += 1;
                    if state.structured_consecutive_errors >= max_errors {
                        state.structured_backoff_until = now_ms + backoff_ms;
                    }
                } else {
                    state.consecutive_errors += 1;
                    if state.consecutive_errors >= max_errors {
                        state.backoff_until = now_ms + backoff_ms;
                    }
                }
                ((), true)
            })
            .await;
    }
}

/// 呼び出し結果の記録レコーダー (TS acquireLlmCallBudget の戻り値 parity)
pub struct LlmOutcomeRecorder {
    guard: Arc<LlmUsageGuard>,
    failure_kind: LlmFailureKind,
}

impl LlmOutcomeRecorder {
    pub async fn record(&self, success: bool, override_kind: Option<LlmFailureKind>) {
        self.guard
            .record_outcome(success, override_kind.unwrap_or(self.failure_kind))
            .await;
    }
}

pub async fn acquire_llm_call_budget(
    guard: &Arc<LlmUsageGuard>,
    failure_kind: LlmFailureKind,
) -> Result<LlmOutcomeRecorder, &'static str> {
    match guard.try_acquire(failure_kind).await {
        LlmBudgetDecision::Allowed => Ok(LlmOutcomeRecorder {
            guard: guard.clone(),
            failure_kind,
        }),
        LlmBudgetDecision::BlockedDailyLimit => {
            tracing::info!(reason = "daily_limit", "llm_budget_blocked");
            Err("daily_limit")
        }
        LlmBudgetDecision::BlockedErrorBackoff => {
            tracing::info!(reason = "error_backoff", "llm_budget_blocked");
            Err("error_backoff")
        }
    }
}
