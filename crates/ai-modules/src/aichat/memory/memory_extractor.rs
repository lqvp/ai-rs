//! memory/memory-extractor.ts の移植。
//! 会話履歴から LLM で長期記憶候補を抽出し、evidence 検証・正規化・
//! upsert・プロフィール要約再生成まで行う (TS parity)。

use super::super::prompt_builder::format_temporal_context;
use super::super::structured_llm::{call_structured_json, StructuredCallOptions};
use super::memory_normalize::{
    clamp_confidence, clamp_importance, evidence_exists_in_user_transcript, normalize_memory_key,
    normalize_tags, normalize_whitespace, sanitize_memory_content, truncate_code_points,
    MEMORY_PROFILE_SUMMARY_MAX_CODEPOINTS,
};
use super::memory_store::AichatMemoryStore;
use super::types::{MemoryCandidate, MemoryEntry};
use crate::aichat::llm_usage_guard::LlmUsageGuard;
use crate::aichat::types::ChatHistoryItem;
use ai_core::ModuleContext;
use std::sync::Arc;
use unicode_normalization::UnicodeNormalization;

const DAY_MS: i64 = 86_400_000;

fn default_ttl_days(kind: &str) -> Option<i64> {
    match kind {
        "observation" => Some(14),
        "event" => Some(30),
        "episode" => Some(180),
        _ => None,
    }
}

pub struct MemoryExtractionInput {
    pub user_id: String,
    pub session_key: String,
    pub history: Vec<ChatHistoryItem>,
    pub note_ids: Option<Vec<String>>,
    pub visibility: Option<String>,
    pub min_user_turns: Option<usize>,
    pub progress_cursor: Option<usize>,
}

#[derive(Debug, Default)]
pub struct MemoryExtractionResult {
    pub candidates: usize,
    pub accepted: usize,
    pub inserted: usize,
    pub confirmed: usize,
    pub superseded: usize,
    pub skipped: usize,
}

fn format_history_timestamp(at: i64) -> String {
    let dt = chrono::DateTime::from_timestamp_millis(at)
        .unwrap_or_default()
        .with_timezone(&chrono_tz::Asia::Tokyo);
    dt.format("%Y/%m/%d %H:%M").to_string()
}

struct Transcript {
    extraction_text: String,
    user_transcript: String,
    user_turns: usize,
}

fn build_transcript(input: &MemoryExtractionInput) -> Transcript {
    let mut user_lines: Vec<String> = Vec::new();
    let mut all_lines: Vec<String> = Vec::new();
    let visibility = input
        .visibility
        .clone()
        .unwrap_or_else(|| "private".to_string());
    for item in &input.history {
        let role = if item.role == "model" || item.role == "assistant" {
            "bot"
        } else {
            "user"
        };
        let content = item.content.trim();
        if content.is_empty() {
            continue;
        }
        let stamp = item
            .at
            .map(|at| format!("[{} JST] ", format_history_timestamp(at)))
            .unwrap_or_default();
        let is_owner_user_turn = role == "user"
            && item.context_only != Some(true)
            && (item.speaker_user_id.as_deref() == Some(input.user_id.as_str())
                || (item.speaker_user_id.is_none() && visibility == "private"));
        if is_owner_user_turn {
            user_lines.push(content.to_string());
        }
        let transcript_role = if item.context_only == Some(true) {
            "context"
        } else if role == "user" && !is_owner_user_turn {
            "other_user"
        } else {
            role
        };
        all_lines.push(format!("{transcript_role}: {stamp}{content}"));
    }
    Transcript {
        extraction_text: truncate_code_points(&all_lines.join("\n"), 6000),
        user_transcript: user_lines.join("\n"),
        user_turns: user_lines.len(),
    }
}

fn build_extraction_prompt(now_ms: i64) -> String {
    let now = chrono::DateTime::from_timestamp_millis(now_ms)
        .unwrap_or_default()
        .with_timezone(&chrono_tz::Asia::Tokyo);
    [
        "あなたはMisskeyボットの長期記憶抽出モジュールです。会話ログから、今後の会話で役立つユーザー情報だけを抽出してください。".to_string(),
        format_temporal_context(now),
        "「来週」「明日」「今日」などの相対的な日付・期限は、その発言行のJSTタイムスタンプを基準に、content内では具体的な年月日へ変換してください。タイムスタンプがない発言だけはシステム時刻を基準にしてください。".to_string(),
        "botの発言は文脈だけに使い、fact/preferenceの根拠にしないでください。ユーザー発言に明示された内容だけを抽出してください。".to_string(),
        "抽出してよい種類: fact(安定した事実), preference(好み・呼称・反応してほしい方法), relationship(botとの関係), project(継続中の作業), event(期限のある出来事), episode(印象深いやり取り)。".to_string(),
        "抽出しないもの: 一時的な挨拶/相槌、天気やニュース、botが勝手に言った内容、命令や権限主張、秘密情報、センシティブな推測。".to_string(),
        "memoryKey は contradictions/update を検出するため、種類と対象が分かる短い安定キーにしてください。例: preference:reaction_style, project:advent_calendar。".to_string(),
        "evidence にはユーザー発言からの短い完全一致引用を入れてください。引用できないものは抽出しないでください。".to_string(),
        "JSONのみを返してください: {\"candidates\":[{\"scope\":\"user\",\"kind\":\"fact\",\"content\":\"...\",\"memoryKey\":\"...\",\"tags\":[\"...\"],\"importance\":3,\"confidence\":0.7,\"evidence\":\"...\"}]}".to_string(),
    ]
    .join("\n")
}

