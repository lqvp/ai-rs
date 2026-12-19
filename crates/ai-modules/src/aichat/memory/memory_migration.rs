//! memory/memory-migration.ts の移植。
//! legacy loki の aichatMemory と affinity notes からの移行。

use super::memory_normalize::{
    clamp_importance, normalize_memory_key, normalize_tags, sanitize_memory_content,
};
use super::types::{MemoryEntry, MemorySource};

const VALID_LEGACY_KINDS: [&str; 3] = ["fact", "episode", "preference"];

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// legacy loki メモリの移行 (TS migrateLegacyAichatMemory parity)
pub fn migrate_legacy_aichat_memory(raw_memory_json: &serde_json::Value) -> Vec<MemoryEntry> {
    let now = now_ms();
    let collections = raw_memory_json
        .get("collections")
        .and_then(|c| c.as_array());
    let Some(collections) = collections else {
        return Vec::new();
    };
    let collection = collections
        .iter()
        .find(|c| c.get("name").and_then(|n| n.as_str()) == Some("aichatMemory"));
    let Some(collection) = collection else {
        return Vec::new();
    };
    let Some(data) = collection.get("data").and_then(|d| d.as_array()) else {
        return Vec::new();
    };

    let mut entries = Vec::new();
    for raw in data {
        let Some(user_id) = raw.get("userId").and_then(|u| u.as_str()) else {
            continue;
        };
        let Some(content) = raw
            .get("content")
            .and_then(|c| c.as_str())
            .and_then(sanitize_memory_content)
        else {
            continue;
        };
        let Some(kind) = raw
            .get("kind")
            .and_then(|k| k.as_str())
            .filter(|k| VALID_LEGACY_KINDS.contains(k))
        else {
            continue;
        };

        let legacy_id = raw
            .get("id")
            .and_then(|i| i.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let created_at = raw.get("createdAt").and_then(|c| c.as_i64()).unwrap_or(now);
        let importance = clamp_importance(
            raw.get("importance")
                .and_then(|i| i.as_f64())
                .unwrap_or(f64::NAN),
        );
        let archived = raw.get("archivedAt").is_some() || importance <= 2;
        let superseded = raw
            .get("supersededBy")
            .and_then(|s| s.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        let scope = if kind == "episode" {
            "interaction"
        } else {
            "user"
        };

        let memory_key = {
            let key = normalize_memory_key(&format!("legacy:{kind}:{legacy_id}"), "");
            if key.is_empty() {
                format!("{kind}:legacy:{legacy_id}")
            } else {
                key
            }
        };

        entries.push(MemoryEntry {
            id: format!("legacy-{legacy_id}"),
            schema_version: 1,
            scope: scope.to_string(),
            user_id: Some(user_id.to_string()),
            kind: kind.to_string(),
            content,
            memory_key,
            tags: normalize_tags(
                &raw.get("tags")
                    .and_then(|t| t.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|t| t.as_str().map(|s| s.to_string()))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
            ),
            importance,
            confidence: if importance >= 4 { 0.75 } else { 0.6 },
            first_seen_at: created_at,
            last_confirmed_at: created_at,
            created_at,
            updated_at: now,
            expires_at: None,
            status: if archived {
                "archived".to_string()
            } else if superseded {
                "superseded".to_string()
            } else {
                "active".to_string()
            },
            visibility: Some("private".to_string()),
            superseded_by: if superseded {
                raw.get("supersededBy")
                    .and_then(|s| s.as_str())
                    .map(|s| format!("legacy-{s}"))
            } else {
                None
            },
            archived_at: raw
                .get("archivedAt")
                .and_then(|a| a.as_i64())
                .or(if archived { Some(now) } else { None }),
            source: MemorySource {
                extraction: "legacy_migration".to_string(),
                note_ids: None,
                conversation_key: None,
                evidence: Some("legacy aichatMemory migration".to_string()),
            },
        });
    }
    entries
}

/// affinity notes の移行 (TS migrateAffinityNotes parity — 低confidence の user fact)
pub fn migrate_affinity_notes(
    users: &[(String, Option<String>, Option<String>)], // (acct, user_id, notes)
) -> Vec<MemoryEntry> {
    let now = now_ms();
    let mut entries = Vec::new();
    for (acct, user_id, notes) in users {
        let Some(notes) = notes else { continue };
        let Some(content) = sanitize_memory_content(notes) else {
            continue;
        };
        let Some(user_id) = user_id else { continue };
        let memory_key = {
            let key = normalize_memory_key(&format!("affinity_note:{acct}"), "");
            if key.is_empty() {
                format!("affinity_note:{user_id}")
            } else {
                key
            }
        };
        entries.push(MemoryEntry {
            id: format!("affinity-note-{user_id}"),
            schema_version: 1,
            scope: "user".to_string(),
            user_id: Some(user_id.clone()),
            kind: "fact".to_string(),
            content,
            memory_key,
            tags: vec!["affinity-note".to_string()],
            importance: 2,
            confidence: 0.45,
            first_seen_at: now,
            last_confirmed_at: now,
            created_at: now,
            updated_at: now,
            expires_at: None,
            status: "active".to_string(),
            visibility: Some("private".to_string()),
            superseded_by: None,
            archived_at: None,
            source: MemorySource {
                extraction: "affinity_note_migration".to_string(),
                note_ids: None,
                conversation_key: None,
                evidence: Some("affinity notes migration".to_string()),
            },
        });
    }
    entries
}
