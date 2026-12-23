//! llm-usage-guard.ts の移植。LLM 呼び出し予算管理。
//! 日次上限 + 連続エラーバックオフを JSON ファイルで永続化する。
//! structured 系の失敗は独立にカウントし通常生成へ波及させない (TS parity)。

use super::json_file_store::JsonFileStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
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
    /// ユーザー別の日次呼び出し回数 (user id -> count)
    #[serde(rename = "userDaily", default)]
    pub user_daily: HashMap<String, i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmFailureKind {
    General,
    Structured,
}

pub enum LlmBudgetDecision {
    Allowed,
    BlockedDailyLimit,
    BlockedUserDailyLimit,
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
        user_daily: HashMap::new(),
    }
}

fn normalize_usage_state(raw: serde_json::Value) -> LlmUsageState {
    serde_json::from_value(raw).unwrap_or_else(|_| create_default_usage_state())
}

fn rollover(state: &mut LlmUsageState, day: &str) {
    if state.day != day {
        state.day = day.to_string();
        state.calls = 0;
        state.user_daily.clear();
    }
}

pub struct LlmUsageGuard {
    store: Arc<JsonFileStore<LlmUsageState>>,
    max_calls_per_day: i64,
    max_calls_per_user_per_day: i64,
    max_consecutive_errors: i64,
    error_backoff_ms: i64,
    enabled: bool,
}

impl LlmUsageGuard {
    pub fn new(
        file_path: PathBuf,
        max_calls_per_day: i64,
        max_calls_per_user_per_day: i64,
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
            max_calls_per_user_per_day: max_calls_per_user_per_day.max(1),
            max_consecutive_errors: max_consecutive_errors.max(1),
            error_backoff_ms: error_backoff_minutes.max(1) * 60_000,
            enabled,
        }
    }

    fn now_ms() -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    pub async fn try_acquire(&self, failure_kind: LlmFailureKind) -> LlmBudgetDecision {
        self.try_acquire_for_user(None, failure_kind).await
    }

    pub async fn try_acquire_for_user(
        &self,
        user_id: Option<&str>,
        failure_kind: LlmFailureKind,
    ) -> LlmBudgetDecision {
        if !self.enabled {
            return LlmBudgetDecision::Allowed;
        }
        let now_ms = Self::now_ms();
        let day = today_key();
        let max_calls = self.max_calls_per_day;
        let max_calls_per_user = self.max_calls_per_user_per_day;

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
                if let Some(uid) = user_id {
                    let user_calls = state.user_daily.get(uid).copied().unwrap_or(0);
                    if user_calls >= max_calls_per_user {
                        return (LlmBudgetDecision::BlockedUserDailyLimit, true);
                    }
                }
                state.calls += 1;
                if let Some(uid) = user_id {
                    *state.user_daily.entry(uid.to_string()).or_insert(0) += 1;
                }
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

    /// 運用ダイジェスト用の日次 LLM 使用状況スナップショット（T0 数値のみ）。
    pub async fn snapshot(&self) -> LlmUsageSnapshot {
        let state = self
            .store
            .load()
            .await
            .unwrap_or_else(|_| create_default_usage_state());
        let today = today_key();
        let calls_today = if state.day == today { state.calls } else { 0 };
        let active_users_today = if state.day == today {
            state.user_daily.len()
        } else {
            0
        };
        let now_ms = Self::now_ms();
        LlmUsageSnapshot {
            day: today,
            calls_today,
            max_calls_per_day: self.max_calls_per_day,
            active_users_today,
            consecutive_errors: state.consecutive_errors,
            in_backoff: state.backoff_until > now_ms,
        }
    }
}

/// 運用ダイジェスト用の LLM 利用状況サマリ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmUsageSnapshot {
    pub day: String,
    pub calls_today: i64,
    pub max_calls_per_day: i64,
    pub active_users_today: usize,
    pub consecutive_errors: i64,
    pub in_backoff: bool,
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
    acquire_llm_call_budget_for_user(guard, None, failure_kind).await
}

