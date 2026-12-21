//! note-context.ts の移植。返信チェーン/投稿文脈の構築。

const RESTRICTED_VISIBILITIES: [&str; 2] = ["specified", "followers"];
pub const REPLY_CHAIN_CONTEXT_LIMIT: usize = 8;
pub const USER_RECENT_CONTEXT_LIMIT: usize = 5;

/// コンテキスト用ノートテキスト (TS contextNoteText parity)。
/// restricted/localOnly は null、空白正規化して500字
pub fn context_note_text(
    local_only: bool,
    visibility: Option<&str>,
    text: Option<&str>,
) -> Option<String> {
    if local_only {
        return None;
    }
    if let Some(v) = visibility {
        if RESTRICTED_VISIBILITIES.contains(&v) {
            return None;
        }
    }
    let text = text?;
    if text.trim().is_empty() {
        return None;
    }
    let normalized = regex::Regex::new(r"\s+")
        .unwrap()
        .replace_all(text, " ")
        .trim()
        .to_string();
    Some(normalized.chars().take(500).collect())
}

pub struct ContextNote {
    pub id: String,
    pub user_id: String,
    pub text: Option<String>,
    pub local_only: bool,
    pub visibility: Option<String>,
}

/// 返信チェーン文脈の構築 (TS buildReplyChainContext parity)。
/// conversation は逆順にし replyTarget を末尾に追加、重複排除して limit
pub fn build_reply_chain_context(
    conversation_notes: &[ContextNote],
    reply_target: Option<&ContextNote>,
    current_note_id: &str,
    limit: usize,
) -> Vec<(String, String)> {
    let mut chain_notes: Vec<&ContextNote> = conversation_notes.iter().rev().collect();
    if let Some(target) = reply_target {
        chain_notes.push(target);
    }

    let mut seen = std::collections::HashSet::new();
    let unique: Vec<&ContextNote> = chain_notes
        .into_iter()
        .filter(|note| seen.insert(note.id.clone()))
        .collect();

    let filtered: Vec<(String, String)> = unique
        .iter()
        .filter(|note| note.id != current_note_id)
        .filter_map(|note| {
            // TS parity — contextNoteText 相当の可視性フィルタを通す
            context_note_text(
                note.local_only,
                note.visibility.as_deref(),
                note.text.as_deref(),
            )
            .map(|t| (t, note.user_id.clone()))
        })
        .collect();

    let start = filtered.len().saturating_sub(limit);
    filtered[start..].to_vec()
}

