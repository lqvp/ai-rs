//! memory/observation.ts の移植。bot 自身の行動を短期 observation memory にする。

use super::memory_normalize::{
    normalize_memory_key, sanitize_memory_content, truncate_code_points,
};
use super::types::{MemoryEntry, MemorySource};

const DAY_MS: i64 = 86_400_000;

pub fn create_bot_action_observation(
    action: &str, // 'wander_reply' | 'wander_post'
    text: &str,
    note_id: &str,
    now: i64,
    retention_days: i64,
    visibility: &str,
) -> Option<MemoryEntry> {
    if visibility != "public" {
        return None;
    }
    let body = sanitize_memory_content(text)?;
    let clipped = truncate_code_points(&body, 120);
    let action_label = if action == "wander_reply" {
        "TL散策で返信した"
    } else {
        "TL散策で独り言を投稿した"
    };
    let content = format!("自分は{action_label}: {clipped}");
    let memory_key = {
        let key = normalize_memory_key(&format!("bot_action:{action}:{note_id}"), "");
        if key.is_empty() {
            format!("bot_action:{note_id}")
        } else {
            key
        }
    };
    Some(MemoryEntry {
        id: uuid::Uuid::new_v4().to_string(),
        schema_version: 1,
        scope: "bot".to_string(),
        user_id: None,
        kind: "observation".to_string(),
        content,
        memory_key,
        tags: vec![
            "bot-action".to_string(),
            "wander".to_string(),
            action.to_string(),
        ],
        importance: 2,
        confidence: 1.0,
        first_seen_at: now,
        last_confirmed_at: now,
        created_at: now,
        updated_at: now,
        expires_at: Some(now + retention_days * DAY_MS),
        status: "active".to_string(),
        visibility: Some(if visibility == "public" {
            "public".to_string()
        } else {
            "private".to_string()
        }),
        superseded_by: None,
        archived_at: None,
        source: MemorySource {
            extraction: "bot-action".to_string(),
            note_ids: Some(vec![note_id.to_string()]),
            conversation_key: None,
            evidence: None,
        },
    })
}
