//! memory/memory-store.ts の移植。長期記憶ストア。
//! upsert (同一性判定・confirm/supersede)・リテンション (user100/bot200)・
//! opt-out まで TS parity。

use super::types::{create_empty_memory_file, AichatMemoryFile, MemoryEntry, UserProfileSummary};
use crate::aichat::json_file_store::JsonFileStore;
use std::path::PathBuf;
use std::sync::Arc;
use unicode_normalization::UnicodeNormalization;

const MAX_ACTIVE_ENTRIES_PER_USER: usize = 100;
const MAX_ACTIVE_BOT_OBSERVATIONS: usize = 200;
/// archived/superseded の物理保持上限 — retention が archived にするだけで
/// 削除しないとファイルが単調増加するため、古いものから落とす (ST-22)
const MAX_ARCHIVED_ENTRIES: usize = 1000;
const MAX_EXTRACTION_STATES: usize = 500;

fn nfkc(s: &str) -> String {
    s.nfkc().collect::<String>()
}

fn same_memory_identity(
    a: &MemoryEntry,
    scope: &str,
    user_id: &Option<String>,
    kind: &str,
    memory_key: &str,
) -> bool {
    a.scope == scope && &a.user_id == user_id && a.kind == kind && a.memory_key == memory_key
}

fn is_retrievable(entry: &MemoryEntry, now: i64) -> bool {
    if entry.status != "active" {
        return false;
    }
    if entry.superseded_by.is_some() {
        return false;
    }
    if let Some(expires) = entry.expires_at {
        if expires <= now {
            return false;
        }
    }
    true
}

fn enforce_retention(entries: &mut [MemoryEntry], now: i64) {
    // user ごと/bot で active の上限を超えた分を importance→lastConfirmedAt 順にアーカイブ (TS parity)
    let mut user_ids: Vec<String> = Vec::new();
    for entry in entries.iter() {
        if !is_retrievable(entry, now) {
            continue;
        }
        if entry.scope != "bot" {
            if let Some(uid) = &entry.user_id {
                if !user_ids.contains(uid) {
                    user_ids.push(uid.clone());
                }
            }
        }
    }

    let archive_overflow = |entries: &mut [MemoryEntry],
                            filter: &dyn Fn(&MemoryEntry) -> bool,
                            limit: usize,
                            now: i64| {
        let mut matching: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| is_retrievable(e, now) && filter(e))
            .map(|(i, _)| i)
            .collect();
        if matching.len() <= limit {
            return;
        }
        matching.sort_by(|&a, &b| {
            let ea = &entries[a];
            let eb = &entries[b];
            ea.importance
                .cmp(&eb.importance)
                .then(ea.last_confirmed_at.cmp(&eb.last_confirmed_at))
        });
        let overflow = matching.len() - limit;
        for &idx in matching.iter().take(overflow) {
            entries[idx].status = "archived".to_string();
            entries[idx].archived_at = Some(now);
            entries[idx].updated_at = now;
        }
    };

    for uid in user_ids {
        let uid2 = uid.clone();
        archive_overflow(
            entries,
            &move |e| e.user_id.as_deref() == Some(uid2.as_str()) && e.scope != "bot",
            MAX_ACTIVE_ENTRIES_PER_USER,
            now,
        );
    }
    archive_overflow(
        entries,
        &|e| e.scope == "bot",
        MAX_ACTIVE_BOT_OBSERVATIONS,
        now,
    );
}

fn prune_extraction_states(file: &mut AichatMemoryFile) {
    if file.extraction_states.len() <= MAX_EXTRACTION_STATES {
        return;
    }
    let mut states: Vec<(String, i64)> = file
        .extraction_states
        .iter()
        .map(|(k, v)| (k.clone(), v.updated_at))
        .collect();
    states.sort_by_key(|(_, t)| -t);
    let keep: std::collections::HashSet<String> = states
        .iter()
        .take(MAX_EXTRACTION_STATES)
        .map(|(k, _)| k.clone())
        .collect();
    file.extraction_states.retain(|k, _| keep.contains(k));
}

#[derive(Debug, Default)]
pub struct MemoryUpsertResult {
    pub inserted: usize,
    pub confirmed: usize,
    pub superseded: usize,
    pub skipped: usize,
}

