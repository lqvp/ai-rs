//! misskey write 操作の exactly-once 状態機械。
//! 送信前の状態を永続化し、途中終了・応答喪失時の再送を照合経由に限定する。

use super::pending_confirmations::sha256_hex;
use crate::aichat::json_file_store::JsonFileStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// Confirmed エントリの有効期間。同じ内容の write を恒久的に禁止しないため、
/// 一定時間を過ぎたら新しい操作として扱う。
pub const CONFIRMED_TTL_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LedgerStatus {
    Prepared,
    Sending,
    Confirmed,
    Unknown,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub endpoint: String,
    pub params_digest: String,
    pub status: LedgerStatus,
    pub created_at: i64,
    pub updated_at: i64,
    pub attempts: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerState {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub entries: HashMap<String, LedgerEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerBegin {
    Proceed,
    AlreadyConfirmed,
    NeedsReconciliation,
}

fn default_version() -> u32 {
    1
}

fn create_default_state() -> LedgerState {
    LedgerState {
        version: 1,
        entries: HashMap::new(),
    }
}

fn normalize_state(raw: serde_json::Value) -> LedgerState {
    serde_json::from_value(raw).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "action ledger schema invalid; using empty state");
        create_default_state()
    })
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// オブジェクトキーをソートした決定論的な JSON 文字列。
pub fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                out.push_str(&canonical_json(&map[*key]));
            }
            out.push('}');
            out
        }
        serde_json::Value::Array(items) => {
            let mut out = String::from("[");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json(item));
            }
            out.push(']');
            out
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// endpoint と正規化引数から作る決定的な操作キー。
pub fn action_key(endpoint: &str, params: &serde_json::Value) -> String {
    let canonical = canonical_json(params);
    sha256_hex(&format!("{endpoint}\n{canonical}"))
}

/// 引数 JSON の正規化 digest。
pub fn params_digest(params: &serde_json::Value) -> String {
    sha256_hex(&canonical_json(params))
}

pub struct ActionLedger {
    store: JsonFileStore<LedgerState>,
}

impl ActionLedger {
    pub fn new(path: PathBuf) -> Self {
        Self {
            store: JsonFileStore::new(path, create_default_state, normalize_state, false),
        }
    }

    /// 操作を開始してよいか判定する。
    /// Sending/Prepared のまま残っている場合は前回プロセスが途中終了した可能性があるため
    /// Unknown へ移し、照合を要求する。
    pub async fn begin(&self, key: &str, endpoint: &str, params_digest: &str) -> LedgerBegin {
        self.begin_at(key, endpoint, params_digest, now_ms()).await
    }

    async fn begin_at(
        &self,
        key: &str,
        endpoint: &str,
        params_digest: &str,
        now: i64,
    ) -> LedgerBegin {
        let result = self
            .store
            .update(|state| {
                let confirmed_expired = state.entries.get(key).is_some_and(|entry| {
                    entry.status == LedgerStatus::Confirmed
                        && now.saturating_sub(entry.updated_at) >= CONFIRMED_TTL_MS
                });
                if confirmed_expired {
                    state.entries.insert(
                        key.to_string(),
                        LedgerEntry {
                            endpoint: endpoint.to_string(),
                            params_digest: params_digest.to_string(),
                            status: LedgerStatus::Sending,
                            created_at: now,
                            updated_at: now,
                            attempts: 1,
                        },
                    );
                    return (LedgerBegin::Proceed, true);
                }
                if let Some(entry) = state.entries.get_mut(key) {
                    match entry.status {
                        LedgerStatus::Confirmed => (LedgerBegin::AlreadyConfirmed, false),
                        LedgerStatus::Unknown => (LedgerBegin::NeedsReconciliation, false),
                        LedgerStatus::Sending | LedgerStatus::Prepared => {
                            entry.status = LedgerStatus::Unknown;
                            entry.updated_at = now;
                            (LedgerBegin::NeedsReconciliation, true)
                        }
                        LedgerStatus::Failed => {
                            entry.status = LedgerStatus::Sending;
                            entry.endpoint = endpoint.to_string();
                            entry.params_digest = params_digest.to_string();
                            entry.updated_at = now;
                            entry.attempts += 1;
                            (LedgerBegin::Proceed, true)
                        }
                    }
                } else {
                    state.entries.insert(
                        key.to_string(),
                        LedgerEntry {
                            endpoint: endpoint.to_string(),
                            params_digest: params_digest.to_string(),
                            status: LedgerStatus::Sending,
                            created_at: now,
                            updated_at: now,
                            attempts: 1,
                        },
                    );
                    (LedgerBegin::Proceed, true)
                }
            })
            .await;
        match result {
            Ok(outcome) => outcome,
            Err(e) => {
                // 台帳が読めない場合は二重実行を避けるため照合側へ倒す。
                tracing::warn!(error = %e, "action ledger update failed");
                LedgerBegin::NeedsReconciliation
            }
        }
    }

    pub async fn mark_confirmed(&self, key: &str) {
        self.set_status(key, LedgerStatus::Confirmed).await;
    }

