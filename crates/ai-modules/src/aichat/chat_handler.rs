//! chat-handler.ts の移植。1ターンのチャット処理パイプライン。
//! 履歴構築・可視性計算・生成・返信投稿・履歴スナップショットまで TS parity。

use super::constants::{DEFAULT_MAX_HISTORY_LENGTH, TIMEOUT_TIME_MS};
use super::conversation_horizon::{
    compute_safe_reply_visibility, evaluate_conversation_horizon, HorizonParams,
};
use super::history_repository::AiChatHist;
use super::types::{AiChat, ChatHistoryItem};

pub const EMPTY_MENTION_INVOCATION_TEXT: &str = "（ユーザーがメンションだけで呼び出しました）";
const MAX_ACTIVE_POST_IDS: usize = 3;

fn visibility_rank(visibility: &str) -> i64 {
    match visibility {
        "public" => 0,
        "home" => 1,
        "followers" => 2,
        _ => 3,
    }
}

/// より制限の厳しい方の可視性に合成 (TS mergeRestrictiveVisibility parity)
pub fn merge_restrictive_visibility(current: Option<&str>, incoming: Option<&str>) -> String {
    match (current, incoming) {
        (None, inc) => inc.unwrap_or("specified").to_string(),
        (Some(cur), inc) => {
            if visibility_rank(inc.unwrap_or("specified")) > visibility_rank(cur) {
                inc.unwrap_or("specified").to_string()
            } else {
                cur.to_string()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatHandleStatus {
    Replied,
    ReactOnly,
    Ignored,
    Aborted,
    ParentDeleted,
    Failed,
}

pub struct ChatTurnPreparation {
    pub ai_chat: AiChat,
    pub model_question: String,
    pub is_empty_mention_invocation: bool,
    pub should_downgrade: bool,
    pub horizon_notice: Option<String>,
}

/// ターン準備 (TS ChatHandler.handle 前半の parity)。
/// question抽出・horizon評価・AiChat構築まで行う
#[allow(clippy::too_many_arguments)]
pub fn prepare_chat_turn(
    exist: &mut AiChatHist,
    merged_text: Option<&str>,
    extracted_text: &str,
    module_name: &str,
    is_chat: bool,
    _user_id: &str,
    msg_visibility: Option<&str>,
    from_mention_is_direct: bool,
    now_ms: i64,
    auto_downgrade_turns: i64,
    enable_horizon_guidance: bool,
    turn_notice: Option<&str>,
    playbook_text: &str,
    affinity_context: &str,
    memory_context: &str,
    api_url: &str,
    api_key: &str,
    prompt: &str,
    web_tools_enabled: bool,
    friend_name: Option<&str>,
) -> ChatTurnPreparation {
    // visibility 合成 (TS parity)
    let incoming = if is_chat {
        Some("specified")
    } else {
        msg_visibility
    };
    exist.visibility = Some(merge_restrictive_visibility(
        exist.visibility.as_deref(),
        incoming,
    ));

    // question 抽出 — モジュール名とグラウンディング指定を除去 (TS parity)
    let raw = merged_text.unwrap_or(extracted_text);
    let re_module = regex::RegexBuilder::new(&regex::escape(module_name))
        .case_insensitive(true)
        .build()
        .unwrap();
    let question = re_module
        .replace_all(raw, "")
        .replace(super::constants::GROUNDING_TARGET, "")
        .trim()
        .to_string();

    let is_empty_mention_invocation = question.is_empty();
    let model_question = if question.is_empty() {
        EMPTY_MENTION_INVOCATION_TEXT.to_string()
    } else {
        question.clone()
    };

    let horizon = evaluate_conversation_horizon(&HorizonParams {
        history: exist.history.as_deref(),
        owner_user_id: exist.owner_user_id.as_deref(),
        current_text: &question,
        is_direct_mention: from_mention_is_direct,
        is_chat,
        now_ms,
        downgrade_public_after_turns: if auto_downgrade_turns > 0 {
            Some(auto_downgrade_turns as usize)
        } else {
            Some(usize::MAX)
        },
    });

    let mut notice_parts: Vec<String> = Vec::new();
    if let Some(notice) = turn_notice {
        notice_parts.push(notice.to_string());
    }
    if enable_horizon_guidance {
        if let Some(notice) = &horizon.horizon_notice {
            notice_parts.push(notice.clone());
        }
    }
    let effective_notice = if notice_parts.is_empty() {
        None
    } else {
        Some(notice_parts.join("\n"))
    };

    let ai_chat = AiChat {
        question: model_question.clone(),
        prompt: prompt.to_string(),
        api: api_url.to_string(),
        key: api_key.to_string(),
        history: exist.history.clone(),
        friend_name: friend_name.map(std::string::ToString::to_string),
        from_mention: exist.from_mention,
        grounding: exist.grounding,
        timeline_context: exist.timeline_context.clone(),
        playbook_text: Some(playbook_text.to_string()),
        affinity_context: Some(affinity_context.to_string()),
        memory_context: Some(memory_context.to_string()),
        allow_web_tools: Some(web_tools_enabled),
        allow_sentinels: Some(true),
        turn_notice: effective_notice,
    };

    ChatTurnPreparation {
        ai_chat,
        model_question,
        is_empty_mention_invocation,
        should_downgrade: horizon.should_downgrade_visibility,
        horizon_notice: horizon.horizon_notice,
    }
}

pub struct PostReplyUpdate {
    pub session: AiChatHist,
    pub evicted_post_ids: Vec<String>,
}

/// 返信投稿後のセッション更新 (TS ChatHandler.handle 後半の parity)。
/// 履歴追加・postIds ローテーション・スナップショット保持
#[allow(clippy::too_many_arguments)]
pub fn apply_post_reply_update(
    exist: &AiChatHist,
    model_question: &str,
    clean_model_text: &str,
    reply_id: &str,
    user_id: &str,
    is_chat: bool,
    is_empty_mention_invocation: bool,
    external_content_seen: bool,
    system_note: Option<String>,
    now_ms: i64,
    api_url: &str,
) -> PostReplyUpdate {
    let mut history_items = exist.history.clone().unwrap_or_default();
    history_items.push(ChatHistoryItem {
        role: "user".to_string(),
        content: model_question.to_string(),
        speaker_user_id: Some(user_id.to_string()),
        context_only: if is_empty_mention_invocation {
            Some(true)
        } else {
            None
        },
        system_note,
        at: Some(now_ms),
        external_content_seen: None,
    });
    history_items.push(ChatHistoryItem {
        role: "model".to_string(),
        content: clean_model_text.to_string(),
        speaker_user_id: None,
        context_only: None,
        system_note: None,
        at: Some(now_ms),
        external_content_seen: Some(external_content_seen),
    });
    while history_items.len() > DEFAULT_MAX_HISTORY_LENGTH {
        history_items.remove(0);
    }

    let session_id = exist
        .session_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let prev_post_ids = exist
        .post_ids
        .clone()
        .unwrap_or_else(|| vec![exist.post_id.clone()]);
    let mut next_post_ids = prev_post_ids.clone();
    next_post_ids.push(reply_id.to_string());
    let mut evicted: Vec<String> = Vec::new();
    while next_post_ids.len() > MAX_ACTIVE_POST_IDS {
        if let Some(evicted_id) = next_post_ids.first().cloned() {
            next_post_ids.remove(0);
            evicted.push(evicted_id);
        } else {
            break;
        }
    }

    // スナップショット保持 (TS parity — 分岐返信のために各ターンの履歴を残す)
    let mut next_snapshots = std::collections::HashMap::new();
    for post_id in &next_post_ids {
        if let Some(snapshot) = exist
            .history_snapshots
            .as_ref()
            .and_then(|s| s.get(post_id))
        {
            next_snapshots.insert(post_id.clone(), snapshot.clone());
        }
    }
    next_snapshots.insert(reply_id.to_string(), history_items.clone());

    let mut session = exist.clone();
    session.session_id = Some(session_id);
    session.post_id = reply_id.to_string();
    session.latest_post_id = Some(reply_id.to_string());
    session.post_ids = Some(next_post_ids);
    session.updated_at = Some(now_ms);
    session.expires_at = Some(now_ms + TIMEOUT_TIME_MS);
    session.api = Some(api_url.to_string());
    session.history = Some(history_items.clone());
    session.history_entry_count = Some(
        exist
            .history_entry_count
            .unwrap_or_else(|| exist.history.as_ref().map_or(0, std::vec::Vec::len))
            + 2,
    );
    session.history_snapshots = Some(next_snapshots);
    session.is_chat = Some(is_chat);
    session.chat_user_id = if is_chat {
        Some(user_id.to_string())
    } else {
        None
    };
    if session.owner_user_id.is_none() {
        session.owner_user_id = Some(user_id.to_string());
    }

    PostReplyUpdate {
        session,
        evicted_post_ids: evicted,
    }
}

/// 生成が中断されたターンのユーザー発言を履歴へ保存する。
/// 後続ターンが中断された質問を踏まえて再生成できるようにする。
pub fn record_aborted_user_turn(
    exist: &AiChatHist,
    model_question: &str,
    user_id: &str,
    is_empty_mention_invocation: bool,
    now_ms: i64,
) -> AiChatHist {
    let mut history_items = exist.history.clone().unwrap_or_default();
    history_items.push(ChatHistoryItem {
        role: "user".to_string(),
        content: model_question.to_string(),
        speaker_user_id: Some(user_id.to_string()),
        context_only: if is_empty_mention_invocation {
            Some(true)
        } else {
            None
        },
        system_note: None,
        at: Some(now_ms),
        external_content_seen: None,
    });
    while history_items.len() > DEFAULT_MAX_HISTORY_LENGTH {
        history_items.remove(0);
    }

    let mut session = exist.clone();
    session.history = Some(history_items);
    session.history_entry_count = Some(
        exist
            .history_entry_count
            .unwrap_or_else(|| exist.history.as_ref().map_or(0, std::vec::Vec::len))
            + 1,
    );
    session.updated_at = Some(now_ms);
    session.expires_at = Some(now_ms + TIMEOUT_TIME_MS);
    if session.owner_user_id.is_none() {
        session.owner_user_id = Some(user_id.to_string());
    }
    session
}

/// 返信可視性の格下げ判定 (TS parity)
pub fn resolve_reply_visibility(
    msg_visibility: Option<&str>,
    should_downgrade: bool,
) -> Option<String> {
    compute_safe_reply_visibility(msg_visibility, should_downgrade)
}

/// 表示テキストの加工 (TS parity — friendName を plain 化)
pub fn sanitize_display_text(display_text: &str, friend_name: Option<&str>) -> String {
    let Some(name) = friend_name else {
        return display_text.to_string();
    };
    if name.is_empty() {
        return display_text.to_string();
    }
    let escaped = regex::escape(name);
    let re = regex::Regex::new(&escaped).unwrap();
    // TS: plain(friendName) — MFM 記法を除去した名前に置換
    re.replace_all(display_text, ai_misskey::mfm::plain(name))
        .to_string()
}

/// 直前の自分の返信を削除して訂正するためのセンチネルを分離する。
/// マーカーだけの応答は通常の空応答として扱う。
pub fn extract_retract_previous_marker(text: &str) -> (bool, String) {
    let marker = "[[RETRACT_PREVIOUS]]";
    if !text.contains(marker) {
        return (false, text.to_string());
    }
    let cleaned = text.replace(marker, "");
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() {
        (false, cleaned)
    } else {
        (true, cleaned)
    }
}

#[cfg(test)]
mod tests {
    use super::{apply_post_reply_update, record_aborted_user_turn};
    use crate::aichat::history_repository::AiChatHist;

    #[test]
    fn aborted_first_turn_preserves_user_question_for_followup_without_duplication() {
        let initial: AiChatHist = serde_json::from_value(serde_json::json!({
            "postId": "m1",
            "sessionId": "session-1",
            "createdAt": 1000,
            "updatedAt": 1000,
            "expiresAt": 60_000,
            "type": "aichat",
            "fromMention": true,
            "isFallbackMention": false,
            "historyEntryCount": 0,
            "grounding": false,
            "postIds": ["m1"],
            "isChat": false,
            "ownerUserId": "alice",
            "replyHistoryAudience": "public"
        }))
        .unwrap();

        let after_abort = record_aborted_user_turn(&initial, "最初の質問", "alice", false, 1100);
        let aborted_hist = after_abort.history.as_ref().expect("history recorded");
        assert_eq!(aborted_hist.len(), 1);
        assert_eq!(aborted_hist[0].role, "user");
        assert_eq!(aborted_hist[0].content, "最初の質問");
        assert_eq!(after_abort.history_entry_count, Some(1));

        let followup = apply_post_reply_update(
            &after_abort,
            "追加の質問",
            "まとめて回答します",
            "reply-2",
            "alice",
            false,
            false,
            false,
            None,
            1200,
            "https://example.invalid",
        );
        let final_hist = followup.session.history.as_ref().expect("final history");
        assert_eq!(final_hist.len(), 3);
        assert_eq!(final_hist[0].role, "user");
        assert_eq!(final_hist[0].content, "最初の質問");
        assert_eq!(final_hist[1].role, "user");
        assert_eq!(final_hist[1].content, "追加の質問");
        assert_eq!(final_hist[2].role, "model");
        assert_eq!(final_hist[2].content, "まとめて回答します");
        assert_eq!(followup.session.history_entry_count, Some(3));
    }
}