#[derive(Clone)]
pub struct AichatMemoryStore {
    store: Arc<JsonFileStore<AichatMemoryFile>>,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl AichatMemoryStore {
    pub fn new(file_path: PathBuf) -> Self {
        Self {
            store: Arc::new(JsonFileStore::new(
                file_path,
                create_empty_memory_file,
                |raw| serde_json::from_value(raw).unwrap_or_else(|_| create_empty_memory_file()),
                false,
            )),
        }
    }

    pub async fn load(&self) -> Result<AichatMemoryFile, String> {
        self.store.load().await
    }

    pub(super) async fn load_for_search(&self) -> Result<AichatMemoryFile, String> {
        self.store
            .load_checked(|raw| serde_json::from_value(raw).map_err(|e| e.to_string()))
            .await
    }

    pub async fn get_entries(&self) -> Vec<MemoryEntry> {
        self.store.load().await.map_or_default(|f| f.entries)
    }

    pub async fn get_profile_summary(&self, user_id: &str) -> Option<UserProfileSummary> {
        self.store
            .load()
            .await
            .ok()
            .and_then(|f| f.profile_summaries.get(user_id).cloned())
    }

    pub async fn get_extraction_history_length(&self, session_key: &str) -> usize {
        self.store
            .load()
            .await
            .ok()
            .and_then(|f| {
                f.extraction_states
                    .get(session_key)
                    .map(|s| s.history_length)
            })
            .unwrap_or(0)
    }

    pub async fn mark_extracted(&self, session_key: &str, history_length: usize) {
        let now = now_ms();
        let _ = self
            .store
            .update(|file| {
                file.extraction_states.insert(
                    session_key.to_string(),
                    super::types::MemoryExtractionState {
                        history_length,
                        updated_at: now,
                    },
                );
                prune_extraction_states(file);
                ((), true)
            })
            .await;
    }

    pub async fn upsert_entries(&self, entries: Vec<MemoryEntry>) -> MemoryUpsertResult {
        if entries.is_empty() {
            return MemoryUpsertResult::default();
        }
        let now = now_ms();
        self.store
            .update(|file| {
                let mut result = MemoryUpsertResult::default();
                for incoming in &entries {
                    if incoming.content.is_empty() || incoming.memory_key.is_empty() {
                        result.skipped += 1;
                        continue;
                    }
                    if let Some(uid) = &incoming.user_id {
                        if file.memory_opt_out_users.contains_key(uid) {
                            result.skipped += 1;
                            continue;
                        }
                    }
                    let existing_idx = file.entries.iter().position(|entry| {
                        same_memory_identity(
                            entry,
                            &incoming.scope,
                            &incoming.user_id,
                            &incoming.kind,
                            &incoming.memory_key,
                        ) && entry.status == "active"
                            && entry.superseded_by.is_none()
                    });

                    if let Some(idx) = existing_idx {
                        if nfkc(&file.entries[idx].content) == nfkc(&incoming.content) {
                            // confirm (TS parity)
                            let existing = &mut file.entries[idx];
                            existing.last_confirmed_at =
                                existing.last_confirmed_at.max(incoming.last_confirmed_at);
                            existing.confidence = existing.confidence.max(incoming.confidence);
                            if existing.visibility.as_deref().unwrap_or("private") == "private"
                                && incoming.visibility.as_deref() == Some("public")
                            {
                                existing.visibility = Some("public".to_string());
                            }
                            existing.updated_at = now;
                            result.confirmed += 1;
                            continue;
                        }
                        // supersede (TS parity)
                        let existing = &mut file.entries[idx];
                        existing.status = "superseded".to_string();
                        existing.superseded_by = Some(incoming.id.clone());
                        existing.updated_at = now;
                        result.superseded += 1;
                    }

                    let mut new_entry = incoming.clone();
                    new_entry.updated_at = now;
                    file.entries.push(new_entry);
                    result.inserted += 1;
                }

                enforce_retention(&mut file.entries, now);
                // archived/superseded の物理削除 — 重要性の低い記憶ほど先に
                // archived されるため、古い archived から上限分だけ落とす
                let inactive_count = file.entries.iter().filter(|e| e.status != "active").count();
                if inactive_count > MAX_ARCHIVED_ENTRIES {
                    let mut indexed: Vec<(usize, i64)> = file
                        .entries
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| e.status != "active")
                        .map(|(i, e)| (i, e.archived_at.unwrap_or(e.updated_at)))
                        .collect();
                    indexed.sort_by_key(|&(_, ts)| ts);
                    let drop_n = inactive_count - MAX_ARCHIVED_ENTRIES;
                    let drop_ids: std::collections::HashSet<usize> =
                        indexed.iter().take(drop_n).map(|&(i, _)| i).collect();
                    let mut idx = 0;
                    file.entries.retain(|_| {
                        let keep = !drop_ids.contains(&idx);
                        idx += 1;
                        keep
                    });
                }
                file.updated_at = now;
                (result, true)
            })
            .await
            .unwrap_or_default()
    }

    pub async fn set_profile_summary(&self, summary: UserProfileSummary) {
        let now = now_ms();
        let _ = self
            .store
            .update(|file| {
                file.profile_summaries
                    .insert(summary.user_id.clone(), summary.clone());
                file.updated_at = now;
                ((), true)
            })
            .await;
    }

    pub async fn archive_user_entries(&self, user_id: &str) -> usize {
        let now = now_ms();
        self.store
            .update(|file| {
                let mut count = 0;
                for entry in &mut file.entries {
                    if entry.user_id.as_deref() == Some(user_id) && entry.status == "active" {
                        entry.status = "archived".to_string();
                        entry.archived_at = Some(now);
                        entry.updated_at = now;
                        count += 1;
                    }
                }
                (count, count > 0)
            })
            .await
            .unwrap_or(0)
    }

    pub async fn is_memory_opted_out(&self, user_id: &str) -> bool {
        self.store
            .load()
            .await
            .is_ok_and(|f| f.memory_opt_out_users.contains_key(user_id))
    }

    pub async fn set_memory_opt_out(&self, user_id: &str, opted_out: bool) {
        let now = now_ms();
        let _ = self
            .store
            .update(|file| {
                if opted_out {
                    file.memory_opt_out_users.insert(user_id.to_string(), now);
                } else {
                    file.memory_opt_out_users.remove(user_id);
                }
                ((), true)
            })
            .await;
    }

    pub async fn mark_legacy_import_completed(&self) {
        let now = now_ms();
        let _ = self
            .store
            .update(|file| {
                file.legacy_import_completed_at = Some(now);
                ((), true)
            })
            .await;
    }
}