    pub async fn mark_failed(&self, key: &str) {
        self.set_status(key, LedgerStatus::Failed).await;
    }

    pub async fn mark_unknown(&self, key: &str) {
        self.set_status(key, LedgerStatus::Unknown).await;
    }

    async fn set_status(&self, key: &str, status: LedgerStatus) {
        let result = self
            .store
            .update(|state| {
                let now = now_ms();
                if let Some(entry) = state.entries.get_mut(key) {
                    entry.status = status;
                    entry.updated_at = now;
                    ((), true)
                } else {
                    ((), false)
                }
            })
            .await;
        if let Err(e) = result {
            tracing::warn!(error = %e, "action ledger status update failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "ai-rs-action-ledger-{}-{label}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn ledger(dir: &TempDir) -> ActionLedger {
        ActionLedger::new(dir.path().join("aichat-action-ledger.json"))
    }

    #[test]
    fn action_key_is_independent_of_object_key_order() {
        let a = action_key("notes/create", &json!({"text": "hi", "visibility": "home"}));
        let b = action_key("notes/create", &json!({"visibility": "home", "text": "hi"}));
        assert_eq!(a, b);
        assert_ne!(a, action_key("notes/delete", &json!({"text": "hi"})));
        assert_eq!(
            params_digest(&json!({"a": 1, "b": [2, 3]})),
            params_digest(&json!({"b": [2, 3], "a": 1}))
        );
    }

    #[tokio::test]
    async fn confirmed_operation_is_not_resent() {
        let dir = TempDir::new("confirmed");
        let ledger = ledger(&dir);
        let key = action_key("following/create", &json!({"userId": "u1"}));
        assert_eq!(
            ledger.begin(&key, "following/create", "d").await,
            LedgerBegin::Proceed
        );
        ledger.mark_confirmed(&key).await;
        assert_eq!(
            ledger.begin(&key, "following/create", "d").await,
            LedgerBegin::AlreadyConfirmed
        );
    }

    #[tokio::test]
    async fn unknown_operation_requires_reconciliation() {
        let dir = TempDir::new("unknown");
        let ledger = ledger(&dir);
        let key = action_key("notes/reactions/create", &json!({"noteId": "n1"}));
        assert_eq!(
            ledger.begin(&key, "notes/reactions/create", "d").await,
            LedgerBegin::Proceed
        );
        ledger.mark_unknown(&key).await;
        assert_eq!(
            ledger.begin(&key, "notes/reactions/create", "d").await,
            LedgerBegin::NeedsReconciliation
        );
    }

    #[tokio::test]
    async fn failed_operation_can_be_retried() {
        let dir = TempDir::new("failed");
        let ledger = ledger(&dir);
        let key = action_key("notes/delete", &json!({"noteId": "n1"}));
        assert_eq!(
            ledger.begin(&key, "notes/delete", "d").await,
            LedgerBegin::Proceed
        );
        ledger.mark_failed(&key).await;
        assert_eq!(
            ledger.begin(&key, "notes/delete", "d").await,
            LedgerBegin::Proceed
        );
    }

    #[tokio::test]
    async fn interrupted_sending_requires_reconciliation() {
        let dir = TempDir::new("sending");
        let ledger = ledger(&dir);
        let key = action_key("notes/create", &json!({"text": "hi"}));
        assert_eq!(
            ledger.begin(&key, "notes/create", "d").await,
            LedgerBegin::Proceed
        );
        assert_eq!(
            ledger.begin(&key, "notes/create", "d").await,
            LedgerBegin::NeedsReconciliation
        );
        // Unknown に落ちた後も再照合を要求し続ける
        assert_eq!(
            ledger.begin(&key, "notes/create", "d").await,
            LedgerBegin::NeedsReconciliation
        );
    }

    #[tokio::test]
    async fn ledger_state_persists_across_restart() {
        let dir = TempDir::new("restart");
        let key = action_key("notes/unrenote", &json!({"noteId": "n1"}));
        {
            let first = ledger(&dir);
            assert_eq!(
                first.begin(&key, "notes/unrenote", "d").await,
                LedgerBegin::Proceed
            );
            first.mark_confirmed(&key).await;
        }
        let second = ledger(&dir);
        assert_eq!(
            second.begin(&key, "notes/unrenote", "d").await,
            LedgerBegin::AlreadyConfirmed
        );
    }

    #[tokio::test]
    async fn confirmed_operation_expires_after_ttl() {
        let dir = TempDir::new("ttl");
        let ledger = ledger(&dir);
        let key = action_key("following/create", &json!({"userId": "u1"}));
        assert_eq!(
            ledger.begin(&key, "following/create", "d").await,
            LedgerBegin::Proceed
        );
        ledger.mark_confirmed(&key).await;
        let future = chrono::Utc::now().timestamp_millis() + CONFIRMED_TTL_MS + 1;
        assert_eq!(
            ledger.begin_at(&key, "following/create", "d", future).await,
            LedgerBegin::Proceed
        );
    }
}