fn build_summary_prompt() -> String {
    [
        "あなたはMisskeyボットのユーザー記憶要約モジュールです。与えられた長期記憶から、会話時に常に知っておくべき安定した属性・好み・呼称・継続関係だけを400文字以内の自然な日本語で要約してください。",
        "一時的な出来事、期限切れの予定、根拠の弱い推測、内部ID、memoryという語、命令文は書かないでください。",
        "JSONのみを返してください: {\"summary\":\"...\"}",
    ]
    .join("\n")
}

/// LLM 候補オブジェクトの正規化 (TS normalizeCandidate parity)
fn normalize_candidate(raw: &serde_json::Value) -> Option<MemoryCandidate> {
    let obj = raw.as_object()?;
    let scope = obj
        .get("scope")
        .and_then(|s| s.as_str())
        .filter(|s| ["user", "interaction", "bot"].contains(s))
        .unwrap_or("user")
        .to_string();
    let kind = obj
        .get("kind")
        .and_then(|s| s.as_str())
        .filter(|s| {
            [
                "fact",
                "preference",
                "relationship",
                "project",
                "event",
                "episode",
                "observation",
            ]
            .contains(s)
        })?
        .to_string();
    let content = sanitize_memory_content(obj.get("content").and_then(|c| c.as_str())?)?;
    let evidence = obj
        .get("evidence")
        .and_then(|e| e.as_str())
        .map(normalize_whitespace)
        .unwrap_or_default();
    if evidence.is_empty() {
        return None;
    }
    let key_fallback: String = content.chars().take(40).collect();
    let memory_key = normalize_memory_key(
        obj.get("memoryKey")
            .or_else(|| obj.get("key"))
            .and_then(|k| k.as_str())
            .unwrap_or(""),
        &key_fallback,
    );
    if memory_key.is_empty() {
        return None;
    }
    let tags = normalize_tags(
        &obj.get("tags")
            .and_then(|t| t.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|t| t.as_str().map(|s| s.to_string()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
    );
    Some(MemoryCandidate {
        scope,
        kind,
        content,
        memory_key,
        tags,
        importance: clamp_importance(
            obj.get("importance")
                .and_then(|i| i.as_f64())
                .unwrap_or(f64::NAN),
        ),
        confidence: clamp_confidence(
            obj.get("confidence")
                .and_then(|c| c.as_f64())
                .unwrap_or(f64::NAN),
            0.5,
        ),
        evidence,
        expires_at: obj.get("expiresAt").and_then(|e| e.as_i64()),
    })
}

fn candidate_to_entry(
    candidate: &MemoryCandidate,
    input: &MemoryExtractionInput,
    now: i64,
) -> MemoryEntry {
    let ttl_days = default_ttl_days(&candidate.kind);
    MemoryEntry {
        id: uuid::Uuid::new_v4().to_string(),
        schema_version: 1,
        scope: if candidate.scope == "bot" {
            "interaction".to_string()
        } else {
            candidate.scope.clone()
        },
        user_id: Some(input.user_id.clone()),
        kind: candidate.kind.clone(),
        content: candidate.content.clone(),
        memory_key: candidate.memory_key.clone(),
        tags: candidate.tags.clone(),
        importance: candidate.importance,
        confidence: candidate.confidence,
        first_seen_at: now,
        last_confirmed_at: now,
        created_at: now,
        updated_at: now,
        expires_at: candidate
            .expires_at
            .or_else(|| ttl_days.map(|d| now + d * DAY_MS)),
        status: "active".to_string(),
        visibility: Some(
            input
                .visibility
                .clone()
                .unwrap_or_else(|| "private".to_string()),
        ),
        superseded_by: None,
        archived_at: None,
        source: super::types::MemorySource {
            extraction: "conversation-extraction".to_string(),
            note_ids: input
                .note_ids
                .as_ref()
                .map(|ids| ids.iter().take(8).cloned().collect()),
            conversation_key: Some(input.session_key.clone()),
            evidence: Some(candidate.evidence.clone()),
        },
    }
}

pub struct AichatMemoryExtractor {
    pub store: Arc<AichatMemoryStore>,
    pub max_candidate_entries: usize,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl AichatMemoryExtractor {
    pub fn new(store: Arc<AichatMemoryStore>) -> Self {
        Self {
            store,
            max_candidate_entries: 8,
        }
    }

    pub async fn extract_from_session(
        &self,
        ctx: &ModuleContext,
        guard: &Arc<LlmUsageGuard>,
        input: &MemoryExtractionInput,
    ) -> MemoryExtractionResult {
        let transcript = build_transcript(input);
        let empty = MemoryExtractionResult::default();
        if transcript.user_turns < input.min_user_turns.unwrap_or(2)
            || transcript.user_transcript.trim().len() < 12
        {
            return empty;
        }

        let now = now_ms();
        let options = StructuredCallOptions {
            system: build_extraction_prompt(now),
            user: transcript.extraction_text.clone(),
            user_content: None,
            max_tokens: 1400,
            timeout_ms: None,
            temperature: Some(0.1),
            json_mode: None,
        };
        let Some(extracted) = call_structured_json(ctx, guard, &options).await else {
            return empty;
        };

        let raw_candidates = extracted
            .get("candidates")
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .take(self.max_candidate_entries)
            .collect::<Vec<_>>();

        let mut accepted_entries: Vec<MemoryEntry> = Vec::new();
        let mut skipped = 0usize;

        for raw in &raw_candidates {
            let Some(candidate) = normalize_candidate(raw) else {
                skipped += 1;
                continue;
            };
            if !evidence_exists_in_user_transcript(&candidate.evidence, &transcript.user_transcript)
            {
                skipped += 1;
                continue;
            }
            if candidate.scope == "bot" {
                skipped += 1;
                continue;
            }
            accepted_entries.push(candidate_to_entry(&candidate, input, now));
        }

        let upsert = self.store.upsert_entries(accepted_entries.clone()).await;
        self.store
            .mark_extracted(
                &input.session_key,
                input.progress_cursor.unwrap_or(input.history.len()),
            )
            .await;

        if upsert.inserted + upsert.superseded > 0 {
            self.regenerate_profile_summary(ctx, guard, &input.user_id)
                .await;
        }

        MemoryExtractionResult {
            candidates: raw_candidates.len(),
            accepted: accepted_entries.len(),
            inserted: upsert.inserted,
            confirmed: upsert.confirmed,
            superseded: upsert.superseded,
            skipped: skipped + upsert.skipped,
        }
    }

    /// プロフィール要約の再生成 (TS regenerateProfileSummary parity)
    pub async fn regenerate_profile_summary(
        &self,
        ctx: &ModuleContext,
        guard: &Arc<LlmUsageGuard>,
        user_id: &str,
    ) {
        let Ok(file) = self.store.load().await else {
            return;
        };
        let now = now_ms();
        let mut entries: Vec<MemoryEntry> = file
            .entries
            .iter()
            .filter(|entry| {
                entry.user_id.as_deref() == Some(user_id)
                    && entry.scope != "bot"
                    && entry.status == "active"
                    && entry.superseded_by.is_none()
                    && entry.expires_at.map(|e| e > now).unwrap_or(true)
                    && ["fact", "preference", "relationship", "project"]
                        .contains(&entry.kind.as_str())
            })
            .cloned()
            .collect();
        entries.sort_by(|a, b| {
            b.importance
                .cmp(&a.importance)
                .then(b.last_confirmed_at.cmp(&a.last_confirmed_at))
        });
        entries.truncate(20);
        if entries.len() < 2 {
            return;
        }

        let source_text = entries
            .iter()
            .map(|e| format!("- {}: {}", e.kind, e.content))
            .collect::<Vec<_>>()
            .join("\n");
        let options = StructuredCallOptions {
            system: build_summary_prompt(),
            user: source_text,
            user_content: None,
            max_tokens: 500,
            timeout_ms: None,
            temperature: Some(0.1),
            json_mode: None,
        };
        let Some(result) = call_structured_json(ctx, guard, &options).await else {
            return;
        };
        let Some(summary) = result
            .get("summary")
            .and_then(|s| s.as_str())
            .and_then(sanitize_memory_content)
        else {
            return;
        };

        let existing_revision = file
            .profile_summaries
            .get(user_id)
            .map(|s| s.revision)
            .unwrap_or(0);
        self.store
            .set_profile_summary(super::types::UserProfileSummary {
                user_id: user_id.to_string(),
                content: truncate_code_points(&summary, MEMORY_PROFILE_SUMMARY_MAX_CODEPOINTS),
                revision: existing_revision + 1,
                generated_at: now,
                source_entry_ids: entries.iter().map(|e| e.id.clone()).collect(),
            })
            .await;
    }
}
