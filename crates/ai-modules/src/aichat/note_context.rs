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
        .filter_map(|note| note.text.clone().map(|t| (t, note.user_id.clone())))
        .collect();

    let start = filtered.len().saturating_sub(limit);
    filtered[start..].to_vec()
}
