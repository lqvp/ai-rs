//! memory.json (LokiJS) からのマイグレーション。設計書 §7.2。
//!
//! - LokiJS 特有の `$loki` / `meta` フィールドは除外
//! - JS 由来の型揺れ (null/undefined、数値/文字列混在) は serde default で吸収
//! - 変換は単一トランザクション。元ファイルは変更しない
//! - meta テーブルに `memory_json_migrated` フラグを記録し二重実行を防止

use crate::StoreError;
use rusqlite::Connection;
use serde_json::Value;
use std::path::Path;

pub const MIGRATED_FLAG: &str = "memory_json_migrated";

/// LokiJS の実際のシリアライズ形式 (`root.collections[]` の name 一致) から
/// コレクションの data 配列を取り出す。トップレベルキー形式もフォールバックで
/// 受け付ける (旧来のテストフィクスチャ互換)
fn collection_data<'a>(root: &'a Value, name: &str) -> Option<&'a Vec<Value>> {
    if let Some(cols) = root.get("collections").and_then(Value::as_array) {
        if let Some(data) = cols
            .iter()
            .find(|c| c.get("name").and_then(Value::as_str) == Some(name))
            .and_then(|c| c.get("data"))
            .and_then(Value::as_array)
        {
            return Some(data);
        }
    }
    root.get(name)
        .and_then(|c| c.get("data"))
        .and_then(Value::as_array)
}

/// memory.json を読み込んで SQLite へインポートする。件数サマリを返す。
pub fn import_memory_json(conn: &Connection, path: &Path) -> Result<MigrationSummary, StoreError> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| StoreError::Other(format!("failed to read {}: {e}", path.display())))?;
    let root: Value = serde_json::from_str(&raw)?;

    let mut summary = MigrationSummary::default();
    let tx = conn.unchecked_transaction()?;

    if let Some(friends) = collection_data(&root, "friends") {
        for doc in friends {
            let doc = strip_loki(doc.clone());
            let user = doc.get("user").cloned().unwrap_or(Value::Null);
            let user_id = doc
                .get("userId")
                .and_then(Value::as_str)
                .or_else(|| user.get("id").and_then(Value::as_str))
                .unwrap_or_default()
                .to_string();
            if user_id.is_empty() {
                continue;
            }
            tx.execute(
                "INSERT INTO friends
                 (user_id, user_json, love, married, name, last_interacted_at, per_modules_data_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(user_id) DO UPDATE SET
                   user_json = excluded.user_json,
                   love = excluded.love,
                   married = excluded.married,
                   name = excluded.name,
                   last_interacted_at = excluded.last_interacted_at,
                   per_modules_data_json = excluded.per_modules_data_json",
                rusqlite::params![
                    user_id,
                    user.to_string(),
                    doc.get("love").and_then(Value::as_i64).unwrap_or(0),
                    i64::from(doc.get("married").and_then(Value::as_bool).unwrap_or(false)),
                    doc.get("name").and_then(Value::as_str),
                    doc.get("lastInteractedAt").and_then(Value::as_i64).unwrap_or(0),
                    doc.get("perModulesData").map(Value::to_string),
                ],
            )?;
            summary.friends += 1;
        }
    }

    if let Some(contexts) = collection_data(&root, "contexts") {
        let now = chrono::Utc::now().timestamp_millis();
        for doc in contexts {
            let module = doc
                .get("module")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let target = doc
                .get("noteId")
                .and_then(Value::as_str)
                .or_else(|| doc.get("userId").and_then(Value::as_str))
                .unwrap_or_default();
            if module.is_empty() || target.is_empty() {
                continue;
            }
            tx.execute(
                "INSERT OR REPLACE INTO contexts
                 (module, key, is_chat, target_id, data_json, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
                rusqlite::params![
                    module,
                    doc.get("key").and_then(Value::as_str),
                    i64::from(doc.get("isChat").and_then(Value::as_bool).unwrap_or(false)),
                    target,
                    doc.get("data").map(Value::to_string),
                    now,
                ],
            )?;
            summary.contexts += 1;
        }
    }

    if let Some(timers) = collection_data(&root, "timers") {
        for doc in timers {
            let id = doc.get("id").and_then(Value::as_str).unwrap_or_default();
            let module = doc
                .get("module")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let inserted = doc.get("insertedAt").and_then(Value::as_i64).unwrap_or(0);
            let delay = doc.get("delay").and_then(Value::as_i64).unwrap_or(0);
            if id.is_empty() || module.is_empty() {
                continue;
            }
            tx.execute(
                "INSERT OR REPLACE INTO timers (id, module, fire_at, data_json) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![id, module, inserted + delay, doc.get("data").map(Value::to_string)],
            )?;
            summary.timers += 1;
        }
    }

    if let Some(module_data) = collection_data(&root, "moduleData") {
        for doc in module_data {
            let module = doc
                .get("module")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if module.is_empty() {
                continue;
            }
            let data = doc
                .get("data")
                .cloned()
                .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
            tx.execute(
                "INSERT OR REPLACE INTO module_data (module, data_json) VALUES (?1, ?2)",
                rusqlite::params![module, data.to_string()],
            )?;
            summary.module_data += 1;
        }
    }

    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![MIGRATED_FLAG, chrono::Utc::now().timestamp().to_string()],
    )?;

    tx.commit()?;
    Ok(summary)
}

