//! memory/memory-retriever.ts の移植。クエリ関連メモリのスコアリング検索。

use super::memory_normalize::tokenize_for_retrieval;
use super::types::MemoryEntry;
use std::collections::HashSet;

const DAY_MS: f64 = 86_400_000.0;

fn is_retrievable(entry: &MemoryEntry, now: i64) -> bool {
    entry.status == "active"
        && entry.superseded_by.is_none()
        && entry.expires_at.is_none_or(|e| e > now)
}

fn overlap_score(entry: &MemoryEntry, query_tokens: &HashSet<String>) -> f64 {
    if query_tokens.is_empty() {
        return 0.0;
    }
    let mut score = 0.0;
    let content_tokens = tokenize_for_retrieval(&entry.content);
    for tag in &entry.tags {
        let normalized_tag = tag.to_lowercase();
        if query_tokens.contains(&normalized_tag) {
            score += 3.0;
        }
        for token in tokenize_for_retrieval(tag) {
            if query_tokens.contains(&token) {
                score += 2.0;
            }
        }
    }
    for token in &content_tokens {
        if query_tokens.contains(token) {
            score += if token.chars().count() >= 4 { 1.5 } else { 0.8 };
        }
    }
    score
}

fn recency_score(entry: &MemoryEntry, now: i64) -> f64 {
    let age_days = (now - entry.last_confirmed_at).max(0) as f64 / DAY_MS;
    if age_days <= 1.0 {
        return 2.0;
    }
    if age_days <= 7.0 {
        return 1.4;
    }
    if age_days <= 30.0 {
        return 0.8;
    }
    if age_days <= 180.0 {
        return 0.3;
    }
    0.0
}

fn expiry_urgency_score(entry: &MemoryEntry, now: i64) -> f64 {
    let Some(expires_at) = entry.expires_at else {
        return 0.0;
    };
    let remaining_days = (expires_at - now) as f64 / DAY_MS;
    if remaining_days <= 2.0 {
        return 2.0;
    }
    if remaining_days <= 7.0 {
        return 1.2;
    }
    if remaining_days <= 30.0 {
        return 0.5;
    }
    0.0
}

pub fn score_memory_for_query(
    entry: &MemoryEntry,
    query_tokens: &HashSet<String>,
    now: i64,
) -> f64 {
    let overlap = overlap_score(entry, query_tokens);
    let ongoing_bonus = if entry.kind == "project" || entry.kind == "event" {
        1.5
    } else {
        0.0
    };
    let episode_penalty = if entry.kind == "episode" && overlap == 0.0 {
        -4.0
    } else {
        0.0
    };
    entry.importance as f64 * 1.5
        + entry.confidence * 1.5
        + overlap
        + ongoing_bonus
        + recency_score(entry, now)
        + expiry_urgency_score(entry, now)
        + episode_penalty
}

pub fn has_query_relevance(entry: &MemoryEntry, query_tokens: &HashSet<String>, now: i64) -> bool {
    let overlap = overlap_score(entry, query_tokens);
    if overlap > 0.0 {
        return true;
    }
    if entry.kind == "project" || entry.kind == "event" {
        let recently_confirmed = now - entry.last_confirmed_at <= (14.0 * DAY_MS) as i64;
        let expiring_soon = entry
            .expires_at
            .is_some_and(|e| e - now <= (14.0 * DAY_MS) as i64);
        return entry.importance >= 4 && (recently_confirmed || expiring_soon);
    }
    entry.kind == "preference" && entry.importance >= 4
}

pub struct MemoryRetrievalResult {
    pub user_entries: Vec<MemoryEntry>,
    pub observations: Vec<MemoryEntry>,
}

/// 関連メモリの検索 (TS retrieveRelevantMemories parity)
pub fn retrieve_relevant_memories(
    entries: &[MemoryEntry],
    user_id: &str,
    query_text: &str,
    now: i64,
    max_user_entries: usize,
    max_observations: usize,
    include_private: bool,
) -> MemoryRetrievalResult {
    let query_tokens = tokenize_for_retrieval(query_text);

    let mut user_candidates: Vec<MemoryEntry> = entries
        .iter()
        .filter(|e| {
            e.user_id.as_deref() == Some(user_id)
                && is_retrievable(e, now)
                && (include_private
                    || e.visibility.as_deref().unwrap_or("private") == "public"
                    || e.visibility.is_none())
                && has_query_relevance(e, &query_tokens, now)
        })
        .cloned()
        .collect();

    let mut observation_candidates: Vec<MemoryEntry> = entries
        .iter()
        .filter(|e| {
            e.scope == "bot"
                && e.visibility.as_deref().unwrap_or("private") == "public"
                && is_retrievable(e, now)
                && overlap_score(e, &query_tokens) > 0.0
        })
        .cloned()
        .collect();

    let sort_by_score = |a: &MemoryEntry, b: &MemoryEntry| {
        let diff = score_memory_for_query(b, &query_tokens, now)
            - score_memory_for_query(a, &query_tokens, now);
        if diff == 0.0 {
            b.last_confirmed_at.cmp(&a.last_confirmed_at)
        } else {
            // スコアが NaN になってもソートで panic させない。
            diff.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal)
        }
    };

    user_candidates.sort_by(|a, b| sort_by_score(a, b));
    observation_candidates.sort_by(|a, b| sort_by_score(a, b));

    MemoryRetrievalResult {
        user_entries: user_candidates.into_iter().take(max_user_entries).collect(),
        observations: observation_candidates
            .into_iter()
            .take(max_observations)
            .collect(),
    }
}
