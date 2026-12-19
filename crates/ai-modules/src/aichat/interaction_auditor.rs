//! interaction-auditor.ts の移植。ユーザー発言の reaction/delta/note 監査。

use super::constants::FALLBACK_REACTION;
use super::structured_llm::{call_structured_json, StructuredCallOptions};
use crate::aichat::llm_usage_guard::LlmUsageGuard;
use ai_core::ModuleContext;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct InteractionAuditResult {
    pub reaction: Option<String>,
    pub delta: i64,
    pub note: Option<String>,
}

pub struct AuditInteractionParams {
    pub user_text: String,
    pub current_note: String,
    pub current_score: i64,
    pub is_master: bool,
    pub emoji_palette: Vec<String>,
    pub allow_note_update: bool,
    pub allow_reaction: bool,
    pub system_prompt: Option<String>,
}

const AUDITOR_MAX_TOKENS: u32 = 256;
const MAX_USER_TEXT_CHARS: usize = 500;
const MIN_USER_TEXT_FOR_NOTE: usize = 8;

/// 監査応答のパース (TS parseAuditResponse parity)
pub fn parse_audit_response(
    obj: &serde_json::Value,
    allow_reaction: bool,
    allow_note_update: bool,
) -> InteractionAuditResult {
    let reaction = if allow_reaction {
        obj.get("reaction")
            .and_then(|r| r.as_str())
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty() && !r.eq_ignore_ascii_case("none"))
    } else {
        None
    };

    let delta = obj
        .get("delta")
        .and_then(|d| d.as_f64())
        .filter(|d| d.is_finite())
        .map(|d| (d.trunc() as i64).clamp(-5, 5))
        .unwrap_or(0);

    let note = if allow_note_update {
        obj.get("note")
            .and_then(|n| n.as_str())
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
    } else {
        None
    };

    InteractionAuditResult {
        reaction,
        delta,
        note,
    }
}

/// 発言の監査 (TS auditInteraction parity)
pub async fn audit_interaction(
    ctx: &ModuleContext,
    guard: &Arc<LlmUsageGuard>,
    params: &AuditInteractionParams,
) -> InteractionAuditResult {
    let trimmed_text = params.user_text.trim();
    let fallback = InteractionAuditResult {
        reaction: if params.allow_reaction {
            Some(FALLBACK_REACTION.to_string())
        } else {
            None
        },
        delta: 0,
        note: None,
    };

    if trimmed_text.is_empty() {
        return InteractionAuditResult {
            reaction: if params.allow_reaction {
                Some("👀".to_string())
            } else {
                None
            },
            delta: 0,
            note: None,
        };
    }
    if trimmed_text.chars().count() < MIN_USER_TEXT_FOR_NOTE && !params.allow_reaction {
        return InteractionAuditResult {
            reaction: None,
            delta: 0,
            note: None,
        };
    }

    let can_update_note =
        params.allow_note_update && trimmed_text.chars().count() >= MIN_USER_TEXT_FOR_NOTE;

    let system = format!(
        "{}\n【固定出力要件】必ずJSON1つだけを返してください。",
        params.system_prompt.clone().unwrap_or_else(|| {
            "あなたはMisskeyボットの会話評価・メモ監査モジュールです。ユーザーの発言のみから reaction/delta/note をJSON1つで判定してください。"
                .to_string()
        })
    );

    let user_payload = serde_json::json!({
        "is_master": params.is_master,
        "current_score": params.current_score,
        "current_note": if params.current_note.is_empty() { serde_json::Value::Null } else { serde_json::json!(params.current_note) },
        "allow_reaction": params.allow_reaction,
        "allow_note_update": can_update_note,
        "available_custom_emojis": if params.allow_reaction { serde_json::json!(params.emoji_palette) } else { serde_json::json!([]) },
        "user_message": trimmed_text.chars().take(MAX_USER_TEXT_CHARS).collect::<String>(),
    });

    let options = StructuredCallOptions {
        system,
        user: serde_json::to_string(&user_payload).unwrap_or_default(),
        user_content: None,
        max_tokens: AUDITOR_MAX_TOKENS,
        timeout_ms: Some(10_000),
        temperature: Some(0.1),
        json_mode: None,
    };

    let Some(result) = call_structured_json(ctx, guard, &options).await else {
        return fallback;
    };
    parse_audit_response(
        &serde_json::Value::Object(result),
        params.allow_reaction,
        can_update_note,
    )
}