/// 返信チェーン+相手の最近ノートの初期タイムラインコンテキストを取得
/// (TS fetchInitialTimelineContext parity)
pub async fn fetch_initial_timeline_context(
    api: &ai_misskey::ApiClient,
    is_chat: bool,
    reply_id: Option<&str>,
    user_id: &str,
    current_note_id: &str,
) -> Option<super::types::TimelineContext> {
    if is_chat {
        return None;
    }

    let reply_target = if let Some(rid) = reply_id {
        api.api::<serde_json::Value>("notes/show", &serde_json::json!({ "noteId": rid }), true)
            .await
            .ok()
    } else {
        None
    };
    let conversation = if let Some(rid) = reply_id {
        api.api::<serde_json::Value>(
            "notes/conversation",
            &serde_json::json!({ "noteId": rid, "limit": REPLY_CHAIN_CONTEXT_LIMIT }),
            true,
        )
        .await
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
    } else {
        Vec::new()
    };
    let user_notes = api
        .api::<serde_json::Value>(
            "users/notes",
            &serde_json::json!({
                "userId": user_id,
                "limit": USER_RECENT_CONTEXT_LIMIT + 1,
                "withReplies": true,
            }),
            true,
        )
        .await
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();

    let to_context_note = |note: &serde_json::Value| -> ContextNote {
        ContextNote {
            id: note
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            user_id: note
                .get("userId")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            text: note
                .get("text")
                .and_then(|v| v.as_str())
                .map(std::string::ToString::to_string),
            local_only: note
                .get("localOnly")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            visibility: note
                .get("visibility")
                .and_then(|v| v.as_str())
                .map(std::string::ToString::to_string),
        }
    };

    let conversation_notes: Vec<ContextNote> = conversation.iter().map(to_context_note).collect();
    let reply_target_note = reply_target.as_ref().map(to_context_note);

    // TS parity — notes/conversation は近い祖先から古い順で返るので
    // build 側で reverse 済み前提の配列を渡す (Rust 側 build は逆順前提)
    let chain = build_reply_chain_context(
        &conversation_notes,
        reply_target_note.as_ref(),
        current_note_id,
        REPLY_CHAIN_CONTEXT_LIMIT,
    );
    let reply_chain: Vec<super::types::TimelineContextNote> = chain
        .into_iter()
        .map(|(text, uid)| super::types::TimelineContextNote {
            text: Some(text),
            user_id: Some(uid),
        })
        .collect();

    let user_recent: Vec<super::types::TimelineContextNote> = user_notes
        .iter()
        .map(to_context_note)
        .filter(|note| note.id != current_note_id && note.user_id == user_id)
        .filter_map(|note| {
            context_note_text(
                note.local_only,
                note.visibility.as_deref(),
                note.text.as_deref(),
            )
        })
        .take(USER_RECENT_CONTEXT_LIMIT)
        .map(|text| super::types::TimelineContextNote {
            text: Some(text),
            user_id: None,
        })
        .collect();

    if reply_chain.is_empty() && user_recent.is_empty() {
        return None;
    }
    Some(super::types::TimelineContext {
        before: None,
        after: None,
        reply_chain: if reply_chain.is_empty() {
            None
        } else {
            Some(reply_chain)
        },
        user_recent: if user_recent.is_empty() {
            None
        } else {
            Some(user_recent)
        },
    })
}

/// 引用元ノートのテキストコンテキスト (TS fetchQuotedNoteContext parity)。
/// 画像ファイルは chat_turn 側で `media::fetch_note_files` により別途取得する。
pub async fn fetch_quoted_note_context(
    api: &ai_misskey::ApiClient,
    quote_id: &str,
) -> Option<super::types::ChatHistoryItem> {
    let quoted = api
        .api::<serde_json::Value>(
            "notes/show",
            &serde_json::json!({ "noteId": quote_id }),
            true,
        )
        .await
        .ok()?;
    let visibility = quoted
        .get("visibility")
        .and_then(|v| v.as_str())
        .unwrap_or("public");
    if visibility == "specified" || visibility == "followers" {
        tracing::info!(%quote_id, "限定公開の引用元ノートは情報漏えい防止のためスキップします");
        return None;
    }
    let text = quoted.get("text").and_then(|v| v.as_str())?;
    Some(super::types::ChatHistoryItem {
        role: "user".to_string(),
        content: format!("ユーザーが与えた前情報である、引用された文章: {text}"),
        speaker_user_id: None,
        context_only: Some(true),
        at: None,
        system_note: None,
    })
}

/// チェーン内に既存の会話履歴があるか (TS findExistingHistoryInChain parity —
/// 会話乗っ取り防止)
pub async fn find_existing_history_in_chain(
    api: &ai_misskey::ApiClient,
    history: &super::history_repository::ChatHistoryRepository,
    note_id: &str,
    endpoint: &str,
) -> Option<super::history_repository::AiChatHist> {
    let data = api
        .api::<serde_json::Value>(endpoint, &serde_json::json!({ "noteId": note_id }), true)
        .await
        .ok()?;
    let ids: Vec<String> = data
        .as_array()?
        .iter()
        .filter_map(|n| {
            n.get("id")
                .and_then(|i| i.as_str())
                .map(std::string::ToString::to_string)
        })
        .collect();
    history.find_any_by_post_ids(&ids).await
}