/// `$loki` / `meta` フィールドを再帰的に除去する。
fn strip_loki(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if k == "$loki" || k == "meta" {
                    continue;
                }
                out.insert(k, strip_loki(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(strip_loki).collect()),
        other => other,
    }
}

#[derive(Debug, Default)]
pub struct MigrationSummary {
    pub friends: usize,
    pub contexts: usize,
    pub timers: usize,
    pub module_data: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn imports_lokijs_collections_format() {
        // 実際の LokiJS シリアライズ形式: コレクションは collections 配列の下に
        // name 付きで入る (トップレベルキーではない) — 本番 memory.json 由来の構造
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.json");
        let doc = serde_json::json!({
            "filename": "/ai/data/memory.json",
            "collections": [
                {"name": "meta", "data": [{"lastWakingAt": 1}]},
                {"name": "friends", "data": [
                    {"userId": "u1", "user": {"id": "u1", "username": "foo"}, "love": 10,
                     "lastInteractedAt": 100, "perModulesData": {}, "$loki": 2,
                     "meta": {"revision": 0}}
                ]},
                {"name": "contexts", "data": [
                    {"module": "talk", "key": "k", "isChat": true, "noteId": "n1",
                     "data": {}, "$loki": 3}
                ]},
                {"name": "timers", "data": [
                    {"id": "t1", "module": "reminder", "insertedAt": 1000, "delay": 500,
                     "data": {}}
                ]},
                {"name": "moduleData", "data": [
                    {"module": "keyword", "data": {"x": 1}}
                ]}
            ]
        });
        std::fs::write(&path, serde_json::to_string(&doc).unwrap()).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        crate::schema::create_tables(&conn).unwrap();
        crate::schema::migrate(&conn).unwrap();
        let summary = import_memory_json(&conn, &path).unwrap();
        assert_eq!(summary.friends, 1);
        assert_eq!(summary.contexts, 1);
        assert_eq!(summary.timers, 1);
        assert_eq!(summary.module_data, 1);
        let love: i64 = conn
            .query_row("SELECT love FROM friends WHERE user_id = 'u1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(love, 10);
    }

    #[test]
    fn strips_loki_fields() {
        let v = serde_json::json!({"a": 1, "$loki": 5, "meta": {"revision": 0}, "nested": {"$loki": 2, "b": 3}});
        let stripped = strip_loki(v);
        assert_eq!(stripped.get("a").unwrap(), 1);
        assert!(stripped.get("$loki").is_none());
        assert!(stripped.get("meta").is_none());
        assert!(stripped.get("nested").unwrap().get("$loki").is_none());
        assert_eq!(stripped.get("nested").unwrap().get("b").unwrap(), 3);
    }

    #[test]
    fn imports_memory_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "friends": {"data": [
                    {"userId": "u1", "user": {"id": "u1", "username": "alice"}, "love": 12, "$loki": 1, "meta": {}}
                ]},
                "timers": {"data": [
                    {"id": "t1", "module": "timer", "insertedAt": 1000, "delay": 500, "data": null}
                ]},
                "moduleData": {"data": [
                    {"module": "dice", "data": {"count": 3}}
                ]}
            })
            .to_string(),
        )
        .unwrap();

        let conn = Connection::open_in_memory().unwrap();
        crate::schema::create_tables(&conn).unwrap();
        let summary = import_memory_json(&conn, &path).unwrap();
        assert_eq!(summary.friends, 1);
        assert_eq!(summary.timers, 1);
        assert_eq!(summary.module_data, 1);

        let fire_at: i64 = conn
            .query_row("SELECT fire_at FROM timers WHERE id = 't1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(fire_at, 1500);

        let flag: String = conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                [MIGRATED_FLAG],
                |r| r.get(0),
            )
            .unwrap();
        assert_ne!(flag, "");
    }
}