pub async fn acquire_llm_call_budget_for_user(
    guard: &Arc<LlmUsageGuard>,
    user_id: Option<&str>,
    failure_kind: LlmFailureKind,
) -> Result<LlmOutcomeRecorder, &'static str> {
    match guard.try_acquire_for_user(user_id, failure_kind).await {
        LlmBudgetDecision::Allowed => Ok(LlmOutcomeRecorder {
            guard: guard.clone(),
            failure_kind,
        }),
        LlmBudgetDecision::BlockedDailyLimit => {
            tracing::info!(reason = "daily_limit", "llm_budget_blocked");
            Err("daily_limit")
        }
        LlmBudgetDecision::BlockedUserDailyLimit => {
            tracing::info!(reason = "user_daily_limit", "llm_budget_blocked");
            Err("user_daily_limit")
        }
        LlmBudgetDecision::BlockedErrorBackoff => {
            tracing::info!(reason = "error_backoff", "llm_budget_blocked");
            Err("error_backoff")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_guard_path(label: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!(
            "aichat-llm-guard-{}-{label}-{n}.json",
            std::process::id()
        ))
    }

    fn make_guard(path: PathBuf, max_calls: i64, max_per_user: i64) -> Arc<LlmUsageGuard> {
        Arc::new(LlmUsageGuard::new(
            path,
            max_calls,
            max_per_user,
            5,
            30,
            true,
        ))
    }

    fn cleanup(path: &PathBuf) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(path.with_extension("tmp"));
    }

    #[tokio::test]
    async fn user_daily_limit_is_isolated_per_user() {
        let path = temp_guard_path("per-user");
        let guard = make_guard(path.clone(), 100, 2);
        for _ in 0..2 {
            assert!(matches!(
                guard
                    .try_acquire_for_user(Some("u1"), LlmFailureKind::General)
                    .await,
                LlmBudgetDecision::Allowed
            ));
        }
        assert!(matches!(
            guard
                .try_acquire_for_user(Some("u1"), LlmFailureKind::General)
                .await,
            LlmBudgetDecision::BlockedUserDailyLimit
        ));
        // 別ユーザーは独立して許可される
        assert!(
            acquire_llm_call_budget_for_user(&guard, Some("u2"), LlmFailureKind::General)
                .await
                .is_ok()
        );
        assert!(
            acquire_llm_call_budget_for_user(&guard, Some("u2"), LlmFailureKind::General)
                .await
                .is_ok()
        );
        assert_eq!(
            acquire_llm_call_budget_for_user(&guard, Some("u2"), LlmFailureKind::General)
                .await
                .err(),
            Some("user_daily_limit")
        );
        cleanup(&path);
    }

    #[tokio::test]
    async fn global_daily_limit_applies_to_all_users() {
        let path = temp_guard_path("global");
        let guard = make_guard(path.clone(), 2, 10);
        assert!(matches!(
            guard
                .try_acquire_for_user(Some("u1"), LlmFailureKind::General)
                .await,
            LlmBudgetDecision::Allowed
        ));
        assert!(matches!(
            guard
                .try_acquire_for_user(Some("u2"), LlmFailureKind::General)
                .await,
            LlmBudgetDecision::Allowed
        ));
        assert!(matches!(
            guard
                .try_acquire_for_user(Some("u3"), LlmFailureKind::General)
                .await,
            LlmBudgetDecision::BlockedDailyLimit
        ));
        assert_eq!(
            acquire_llm_call_budget_for_user(&guard, Some("u3"), LlmFailureKind::General)
                .await
                .err(),
            Some("daily_limit")
        );
        cleanup(&path);
    }

    #[tokio::test]
    async fn rollover_clears_user_daily_counts() {
        let path = temp_guard_path("rollover");
        let old_state = serde_json::json!({
            "version": 1,
            "day": "2000-01-01",
            "calls": 100,
            "consecutiveErrors": 0,
            "backoffUntil": 0,
            "structuredConsecutiveErrors": 0,
            "structuredBackoffUntil": 0,
            "userDaily": { "u1": 10 }
        });
        std::fs::write(&path, old_state.to_string()).expect("write old state");
        let guard = make_guard(path.clone(), 100, 1);
        // 旧日の userDaily が残っていれば拒否されるが、rollover でクリアされる
        assert!(matches!(
            guard
                .try_acquire_for_user(Some("u1"), LlmFailureKind::General)
                .await,
            LlmBudgetDecision::Allowed
        ));
        assert!(matches!(
            guard
                .try_acquire_for_user(Some("u1"), LlmFailureKind::General)
                .await,
            LlmBudgetDecision::BlockedUserDailyLimit
        ));
        cleanup(&path);
    }

    #[tokio::test]
    async fn non_positive_user_limit_is_clamped_to_one() {
        let path = temp_guard_path("clamp");
        let guard = make_guard(path.clone(), 100, 0);
        assert!(matches!(
            guard
                .try_acquire_for_user(Some("u1"), LlmFailureKind::General)
                .await,
            LlmBudgetDecision::Allowed
        ));
        assert!(matches!(
            guard
                .try_acquire_for_user(Some("u1"), LlmFailureKind::General)
                .await,
            LlmBudgetDecision::BlockedUserDailyLimit
        ));
        cleanup(&path);
    }
}
