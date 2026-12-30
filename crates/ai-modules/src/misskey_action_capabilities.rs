//! misskey-actions/index.ts の write capability 群の移植。
//! 全て masterOnly + requiresMasterUserId の高権限操作で、
//! 第三者コンテキスト時は確認フロー (needs_confirmation) 経由のみ実行できる。

use ai_core::capability::{
    Capability, CapabilityArtifact, CapabilityExecutionContext, CapabilityResult, CapabilityRisk,
    CapabilityStatus,
};
use async_trait::async_trait;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::misskey_actions::action_ledger::{action_key, params_digest, ActionLedger, LedgerBegin};
use crate::misskey_actions::pending_confirmations::{
    PendingConfirmations, MISSKEY_ACTION_CANCEL_TEXT, MISSKEY_ACTION_CONFIRM_TEXT,
};

const MAX_NOTE_TEXT_CHARS: usize = 3000;
const MAX_CW_CHARS: usize = 100;
const MAX_ID_CHARS: usize = 64;
const MAX_NOTE_INPUT_CHARS: usize = 2048;
const MAX_EMOJI_CHARS: usize = 100;
const MAX_UPLOAD_BYTES: usize = 20 * 1024 * 1024;
const MAX_FILE_IDS: usize = 16;

fn mime_extension(mime: &str) -> &'static str {
    let lower = mime.to_ascii_lowercase();
    match lower.as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/ogg" => "ogg",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        _ => "bin",
    }
}

fn sanitize_upload_filename(name: Option<&str>, fallback_stem: &str, mime: &str) -> String {
    let raw = name.unwrap_or(fallback_stem);
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let mut cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    cleaned = cleaned.trim().trim_matches('.').to_string();
    if cleaned.is_empty() {
        cleaned = "upload".to_string();
    }
    let has_extension = cleaned
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty());
    if !has_extension {
        cleaned.push('.');
        cleaned.push_str(mime_extension(mime));
    }
    cleaned.chars().take(200).collect()
}

fn url_filename_stem(url: &str) -> String {
    let last = url::Url::parse(url)
        .ok()
        .and_then(|parsed| {
            parsed
                .path_segments()
                .and_then(|mut segments| segments.next_back().map(str::to_string))
        })
        .unwrap_or_default();
    let stem = last
        .rsplit_once('.')
        .map_or_default(|(stem, _)| stem)
        .to_string();
    if stem.is_empty() {
        "upload".to_string()
    } else {
        stem
    }
}

fn parse_file_ids(args: &serde_json::Value) -> Result<Vec<String>, String> {
    let Some(value) = args.get("fileIds") else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err("fileIds は配列で指定してください。".to_string());
    };
    if items.len() > MAX_FILE_IDS {
        return Err(format!("fileIds は最大 {MAX_FILE_IDS} 件です。"));
    }
    let mut ids: Vec<String> = Vec::new();
    for item in items {
        let Some(id) = item.as_str().map(str::trim).filter(|id| !id.is_empty()) else {
            return Err("fileIds に空のIDが含まれています。".to_string());
        };
        if id.len() > MAX_ID_CHARS
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err("fileIds に不正なIDが含まれています。".to_string());
        }
        if !ids.iter().any(|existing| existing == id) {
            ids.push(id.to_string());
        }
    }
    Ok(ids)
}

fn optional_string(args: &serde_json::Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// ノートIDの正規化 (TS optionalNoteId parity) — /notes/... URL も受理
fn optional_note_id(args: &serde_json::Value, key: &str, server_host: &str) -> Option<String> {
    normalize_note_id(&optional_string(args, key)?, server_host)
}

fn normalize_note_id(raw: &str, server_host: &str) -> Option<String> {
    if !raw.is_empty() && raw.len() <= 64 && raw.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Some(raw.to_string());
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        if let Ok(url) = url::Url::parse(raw) {
            if url.host_str() != Some(server_host) {
                return None;
            }
            let path = url.path().trim_end_matches('/');
            if let Some(id) = path.strip_prefix("/notes/") {
                if !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric())
                {
                    return Some(id.to_string());
                }
            }
        }
    }
    None
}

pub(crate) enum UserTarget {
    Id(String),
    Acct {
        username: String,
        host: Option<String>,
    },
}

/// ユーザー指定の正規化 (TS normalizeUserTarget parity)
pub(crate) fn normalize_user_target(args: &serde_json::Value) -> Result<UserTarget, String> {
    if let Some(user_id) = optional_string(args, "userId") {
        return Ok(UserTarget::Id(user_id));
    }
    let mut username = match optional_string(args, "username") {
        Some(u) => u,
        None => return Err("userId または username を指定してください。".to_string()),
    };
    if let Some(stripped) = username.strip_prefix('@') {
        username = stripped.to_string();
    }
    let mut host = optional_string(args, "host");
    let parts: Vec<String> = username
        .split('@')
        .map(std::string::ToString::to_string)
        .collect();
    if parts.len() > 2 {
        return Err("username は @user@host 形式で指定してください。".to_string());
    }
    if parts.len() == 2 {
        username = parts[0].clone();
        let embedded = parts[1].clone();
        if let Some(h) = &host {
            if *h != embedded {
                return Err("username に含まれる host と host 引数が一致しません。".to_string());
            }
        }
        host = Some(embedded);
    }
    if username.is_empty()
        || username.len() > 64
        || !username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err("username が不正です。".to_string());
    }
    if let Some(h) = &host {
        if h.is_empty()
            || h.len() > 253
            || !h
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        {
            return Err("host が不正です。".to_string());
        }
    }
    Ok(UserTarget::Acct { username, host })
}

fn target_dedupe_key(args: &serde_json::Value) -> serde_json::Value {
    match normalize_user_target(args) {
        Ok(UserTarget::Id(id)) => json!({"kind": "id", "userId": id}),
        Ok(UserTarget::Acct { username, host }) => {
            json!({"kind": "acct", "username": username, "host": host})
        }
        Err(_) => args.clone(),
    }
}

fn error_result(summary: impl Into<String>) -> CapabilityResult {
    CapabilityResult::error(summary)
}

fn normalize_for_match(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars().flat_map(char::to_lowercase) {
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

/// ASCII 英単語を単語境界で含むか。日本語に隣接していても境界とみなす。
fn contains_ascii_word(haystack: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(word) {
        let abs = start + pos;
        let end = abs + word.len();
        let before_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let after_ok = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
        if start >= haystack.len() {
            break;
        }
    }
    false
}

fn is_account_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'@' | b'.')
}

fn contains_account_token(t1: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = t1.as_bytes();
    let mut start = 0;
    while let Some(pos) = t1[start..].find(needle) {
        let abs = start + pos;
        let end = abs + needle.len();
        let before_ok = abs == 0 || !is_account_token_byte(bytes[abs - 1]);
        let after_ok = end >= bytes.len() || !is_account_token_byte(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
        if start >= t1.len() {
            break;
        }
    }
    false
}

fn contains_at_token(t1: &str, name: &str) -> bool {
    contains_account_token(t1, &format!("@{name}"))
}

fn strip_leading_at(value: &str) -> &str {
    value.strip_prefix('@').unwrap_or(value)
}

fn unfollow_phrase(t1: &str) -> bool {
    t1.contains("フォロー解除")
        || t1.contains("フォローを解除")
        || t1.contains("フォローを取り消")
        || t1.contains("フォロー取り消")
        || t1.contains("アンフォロー")
        || contains_ascii_word(t1, "unfollow")
}

fn unreact_phrase(t1: &str) -> bool {
    t1.contains("リアクション解除")
        || t1.contains("リアクションを消")
        || t1.contains("リアクションを外")
        || t1.contains("リアクションを取り消")
        || t1.contains("リアクション取消")
        || contains_ascii_word(t1, "unreact")
}

fn unrenote_phrase(t1: &str) -> bool {
    t1.contains("リノート解除")
        || t1.contains("リノートを解除")
        || t1.contains("リノートを取り消")
        || t1.contains("リノート取消")
        || t1.contains("rn解除")
        || t1.contains("rnを解除")
        || contains_ascii_word(t1, "unrenote")
}

fn reference_action_explicit(t1: &str, capability_name: &str) -> bool {
    match capability_name {
        "misskey_follow_user" => {
            (t1.contains("フォロー") && !unfollow_phrase(t1)) || contains_ascii_word(t1, "follow")
        }
        "misskey_unfollow_user" => unfollow_phrase(t1),
        "misskey_unreact_note" => unreact_phrase(t1),
        "misskey_renote_note" => {
            !unrenote_phrase(t1)
                && (t1.contains("リノート")
                    || t1.contains("ブースト")
                    || contains_ascii_word(t1, "renote")
                    || contains_ascii_word(t1, "rn"))
        }
        "misskey_unrenote_note" => unrenote_phrase(t1),
        "misskey_delete_note" => {
            (t1.contains("削除") || t1.contains("消して") || contains_ascii_word(t1, "delete"))
                && !unreact_phrase(t1)
                && !unfollow_phrase(t1)
                && !unrenote_phrase(t1)
        }
        _ => false,
    }
}

fn extract_note_id_for_match(raw: &str) -> String {
    let lower = raw.trim().to_lowercase();
    if let Some(idx) = lower.find("/notes/") {
        let rest = &lower[idx + "/notes/".len()..];
        let id: String = rest
            .chars()
            .take_while(|c: &char| c.is_ascii_alphanumeric())
            .collect();
        if !id.is_empty() {
            return id;
        }
    }
    lower
}

fn acct_explicit(t1: &str, raw_acct: &str) -> bool {
    let acct = strip_leading_at(raw_acct.trim()).to_lowercase();
    if acct.is_empty() {
        return false;
    }
    if acct.contains('@') {
        contains_account_token(t1, &format!("@{acct}")) || contains_account_token(t1, &acct)
    } else {
        contains_at_token(t1, &acct)
    }
}

fn username_target_explicit(t1: &str, username_raw: &str, host: Option<&str>) -> bool {
    let lower = strip_leading_at(username_raw.trim()).to_lowercase();
    let parts: Vec<&str> = lower.split('@').collect();
    match (parts.as_slice(), host) {
        ([name, embedded_host], Some(h)) => {
            if !h.eq_ignore_ascii_case(embedded_host) {
                return false;
            }
            acct_explicit(t1, &format!("{name}@{embedded_host}"))
        }
        ([name, embedded_host], None) => acct_explicit(t1, &format!("{name}@{embedded_host}")),
        ([name], Some(h)) => acct_explicit(t1, &format!("{name}@{h}")),
        // username だけでは同名別人を区別できないため @username の acct 形式を要求
        ([name], None) => contains_at_token(t1, name),
        _ => false,
    }
}

fn user_target_explicit(t1: &str, args: &serde_json::Value) -> bool {
    if let Some(user_id) = optional_string(args, "userId") {
        if !contains_account_token(t1, &user_id.to_lowercase()) {
            return false;
        }
    }
    if let Some(acct) = optional_string(args, "acct") {
        if !acct_explicit(t1, &acct) {
            return false;
        }
    }
    match (
        optional_string(args, "username"),
        optional_string(args, "host"),
    ) {
        (Some(username), host) => {
            if !username_target_explicit(t1, &username, host.as_deref()) {
                return false;
            }
        }
        (None, Some(_)) => return false,
        (None, None) => {}
    }
    true
}

fn note_target_explicit(t1: &str, args: &serde_json::Value) -> bool {
    for key in ["noteId", "replyId", "renoteId"] {
        if let Some(raw) = optional_string(args, key) {
            let id = extract_note_id_for_match(&raw);
            if id.is_empty() || !contains_account_token(t1, &id) {
                return false;
            }
        }
    }
    true
}

pub(crate) fn reaction_is_t1_grounded(
    t1: &str,
    note_id: &str,
    reaction: &str,
    server_host: &str,
) -> bool {
    use unicode_segmentation::UnicodeSegmentation;

    let normalized = normalize_for_match(t1);
    if unreact_phrase(&normalized)
        || !(normalized.contains("リアクション")
            || normalized.contains("絵文字")
            || contains_ascii_word(&normalized, "react"))
        || reaction.trim() != reaction
        || !crate::aichat::reaction_policy::is_single_reaction(reaction)
    {
        return false;
    }
    let server_url = url::Url::parse(server_host).ok();
    let server_host = server_url
        .as_ref()
        .and_then(url::Url::host_str)
        .unwrap_or(server_host);
    let target_explicit = t1.split_whitespace().any(|token| {
        let token = token.trim_matches(['(', ')', ',', '、', '。']);
        normalize_note_id(token, server_host).as_deref() == Some(note_id)
    });
    let emoji_explicit = if reaction.starts_with(':') {
        t1.match_indices(reaction).any(|(start, _)| {
            let bytes = t1.as_bytes();
            let end = start + reaction.len();
            (start == 0 || bytes[start - 1] != b':') && (end == bytes.len() || bytes[end] != b':')
        })
    } else {
        t1.graphemes(true).any(|grapheme| grapheme == reaction)
    };
    target_explicit && emoji_explicit
}

/// T1 (直接ユーザー発言) にアクションと対象が明示された参照系操作だけを許可する。
/// ノート作成とリアクション付与は、投稿設定や絵文字まで T1 から確定できないため確認する。
fn upload_is_t1_grounded(t1_user_text: &str, args: &serde_json::Value) -> bool {
    let t1 = normalize_for_match(t1_user_text);
    if t1.is_empty() {
        return false;
    }
    let action = t1.contains("アップロード")
        || t1.contains("添付")
        || contains_ascii_word(&t1, "upload")
        || contains_ascii_word(&t1, "attach");
    if !action {
        return false;
    }
    // URL は第三者コンテンツ由来のものへ差し替えられないよう、T1 に現れた
    // URL だけを根拠にする。mediaId は gate を通さない生成物専用の参照。
    let Some(url) = optional_string(args, "url") else {
        return false;
    };
    t1.contains(&normalize_for_match(&url))
}

/// master の通常ターンでは、生成メディアの添付や現在の発言への返信まで
/// 毎回確認を挟まない。現在の発言への返信、添付付きの新規ノート、または
/// T1 にノート作成/投稿と対象が明示された場合だけ確認を省略する。
fn create_note_is_t1_grounded(
    t1_user_text: &str,
    args: &serde_json::Value,
    current_msg_id: &str,
    server_host: &str,
) -> bool {
    let reply_is_current =
        optional_note_id(args, "replyId", server_host).as_deref() == Some(current_msg_id);
    let has_files = args
        .get("fileIds")
        .and_then(|v| v.as_array())
        .is_some_and(|files| {
            files
                .iter()
                .any(|v| v.as_str().is_some_and(|id| !id.trim().is_empty()))
        });
    let t1 = normalize_for_match(t1_user_text);
    for key in ["replyId", "renoteId"] {
        if args.get(key).and_then(|v| v.as_str()).is_some() {
            let Some(id) = optional_note_id(args, key, server_host) else {
                return false;
            };
            if key == "replyId" && id == current_msg_id {
                continue;
            }
            if !t1.contains(&normalize_for_match(&id)) {
                return false;
            }
        }
    }
    if reply_is_current {
        return true;
    }
    if has_files {
        return true;
    }
    if t1.is_empty() {
        return false;
    }
    t1.contains("ノート")
        || t1.contains("投稿")
        || t1.contains("ポスト")
        || t1.contains("ツイート")
        || t1.contains("返信")
        || t1.contains("リプライ")
        || t1.contains("引用")
        || t1.contains("リノート")
        || contains_ascii_word(&t1, "note")
        || contains_ascii_word(&t1, "post")
        || contains_ascii_word(&t1, "tweet")
        || contains_ascii_word(&t1, "reply")
        || contains_ascii_word(&t1, "renote")
}

fn is_t1_grounded(t1_user_text: &str, capability_name: &str, args: &serde_json::Value) -> bool {
    let t1 = normalize_for_match(t1_user_text);
    if t1.is_empty() {
        return false;
    }
    if capability_name == "misskey_upload_file" {
        return upload_is_t1_grounded(t1_user_text, args);
    }
    if !reference_action_explicit(&t1, capability_name) {
        return false;
    }
    if !note_target_explicit(&t1, args) {
        return false;
    }
    if !user_target_explicit(&t1, args) {
        return false;
    }
    true
}

/// 厳密 master 検証 (TS unverifiedMasterResult parity)
fn unverified_master_result(ctx: &CapabilityExecutionContext) -> Option<CapabilityResult> {
    if ctx.is_verified_master_user_id {
        return None;
    }
    let mut r = CapabilityResult::error(
        "この操作は bot.masterUserId に厳密一致するローカルmasterだけが実行できます。",
    );
    r.status = CapabilityStatus::Denied;
    Some(r)
}

/// 共有依存。API・サーバーホスト・確認待ちストア
#[derive(Clone)]
pub struct MisskeyActionDeps {
    pub api: ai_misskey::ApiClient,
    pub server_host: String,
    pub pending: Arc<PendingConfirmations>,
    pub bot_user_id: String,
    pub ledger: Arc<ActionLedger>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconcileOutcome {
    Confirmed,
    Failed,
    Unknown,
}

fn api_error_message(error: ai_misskey::ApiError) -> String {
    // API のレスポンス本文にはサーバー内部情報が含まれうるため、
    // ツール結果・返信本文には status だけを出す。
    match error {
        ai_misskey::ApiError::Api { status, .. } => format!("API error (status {status})"),
        other => other.to_string(),
    }
}

fn reconcile_follow_outcome(endpoint: &str, user: &serde_json::Value) -> ReconcileOutcome {
    let Some(is_following) = user.get("isFollowing").and_then(serde_json::Value::as_bool) else {
        return ReconcileOutcome::Unknown;
    };
    let desired = endpoint == "following/create";
    if is_following == desired {
        ReconcileOutcome::Confirmed
    } else {
        ReconcileOutcome::Failed
    }
}

fn reconcile_react_outcome(note: &serde_json::Value, expected: Option<&str>) -> ReconcileOutcome {
    let actual = note.get("myReaction").and_then(serde_json::Value::as_str);
    match (expected, actual) {
        (Some(expected), Some(actual)) if expected == actual => ReconcileOutcome::Confirmed,
        _ => ReconcileOutcome::Failed,
    }
}

fn reconcile_unreact_outcome(note: &serde_json::Value) -> ReconcileOutcome {
    if note
        .get("myReaction")
        .and_then(serde_json::Value::as_str)
        .is_none()
    {
        ReconcileOutcome::Confirmed
    } else {
        ReconcileOutcome::Failed
    }
}

fn reconcile_create_note_outcome(
    notes: &serde_json::Value,
    params: &serde_json::Value,
) -> ReconcileOutcome {
    let Some(items) = notes.as_array() else {
        return ReconcileOutcome::Unknown;
    };
    let expected_text = params.get("text").and_then(|v| v.as_str());
    let expected_renote = params.get("renoteId").and_then(|v| v.as_str());
    let expected_reply = params.get("replyId").and_then(|v| v.as_str());
    let expected_files: Option<Vec<&str>> = params
        .get("fileIds")
        .and_then(|v| v.as_array())
        .map(|items| items.iter().filter_map(|id| id.as_str()).collect());
    if expected_text.is_none() && expected_renote.is_none() && expected_reply.is_none() {
        return ReconcileOutcome::Unknown;
    }
    for note in items {
        let text_match = expected_text
            .is_none_or(|expected| note.get("text").and_then(|v| v.as_str()) == Some(expected));
        let renote_match = expected_renote
            .is_none_or(|expected| note.get("renoteId").and_then(|v| v.as_str()) == Some(expected));
        let reply_match = expected_reply
            .is_none_or(|expected| note.get("replyId").and_then(|v| v.as_str()) == Some(expected));
        let files_match = expected_files.as_ref().is_none_or(|expected| {
            let actual: Vec<&str> =
                note.get("files")
                    .and_then(|v| v.as_array())
                    .map_or_default(|items| {
                        items
                            .iter()
                            .filter_map(|file| file.get("id").and_then(|id| id.as_str()))
                            .collect()
                    });
            expected.iter().all(|id| actual.contains(id))
        });
        if text_match && renote_match && reply_match && files_match {
            return ReconcileOutcome::Confirmed;
        }
    }
    ReconcileOutcome::Unknown
}

impl MisskeyActionDeps {
    /// 台帳で開始判定し、照合が必要ならリモート状態を確認する。
    async fn begin_ledger_write(
        &self,
        endpoint: &str,
        params: &serde_json::Value,
    ) -> Result<String, String> {
        let key = action_key(endpoint, params);
        let digest = params_digest(params);
        match self.ledger.begin(&key, endpoint, &digest).await {
            LedgerBegin::Proceed => Ok(key),
            LedgerBegin::AlreadyConfirmed => {
                Err("同じ操作は既に実行済みです。二重実行を防ぐため送信しません。".to_string())
            }
            LedgerBegin::NeedsReconciliation => {
                match self.reconcile_unknown(endpoint, params).await {
                    ReconcileOutcome::Confirmed => {
                        self.ledger.mark_confirmed(&key).await;
                        Err("前回の操作は既に実行済みでした。".to_string())
                    }
                    ReconcileOutcome::Failed => {
                        self.ledger.mark_failed(&key).await;
                        match self.ledger.begin(&key, endpoint, &digest).await {
                            LedgerBegin::Proceed => Ok(key),
                            _ => {
                                Err("前回の実行結果の照合後に再送を開始できませんでした。"
                                    .to_string())
                            }
                        }
                    }
                    ReconcileOutcome::Unknown => Err(
                        "前回の実行結果が不明です。二重実行を防ぐため自動再送しません。"
                            .to_string(),
                    ),
                }
            }
        }
    }

    async fn record_write_failure(&self, key: &str, error: &ai_misskey::ApiError) {
        match error {
            ai_misskey::ApiError::Api { status, .. } if *status < 500 => {
                self.ledger.mark_failed(key).await;
            }
            _ => {
                self.ledger.mark_unknown(key).await;
            }
        }
    }

    async fn api_post(
        &self,
        endpoint: &str,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let key = self.begin_ledger_write(endpoint, params).await?;
        match self
            .api
            // 書き込み系は再送で二重実行しうるためリトライしない。
            .api::<serde_json::Value>(endpoint, params, false)
            .await
        {
            Ok(value) => {
                self.ledger.mark_confirmed(&key).await;
                Ok(value)
            }
            Err(e) => {
                self.record_write_failure(&key, &e).await;
                tracing::warn!(endpoint, error = %e, "misskey capability api failed");
                // API のレスポンス本文にはサーバー内部情報が含まれうるため、
                // ツール結果・返信本文には status だけを出す。
                Err(api_error_message(e))
            }
        }
    }

    /// ノート投稿は ApiClient::create_note の posting policy を通しつつ、
    /// 同じ台帳の exactly-once 状態機械で送信する。
    async fn api_create_note(
        &self,
        create: ai_misskey::types::CreateNote,
    ) -> Result<ai_misskey::types::Note, String> {
        let endpoint = "notes/create";
        let params = match serde_json::to_value(&create) {
            Ok(value) => value,
            Err(e) => {
                tracing::warn!(endpoint, error = %e, "failed to serialize create note params");
                serde_json::Value::Null
            }
        };
        let key = self.begin_ledger_write(endpoint, &params).await?;
        match self.api.create_note(create).await {
            Ok(note) => {
                self.ledger.mark_confirmed(&key).await;
                Ok(note)
            }
            Err(e) => {
                self.record_write_failure(&key, &e).await;
                tracing::warn!(endpoint, error = %e, "misskey capability api failed");
                Err(api_error_message(e))
            }
        }
    }

    /// 前回の結果が不明な write を読み取り API で照合する。
    async fn reconcile_unknown(
        &self,
        endpoint: &str,
        params: &serde_json::Value,
    ) -> ReconcileOutcome {
        match endpoint {
            "following/create" | "following/delete" => {
                let Some(user_id) = params.get("userId").and_then(|v| v.as_str()) else {
                    return ReconcileOutcome::Unknown;
                };
                match self
                    .api_read("users/show", &json!({"userId": user_id}))
                    .await
                {
                    Ok(user) => reconcile_follow_outcome(endpoint, &user),
                    Err(_) => ReconcileOutcome::Unknown,
                }
            }
            "notes/reactions/create" => {
                let Some(note_id) = params.get("noteId").and_then(|v| v.as_str()) else {
                    return ReconcileOutcome::Unknown;
                };
                let expected = params.get("reaction").and_then(|v| v.as_str());
                match self
                    .api_read("notes/show", &json!({"noteId": note_id}))
                    .await
                {
                    Ok(note) => reconcile_react_outcome(&note, expected),
                    Err(_) => ReconcileOutcome::Unknown,
                }
            }
            "notes/reactions/delete" => {
                let Some(note_id) = params.get("noteId").and_then(|v| v.as_str()) else {
                    return ReconcileOutcome::Unknown;
                };
                match self
                    .api_read("notes/show", &json!({"noteId": note_id}))
                    .await
                {
                    Ok(note) => reconcile_unreact_outcome(&note),
                    Err(_) => ReconcileOutcome::Unknown,
                }
            }
            "notes/create" => {
                let query = json!({
                    "userId": self.bot_user_id,
                    "limit": 20,
                    "withReplies": true,
                    "withRenotes": true,
                });
                match self.api_read("users/notes", &query).await {
                    Ok(notes) => reconcile_create_note_outcome(&notes, params),
                    Err(_) => ReconcileOutcome::Unknown,
                }
            }
            _ => ReconcileOutcome::Unknown,
        }
    }

    /// 読み取り専用 API。冪等なので 429/5xx のリトライを許可する。
    async fn api_read(
        &self,
        endpoint: &str,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.api
            .api::<serde_json::Value>(endpoint, params, true)
            .await
            .map_err(|e| {
                tracing::warn!(endpoint, error = %e, "misskey capability read failed");
                match e {
                    ai_misskey::ApiError::Api { status, .. } => {
                        format!("API error (status {status})")
                    }
                    other => other.to_string(),
                }
            })
    }

    /// 第三者・外部コンテンツがある場合、直接発言で裏付けられない操作を確認待ちにする。
    async fn gate_write(
        &self,
        ctx: &CapabilityExecutionContext,
        capability_name: &str,
        args: &serde_json::Value,
    ) -> Option<CapabilityResult> {
        if ctx.is_confirmed_write_action {
            return None;
        }
        if !ctx.has_third_party_context && !ctx.external_content_seen.load(Ordering::SeqCst) {
            return None;
        }
        let grounded = if capability_name == "misskey_create_note"
            && ctx.is_verified_master_user_id
            && !ctx.has_third_party_context
        {
            create_note_is_t1_grounded(&ctx.t1_user_text, args, &ctx.msg_id, &self.server_host)
        } else if capability_name == "misskey_react_note" {
            optional_note_id(args, "noteId", &self.server_host)
                .zip(optional_string(args, "reaction"))
                .is_some_and(|(note_id, reaction)| {
                    reaction_is_t1_grounded(
                        &ctx.t1_user_text,
                        &note_id,
                        &reaction,
                        &self.server_host,
                    )
                })
        } else {
            is_t1_grounded(&ctx.t1_user_text, capability_name, args)
        };
        if grounded {
            return None;
        }
        let args_map = args.as_object().cloned().unwrap_or_default();
        if self
            .pending
            .set(
                &ctx.user_id,
                &ctx.msg_id,
                ctx.is_chat,
                capability_name,
                args_map,
            )
            .await
            .is_err()
        {
            return Some(error_result(format!(
                "確認待ちの別のMisskey操作が残っています。先に「{MISSKEY_ACTION_CONFIRM_TEXT}」または「{MISSKEY_ACTION_CANCEL_TEXT}」で答えてから、新しい操作を依頼してください。"
            )));
        }
        let mut r = CapabilityResult::ok(format!(
            "確認待ちです。{capability_name} はまだ実行されていません。masterに操作内容を示し、実行する場合は「{MISSKEY_ACTION_CONFIRM_TEXT}」、止める場合は「{MISSKEY_ACTION_CANCEL_TEXT}」とだけ返信するよう案内してください。"
        ));
        r.status = CapabilityStatus::NeedsConfirmation;
        r.data = Some(json!({
            "capabilityName": capability_name,
            "args": args,
            "confirmText": MISSKEY_ACTION_CONFIRM_TEXT,
            "cancelText": MISSKEY_ACTION_CANCEL_TEXT,
        }));
        Some(r)
    }

    async fn resolve_target_user(
        &self,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let target = normalize_user_target(args)?;
        let params = match &target {
            UserTarget::Id(id) => json!({"userId": id}),
            UserTarget::Acct { username, host } => {
                let mut p = json!({"username": username});
                if let Some(h) = host {
                    p["host"] = json!(h);
                }
                p
            }
        };
        let user = self
            .api_read("users/show", &params)
            .await
            .map_err(|e| format!("対象ユーザーの取得に失敗しました: {e}"))?;
        if user.get("id").and_then(|v| v.as_str()).is_none() {
            return Err("対象ユーザーが見つかりませんでした。".to_string());
        }
        Ok(user)
    }
}

fn format_user_for_log(user: &serde_json::Value) -> String {
    let username = user.get("username").and_then(|v| v.as_str()).unwrap_or("?");
    match user.get("host").and_then(|v| v.as_str()) {
        Some(host) => format!("@{username}@{host}"),
        None => format!("@{username}"),
    }
}

// ---- upload file ----

pub struct UploadFileCapability {
    pub deps: MisskeyActionDeps,
}

#[async_trait]
impl Capability for UploadFileCapability {
    fn name(&self) -> &'static str {
        "misskey_upload_file"
    }
    fn module_name(&self) -> &'static str {
        "misskey-actions"
    }
    fn risk(&self) -> CapabilityRisk {
        CapabilityRisk::PrivateWrite
    }
    fn master_only(&self) -> bool {
        true
    }
    fn requires_master_user_id(&self) -> bool {
        true
    }
    fn description(&self) -> &str {
        "botアカウントのMisskeyドライブにファイルをアップロードします。MCPツール結果に表示された mediaId か、取得可能なURLを指定します。返した fileId を misskey_create_note の fileIds に渡すとノートに添付できます。master本人が明示的にアップロードを頼んだときだけ使ってください。"
    }
    fn examples(&self) -> Vec<String> {
        vec![
            "この画像をアップロードして".to_string(),
            "生成した動画をノートに添付して".to_string(),
        ]
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "mediaId": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_ID_CHARS,
                    "description": "MCPツール結果に表示された mediaId（例: media_1）。",
                },
                "url": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 2048,
                    "description": "アップロードするファイルのURL。mediaId の代わりに指定します。",
                },
                "name": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 200,
                    "description": "ファイル名。省略時は mediaId や MIME タイプから生成します。",
                },
            },
            "required": [],
        })
    }
    async fn execute(
        &self,
        ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        if let Some(denied) = unverified_master_result(ctx) {
            return Ok(denied);
        }
        let media_id = optional_string(&args, "mediaId");
        let url = optional_string(&args, "url");
        if media_id.is_some() == url.is_some() {
            return Ok(error_result(
                "mediaId か url のどちらか一方を指定してください。",
            ));
        }
        // 生成物の mediaId はサーバー発行の参照なので確認を挟まない。
        // 外部 URL は外部コンテンツを読んだターンでは T1 に URL が明示された
        // 場合だけ確認なしで通す。
        if media_id.is_none() {
            if let Some(confirmation) = self.deps.gate_write(ctx, self.name(), &args).await {
                return Ok(confirmation);
            }
        }
        self.exec_upload(ctx, args).await
    }
}

impl UploadFileCapability {
    async fn exec_upload(
        &self,
        ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let media_id = optional_string(&args, "mediaId");
        let url = optional_string(&args, "url");
        if media_id.is_some() == url.is_some() {
            return Ok(error_result(
                "mediaId か url のどちらか一方を指定してください。",
            ));
        }
        let max_file_size = self
            .deps
            .api
            .meta()
            .await
            .ok()
            .and_then(|meta| meta.max_file_size)
            .unwrap_or(MAX_UPLOAD_BYTES as u64);
        let limit = max_file_size.min(MAX_UPLOAD_BYTES as u64).max(1) as usize;
        let (data, mime_type, fallback_stem) = if let Some(media_id) = media_id {
            let Some(media) = ctx.media_store.get(&media_id) else {
                return Ok(error_result(
                    "mediaId が見つかりません。MCPツール結果の mediaId を確認してください（期限切れの可能性があります）。",
                ));
            };
            if media.data.len() > limit {
                return Ok(error_result(format!(
                    "ファイルサイズが上限（{limit} bytes）を超えています。"
                )));
            }
            (media.data, media.mime_type, media_id)
        } else {
            let Some(url) = url else {
                return Ok(error_result(
                    "mediaId か url のどちらか一方を指定してください。",
                ));
            };
            let stem = url_filename_stem(&url);
            match crate::aichat::media::fetch_media_url(&url, limit).await {
                Ok(fetched) => (fetched.data, fetched.content_type, stem),
                Err(e) => return Ok(error_result(e)),
            }
        };
        let name = optional_string(&args, "name");
        let filename = sanitize_upload_filename(name.as_deref(), &fallback_stem, &mime_type);
        match self
            .deps
            .api
            .upload_drive_file(data, &filename, &mime_type)
            .await
        {
            Ok(file) => {
                let file_id = file.id.clone();
                let file_name = if file.name.is_empty() {
                    filename.clone()
                } else {
                    file.name.clone()
                };
                let content_type = file
                    .content_type
                    .clone()
                    .unwrap_or_else(|| mime_type.clone());
                let mut r = CapabilityResult::ok(format!(
                    "ファイルをアップロードしました。fileId: {file_id} (name: {file_name}, type: {content_type})。ノートに添付するときは misskey_create_note の fileIds にこの fileId を指定してください。"
                ));
                r.data = Some(json!({
                    "fileId": file_id,
                    "name": file_name,
                    "type": content_type,
                    "size": file.size,
                    "url": file.url,
                }));
                r.artifacts.push(CapabilityArtifact {
                    id: file_id,
                    filename: Some(file_name),
                    role: Some("attachment".to_string()),
                });
                Ok(r)
            }
            Err(e) => Ok(error_result(format!(
                "ファイルのアップロードに失敗しました: {}",
                api_error_message(e)
            ))),
        }
    }
}

macro_rules! define_write_capability {
    ($name:ident, $tool:literal, $desc:literal, $examples:expr, $params:expr, $risk:expr, $exec:ident) => {
        pub struct $name {
            pub deps: MisskeyActionDeps,
        }

        #[async_trait]
        impl Capability for $name {
            fn name(&self) -> &'static str {
                $tool
            }
            fn module_name(&self) -> &'static str {
                "misskey-actions"
            }
            fn risk(&self) -> CapabilityRisk {
                $risk
            }
            fn master_only(&self) -> bool {
                true
            }
            fn requires_master_user_id(&self) -> bool {
                true
            }
            fn description(&self) -> &str {
                $desc
            }
            fn examples(&self) -> Vec<String> {
                $examples.iter().map(|s| s.to_string()).collect()
            }
            fn parameters_schema(&self) -> serde_json::Value {
                $params
            }
            fn dedupe_key(&self, args: &serde_json::Value) -> serde_json::Value {
                target_dedupe_key(args)
            }
            async fn execute(
                &self,
                ctx: &CapabilityExecutionContext,
                args: serde_json::Value,
            ) -> anyhow::Result<CapabilityResult> {
                if let Some(denied) = unverified_master_result(ctx) {
                    return Ok(denied);
                }
                if let Some(confirmation) = self.deps.gate_write(ctx, $tool, &args).await {
                    return Ok(confirmation);
                }
                self.$exec(ctx, args).await
            }
        }
    };
}

fn user_target_args() -> serde_json::Value {
    json!({
        "userId": {
            "type": "string",
            "minLength": 1,
            "maxLength": MAX_ID_CHARS,
            "description": "対象ユーザーID。分かっている場合はこれを使い、username/hostより優先されます。",
        },
        "username": {
            "type": "string",
            "minLength": 1,
            "maxLength": 320,
            "description": "対象ユーザー名。@user または @user@example.com 形式でも指定できます。",
        },
        "host": {
            "type": "string",
            "minLength": 1,
            "maxLength": 253,
            "description": "リモートユーザーのホスト。usernameにhostが含まれる場合は省略できます。",
        },
    })
}

fn note_id_args(desc: &str) -> serde_json::Value {
    json!({
        "noteId": {
            "type": "string",
            "minLength": 1,
            "maxLength": MAX_NOTE_INPUT_CHARS,
            "description": format!("{desc}。Misskeyの /notes/... URLも指定できます。"),
        },
    })
}

// ---- follow / unfollow ----

pub struct FollowUserCapability {
    pub deps: MisskeyActionDeps,
    pub follow: bool,
}

impl FollowUserCapability {
    async fn exec_follow(
        &self,
        _ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let user = match self.deps.resolve_target_user(&args).await {
            Ok(u) => u,
            Err(e) => return Ok(error_result(e)),
        };
        let user_id = user
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let endpoint = if self.follow {
            "following/create"
        } else {
            "following/delete"
        };
        let action = if self.follow {
            "フォロー"
        } else {
            "フォロー解除"
        };
        match self
            .deps
            .api_post(endpoint, &json!({"userId": user_id}))
            .await
        {
            Ok(_) => {
                let mut r = CapabilityResult::ok(format!(
                    "{}を{}しました。",
                    format_user_for_log(&user),
                    action
                ));
                r.data = Some(json!({"userId": user_id, "follow": self.follow}));
                Ok(r)
            }
            Err(e) => Ok(error_result(format!(
                "{}の{}に失敗しました: {}",
                format_user_for_log(&user),
                action,
                e
            ))),
        }
    }
}

#[async_trait]
impl Capability for FollowUserCapability {
    fn name(&self) -> &'static str {
        if self.follow {
            "misskey_follow_user"
        } else {
            "misskey_unfollow_user"
        }
    }
    fn module_name(&self) -> &'static str {
        "misskey-actions"
    }
    fn risk(&self) -> CapabilityRisk {
        CapabilityRisk::UserState
    }
    fn master_only(&self) -> bool {
        true
    }
    fn requires_master_user_id(&self) -> bool {
        true
    }
    fn description(&self) -> &str {
        if self.follow {
            "botアカウントで指定ユーザーをフォローします。master本人が明示的に他者のフォローを頼んだときだけ使ってください。userIdが不明な場合は先に misskey_search_users で確認できます。"
        } else {
            "botアカウントで指定ユーザーのフォローを解除します。master本人が明示的に解除を頼んだときだけ使ってください。"
        }
    }
    fn examples(&self) -> Vec<String> {
        if self.follow {
            vec![
                "@_kokt@simkey.net をフォローして".to_string(),
                "このユーザーをフォローして".to_string(),
            ]
        } else {
            vec!["@_kokt@simkey.net のフォローを解除して".to_string()]
        }
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({"type": "object", "properties": user_target_args(), "required": []})
    }
    fn dedupe_key(&self, args: &serde_json::Value) -> serde_json::Value {
        target_dedupe_key(args)
    }
    async fn execute(
        &self,
        ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        if let Some(denied) = unverified_master_result(ctx) {
            return Ok(denied);
        }
        if let Some(confirmation) = self.deps.gate_write(ctx, self.name(), &args).await {
            return Ok(confirmation);
        }
        self.exec_follow(ctx, args).await
    }
}

// ---- create note ----

define_write_capability!(
    CreateNoteCapability,
    "misskey_create_note",
    "botアカウントで新規ノートまたは返信ノートを作成します。master本人が投稿内容を明示したときだけ使ってください。内容が曖昧な場合は実行せず確認してください。",
    ["この内容でノートして", "このノートに返信して"],
    json!({
        "type": "object",
        "properties": {
            "text": {"type": "string", "minLength": 1, "maxLength": MAX_NOTE_TEXT_CHARS, "description": "投稿本文。MFMを含められます。"},
            "visibility": {"type": "string", "enum": ["public", "home", "followers"], "description": "公開範囲。省略時はbot設定の既定値。返信では通常省略してください。"},
            "cw": {"type": "string", "minLength": 1, "maxLength": MAX_CW_CHARS, "description": "Content Warningの注記。必要な場合だけ指定します。"},
            "localOnly": {"type": "boolean", "description": "連合しないローカル投稿にするか。省略時false。"},
            "replyId": {"type": "string", "minLength": 1, "maxLength": MAX_NOTE_INPUT_CHARS, "description": "返信先ノートID。新規ノートでは省略します。"},
            "renoteId": {"type": "string", "minLength": 1, "maxLength": MAX_NOTE_INPUT_CHARS, "description": "引用対象ノートID。text必須の引用RNに使います。通常RNは misskey_renote_note を使ってください。"},
            "fileIds": {
                "type": "array",
                "items": {"type": "string", "minLength": 1, "maxLength": MAX_ID_CHARS},
                "maxItems": MAX_FILE_IDS,
                "description": "添付するMisskeyドライブのファイルID。misskey_upload_file が返した fileId を指定します。",
            },
        },
        "required": ["text"],
    }),
    CapabilityRisk::PublicWrite,
    exec_create_note
);

impl CreateNoteCapability {
    async fn exec_create_note(
        &self,
        ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let Some(text) = optional_string(&args, "text") else {
            return Ok(error_result("text を指定してください。"));
        };
        let visibility = optional_string(&args, "visibility");
        let cw = optional_string(&args, "cw");
        let raw_reply = optional_string(&args, "replyId");
        let raw_renote = optional_string(&args, "renoteId");
        let file_ids = match parse_file_ids(&args) {
            Ok(ids) => ids,
            Err(e) => return Ok(error_result(e)),
        };
        let reply_id = optional_note_id(&args, "replyId", &self.deps.server_host);
        let renote_id = optional_note_id(&args, "renoteId", &self.deps.server_host);
        if raw_reply.is_some() && reply_id.is_none() {
            return Ok(error_result(
                "replyId が不正です。ノートIDまたは /notes/... URLを指定してください。",
            ));
        }
        if raw_renote.is_some() && renote_id.is_none() {
            return Ok(error_result(
                "renoteId が不正です。ノートIDまたは /notes/... URLを指定してください。",
            ));
        }
        let local_only = args
            .get("localOnly")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);

        let mut params = json!({"text": text});
        if let Some(v) = &visibility {
            params["visibility"] = json!(v);
        }
        if let Some(c) = &cw {
            params["cw"] = json!(c);
        }
        if let Some(r) = &reply_id {
            params["replyId"] = json!(r);
        }
        if let Some(r) = &renote_id {
            params["renoteId"] = json!(r);
        }
        if local_only {
            params["localOnly"] = json!(true);
        }
        if !file_ids.is_empty() {
            params["fileIds"] = json!(file_ids);
        }

        // create_note 経由で投稿 (force_non_public/default visibility の制御を通す — TS ctx.ai.post parity)
        let create = ai_misskey::types::CreateNote {
            text: Some(text),
            cw,
            visibility,
            local_only: if local_only { Some(true) } else { None },
            reply_id: reply_id.clone(),
            renote_id: renote_id.clone(),
            file_ids: if file_ids.is_empty() {
                None
            } else {
                Some(file_ids.clone())
            },
            ..Default::default()
        };
        let _ = params;
        match self.deps.api_create_note(create).await {
            Ok(created) => {
                let created_id = created.id.clone();
                if reply_id.as_deref() == Some(ctx.msg_id.as_str()) {
                    ctx.reply_note_posted.store(true, Ordering::SeqCst);
                }
                let mut r = CapabilityResult::ok(format!("ノート {created_id} を作成しました。"));
                r.data = Some(json!({
                    "noteId": created_id,
                    "replyId": reply_id,
                    "renoteId": renote_id,
                    "localOnly": local_only,
                    "fileIds": file_ids,
                }));
                if !created_id.is_empty() {
                    r.created_note_ids.push(created_id);
                }
                Ok(r)
            }
            Err(e) => Ok(error_result(format!("ノート作成に失敗しました: {e}"))),
        }
    }
}

// ---- delete note ----

define_write_capability!(
    DeleteNoteCapability,
    "misskey_delete_note",
    "botアカウント自身が作成したノートを削除します。master本人が削除対象を明示したときだけ使ってください。",
    ["さっきのbotのノートを消して"],
    json!({"type": "object", "properties": note_id_args("削除するノートID"), "required": ["noteId"]}),
    CapabilityRisk::PublicWrite,
    exec_delete_note
);

impl DeleteNoteCapability {
    async fn exec_delete_note(
        &self,
        _ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let Some(note_id) = optional_note_id(&args, "noteId", &self.deps.server_host) else {
            return Ok(error_result("noteId を指定してください。"));
        };
        // 所有確認 (TS ensureOwnedNote parity)
        let note = match self
            .deps
            .api_read("notes/show", &json!({"noteId": note_id}))
            .await
        {
            Ok(n) => n,
            Err(e) => {
                return Ok(error_result(format!(
                    "ノート {note_id} の取得に失敗しました: {e}"
                )))
            }
        };
        if note.get("id").and_then(|v| v.as_str()).is_none() {
            return Ok(error_result(format!("ノート {note_id} が見つかりません。")));
        }
        let owner = note.get("userId").and_then(|v| v.as_str()).unwrap_or("");
        if owner != self.deps.bot_user_id {
            return Ok(error_result("bot自身が作成したノートだけを削除できます。"));
        }
        match self
            .deps
            .api_post("notes/delete", &json!({"noteId": note_id}))
            .await
        {
            Ok(_) => {
                let mut r = CapabilityResult::ok(format!("ノート {note_id} を削除しました。"));
                r.data = Some(json!({"noteId": note_id}));
                Ok(r)
            }
            Err(e) => Ok(error_result(format!(
                "ノート {note_id} の削除に失敗しました: {e}"
            ))),
        }
    }
}

// ---- renote / unrenote ----

define_write_capability!(
    RenoteCapability,
    "misskey_renote_note",
    "botアカウントで指定ノートをリノートします。master本人が明示したときだけ使ってください。引用ではなく通常リノートです。",
    ["このノートをRNして"],
    json!({"type": "object", "properties": note_id_args("リノートするノートID"), "required": ["noteId"]}),
    CapabilityRisk::PublicWrite,
    exec_renote
);

impl RenoteCapability {
    async fn exec_renote(
        &self,
        _ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let Some(note_id) = optional_note_id(&args, "noteId", &self.deps.server_host) else {
            return Ok(error_result("noteId を指定してください。"));
        };
        let create = ai_misskey::types::CreateNote {
            renote_id: Some(note_id.clone()),
            ..Default::default()
        };
        match self.deps.api_create_note(create).await {
            Ok(created) => {
                let created_id = created.id.clone();
                let mut r = CapabilityResult::ok(format!("ノート {note_id} をリノートしました。"));
                r.data = Some(json!({"noteId": note_id, "createdNoteId": created_id}));
                if !created_id.is_empty() {
                    r.created_note_ids.push(created_id);
                }
                Ok(r)
            }
            Err(e) => Ok(error_result(format!(
                "ノート {note_id} のリノートに失敗しました: {e}"
            ))),
        }
    }
}

define_write_capability!(
    UnrenoteCapability,
    "misskey_unrenote_note",
    "botアカウントによる指定ノートのリノートを取り消します。master本人が明示したときだけ使ってください。",
    ["このノートのRNを取り消して"],
    json!({"type": "object", "properties": note_id_args("リノート解除する対象ノートID"), "required": ["noteId"]}),
    CapabilityRisk::PublicWrite,
    exec_unrenote
);

impl UnrenoteCapability {
    async fn exec_unrenote(
        &self,
        _ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let Some(note_id) = optional_note_id(&args, "noteId", &self.deps.server_host) else {
            return Ok(error_result("noteId を指定してください。"));
        };
        match self
            .deps
            .api_post("notes/unrenote", &json!({"noteId": note_id}))
            .await
        {
            Ok(_) => {
                let mut r =
                    CapabilityResult::ok(format!("ノート {note_id} のリノートを取り消しました。"));
                r.data = Some(json!({"noteId": note_id}));
                Ok(r)
            }
            Err(e) => Ok(error_result(format!(
                "ノート {note_id} のリノート取り消しに失敗しました: {e}"
            ))),
        }
    }
}

// ---- react / unreact ----

define_write_capability!(
    ReactCapability,
    "misskey_react_note",
    "botアカウントで指定ノートにリアクションを付けます。master本人が絵文字と対象を明示したときだけ使ってください。",
    ["このノートに👍を付けて", "このノートに :love: を付けて"],
    json!({
        "type": "object",
        "properties": {
            "noteId": note_id_args("リアクションするノートID")["noteId"],
            "reaction": {"type": "string", "minLength": 1, "maxLength": MAX_EMOJI_CHARS, "description": "Unicode絵文字、または :custom_emoji: 形式。"},
        },
        "required": ["noteId", "reaction"],
    }),
    CapabilityRisk::PublicWrite,
    exec_react
);

impl ReactCapability {
    async fn exec_react(
        &self,
        _ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let Some(note_id) = optional_note_id(&args, "noteId", &self.deps.server_host) else {
            return Ok(error_result("noteId を指定してください。"));
        };
        let Some(reaction) = optional_string(&args, "reaction") else {
            return Ok(error_result("reaction を指定してください。"));
        };
        match self
            .deps
            .api_post(
                "notes/reactions/create",
                &json!({"noteId": note_id, "reaction": reaction}),
            )
            .await
        {
            Ok(_) => {
                let mut r = CapabilityResult::ok(format!(
                    "ノート {note_id} にリアクション {reaction} しました。"
                ));
                r.data = Some(json!({"noteId": note_id, "reaction": reaction}));
                Ok(r)
            }
            Err(e) => Ok(error_result(format!(
                "ノート {note_id} へのリアクションに失敗しました: {e}"
            ))),
        }
    }
}

define_write_capability!(
    UnreactCapability,
    "misskey_unreact_note",
    "botアカウントが付けたノートのリアクションを解除します。master本人が明示したときだけ使ってください。",
    ["このノートのリアクションを外して"],
    json!({"type": "object", "properties": note_id_args("リアクション解除するノートID"), "required": ["noteId"]}),
    CapabilityRisk::PublicWrite,
    exec_unreact
);

impl UnreactCapability {
    async fn exec_unreact(
        &self,
        _ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let Some(note_id) = optional_note_id(&args, "noteId", &self.deps.server_host) else {
            return Ok(error_result("noteId を指定してください。"));
        };
        match self
            .deps
            .api_post("notes/reactions/delete", &json!({"noteId": note_id}))
            .await
        {
            Ok(_) => {
                let mut r = CapabilityResult::ok(format!(
                    "ノート {note_id} のリアクションを取り消しました。"
                ));
                r.data = Some(json!({"noteId": note_id}));
                Ok(r)
            }
            Err(e) => Ok(error_result(format!(
                "ノート {note_id} のリアクション取り消しに失敗しました: {e}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        create_note_is_t1_grounded, is_t1_grounded, parse_file_ids, reconcile_create_note_outcome,
        reconcile_follow_outcome, reconcile_react_outcome, reconcile_unreact_outcome,
        sanitize_upload_filename, url_filename_stem, ReconcileOutcome,
    };
    use serde_json::json;

    struct Case {
        name: &'static str,
        t1: &'static str,
        capability: &'static str,
        args: serde_json::Value,
        expected: bool,
    }

    #[test]
    fn t1_grounding_table() {
        let cases = vec![
            Case {
                name: "follow acct explicit",
                t1: "@alice@example.com をフォローして",
                capability: "misskey_follow_user",
                args: json!({"username": "alice", "host": "example.com"}),
                expected: true,
            },
            Case {
                name: "follow acct argument explicit",
                t1: "@alice@example.com をフォローして",
                capability: "misskey_follow_user",
                args: json!({"acct": "@alice@example.com"}),
                expected: true,
            },
            Case {
                name: "follow target only without action",
                t1: "@alice@example.com を調べて",
                capability: "misskey_follow_user",
                args: json!({"username": "alice", "host": "example.com"}),
                expected: false,
            },
            Case {
                name: "follow username only requires acct form",
                t1: "alice をフォローして",
                capability: "misskey_follow_user",
                args: json!({"username": "alice"}),
                expected: false,
            },
            Case {
                name: "follow local acct form",
                t1: "@alice をフォローして",
                capability: "misskey_follow_user",
                args: json!({"username": "alice"}),
                expected: true,
            },
            Case {
                name: "follow local target does not match remote acct",
                t1: "@alice@example.com をフォローして",
                capability: "misskey_follow_user",
                args: json!({"username": "alice"}),
                expected: false,
            },
            Case {
                name: "unfollow explicit",
                t1: "@alice@example.com のフォローを解除して",
                capability: "misskey_unfollow_user",
                args: json!({"username": "alice", "host": "example.com"}),
                expected: true,
            },
            Case {
                name: "renote note id from third party context",
                t1: "これをリノートして",
                capability: "misskey_renote_note",
                args: json!({"noteId": "abc123"}),
                expected: false,
            },
            Case {
                name: "renote note id explicit",
                t1: "abc123 をリノートして",
                capability: "misskey_renote_note",
                args: json!({"noteId": "abc123"}),
                expected: true,
            },
            Case {
                name: "renote note url explicit",
                t1: "https://example.com/notes/ABC123 をリノートして",
                capability: "misskey_renote_note",
                args: json!({"noteId": "abc123"}),
                expected: true,
            },
            Case {
                name: "renote note url argument explicit",
                t1: "abc123 をリノートして",
                capability: "misskey_renote_note",
                args: json!({"noteId": "https://example.com/notes/abc123"}),
                expected: true,
            },
            Case {
                name: "unrenote explicit",
                t1: "abc123 のリノートを解除して",
                capability: "misskey_unrenote_note",
                args: json!({"noteId": "abc123"}),
                expected: true,
            },
            Case {
                name: "react with explicit emoji still requires confirmation",
                t1: "abc123 に👍リアクションして",
                capability: "misskey_react_note",
                args: json!({"noteId": "abc123", "reaction": "👍"}),
                expected: false,
            },
            Case {
                name: "reaction is selected outside the direct request",
                t1: "abc123 に👍リアクションして",
                capability: "misskey_react_note",
                args: json!({"noteId": "abc123", "reaction": "👎"}),
                expected: false,
            },
            Case {
                name: "unreact explicit",
                t1: "abc123 のリアクションを消して",
                capability: "misskey_unreact_note",
                args: json!({"noteId": "abc123"}),
                expected: true,
            },
            Case {
                name: "delete explicit",
                t1: "abc123 のノートを削除して",
                capability: "misskey_delete_note",
                args: json!({"noteId": "abc123"}),
                expected: true,
            },
            Case {
                name: "create note generated text not in t1",
                t1: "こんにちは と投稿して",
                capability: "misskey_create_note",
                args: json!({"text": "こんにちは！"}),
                expected: false,
            },
            Case {
                name: "create note with defaults still requires confirmation",
                t1: "こんにちは と投稿して",
                capability: "misskey_create_note",
                args: json!({"text": "こんにちは"}),
                expected: false,
            },
            Case {
                name: "explicit note text does not authorize publication fields",
                t1: "こんにちは と投稿して",
                capability: "misskey_create_note",
                args: json!({
                    "text": "こんにちは", "visibility": "public", "localOnly": true, "cw": "注記"
                }),
                expected: false,
            },
            Case {
                name: "create reply with explicit text still requires confirmation",
                t1: "abc123 に返信して こんにちは",
                capability: "misskey_create_note",
                args: json!({"text": "こんにちは", "replyId": "abc123"}),
                expected: false,
            },
            Case {
                name: "create reply generated text differs",
                t1: "abc123 に返信して こんにちは",
                capability: "misskey_create_note",
                args: json!({"text": "こんにちは、よろしく", "replyId": "abc123"}),
                expected: false,
            },
            Case {
                name: "unknown capability requires confirmation",
                t1: "abc123 を何かして",
                capability: "misskey_unknown_action",
                args: json!({"noteId": "abc123"}),
                expected: false,
            },
            Case {
                name: "upload url explicit in t1",
                t1: "https://example.com/cat.png をアップロードして",
                capability: "misskey_upload_file",
                args: json!({"url": "https://example.com/cat.png"}),
                expected: true,
            },
            Case {
                name: "upload url not in t1 is not grounded",
                t1: "生成した画像をアップロードして",
                capability: "misskey_upload_file",
                args: json!({"url": "https://evil.example/cat.png"}),
                expected: false,
            },
            Case {
                name: "upload mediaId is not t1 grounded",
                t1: "生成した画像を見せて",
                capability: "misskey_upload_file",
                args: json!({"mediaId": "media_1"}),
                expected: false,
            },
        ];
        for case in cases {
            assert_eq!(
                is_t1_grounded(case.t1, case.capability, &case.args),
                case.expected,
                "case: {}",
                case.name
            );
        }
    }

    #[test]
    fn upload_helpers_normalize_names_and_ids() {
        assert_eq!(
            sanitize_upload_filename(None, "media_1", "image/jpeg"),
            "media_1.jpg"
        );
        assert_eq!(
            sanitize_upload_filename(Some("../cat.png"), "media_1", "image/png"),
            "cat.png"
        );
        assert_eq!(
            sanitize_upload_filename(Some("track"), "media_2", "audio/mpeg"),
            "track.mp3"
        );
        assert_eq!(
            url_filename_stem("https://example.com/a/b/video.mp4?x=1"),
            "video"
        );
        assert_eq!(
            parse_file_ids(&json!({"fileIds": ["f1", "f2", "f1"]})).expect("ids"),
            vec!["f1".to_string(), "f2".to_string()]
        );
        assert!(parse_file_ids(&json!({"fileIds": ["../bad"]})).is_err());
        assert!(parse_file_ids(&json!({"fileIds": "f1"})).is_err());
    }

    #[test]
    fn create_note_confirmation_is_skipped_for_master_reply_or_generated_media() {
        let server = "https://misskey.vip";
        assert!(create_note_is_t1_grounded(
            "なんか今の気持ち画像生成して表現",
            &json!({"text": "x", "replyId": "msg1"}),
            "msg1",
            server
        ));
        assert!(create_note_is_t1_grounded(
            "生成した画像をノートに添付して",
            &json!({"text": "x", "fileIds": ["file1"]}),
            "msg1",
            server
        ));
        assert!(create_note_is_t1_grounded(
            "ノートに投稿して",
            &json!({"text": "x"}),
            "msg1",
            server
        ));
        assert!(!create_note_is_t1_grounded(
            "画像を生成して",
            &json!({"text": "x"}),
            "msg1",
            server
        ));
        assert!(!create_note_is_t1_grounded(
            "ノートに投稿して",
            &json!({"text": "x", "replyId": "other"}),
            "msg1",
            server
        ));
        assert!(!create_note_is_t1_grounded(
            "画像を生成して",
            &json!({"text": "x", "fileIds": ["file1"], "replyId": "other"}),
            "msg1",
            server
        ));
        assert!(create_note_is_t1_grounded(
            "https://misskey.vip/notes/other に返信して",
            &json!({"text": "x", "replyId": "other"}),
            "msg1",
            server
        ));
    }

    #[test]
    fn t1_grounding_normalizes_case_and_whitespace() {
        assert!(is_t1_grounded(
            "ABC123 を\n リノートして",
            "misskey_renote_note",
            &json!({"noteId": "abc123"})
        ));
        assert!(is_t1_grounded(
            "  @ALICE@EXAMPLE.COM   をフォローして ",
            "misskey_follow_user",
            &json!({"username": "alice", "host": "example.com"})
        ));
        // 部分文字列一致で別アカウントを許可しない
        assert!(!is_t1_grounded(
            "@bob@example.com をフォローして",
            "misskey_follow_user",
            &json!({"username": "ob", "host": "example.com"})
        ));
        assert!(!is_t1_grounded(
            "@bob@example.com をフォローして",
            "misskey_follow_user",
            &json!({"acct": "bob@example.com.evil"})
        ));
        assert!(!is_t1_grounded(
            "https://example.com/notes/abcdef をフォローして",
            "misskey_follow_user",
            &json!({"userId": "abc"})
        ));
    }

    #[test]
    fn reconcile_follow_outcome_matches_remote_state() {
        let followed = json!({"isFollowing": true});
        let not_followed = json!({"isFollowing": false});
        assert_eq!(
            reconcile_follow_outcome("following/create", &followed),
            ReconcileOutcome::Confirmed
        );
        assert_eq!(
            reconcile_follow_outcome("following/create", &not_followed),
            ReconcileOutcome::Failed
        );
        assert_eq!(
            reconcile_follow_outcome("following/delete", &not_followed),
            ReconcileOutcome::Confirmed
        );
        assert_eq!(
            reconcile_follow_outcome("following/delete", &followed),
            ReconcileOutcome::Failed
        );
        assert_eq!(
            reconcile_follow_outcome("following/create", &json!({})),
            ReconcileOutcome::Unknown
        );
    }

    #[test]
    fn reconcile_reaction_outcome_matches_my_reaction() {
        let note = json!({"id": "n1", "myReaction": "👍"});
        assert_eq!(
            reconcile_react_outcome(&note, Some("👍")),
            ReconcileOutcome::Confirmed
        );
        assert_eq!(
            reconcile_react_outcome(&note, Some("❤️")),
            ReconcileOutcome::Failed
        );
        assert_eq!(
            reconcile_react_outcome(&json!({"id": "n1"}), Some("👍")),
            ReconcileOutcome::Failed
        );
        assert_eq!(
            reconcile_unreact_outcome(&json!({"id": "n1", "myReaction": null})),
            ReconcileOutcome::Confirmed
        );
        assert_eq!(
            reconcile_unreact_outcome(&json!({"id": "n1"})),
            ReconcileOutcome::Confirmed
        );
        assert_eq!(reconcile_unreact_outcome(&note), ReconcileOutcome::Failed);
    }

    #[test]
    fn reconcile_create_note_outcome_matches_recent_bot_notes() {
        let notes = json!([
            {"id": "n1", "text": "other", "renoteId": "r0"},
            {"id": "n2", "text": "hello"}
        ]);
        assert_eq!(
            reconcile_create_note_outcome(&notes, &json!({"text": "hello"})),
            ReconcileOutcome::Confirmed
        );
        assert_eq!(
            reconcile_create_note_outcome(&notes, &json!({"text": "missing"})),
            ReconcileOutcome::Unknown
        );
        let renote = json!([{"id": "n3", "renoteId": "r1"}]);
        assert_eq!(
            reconcile_create_note_outcome(&renote, &json!({"renoteId": "r1"})),
            ReconcileOutcome::Confirmed
        );
        let reply = json!([{"id": "n4", "replyId": "p1"}]);
        assert_eq!(
            reconcile_create_note_outcome(&reply, &json!({"replyId": "p1"})),
            ReconcileOutcome::Confirmed
        );
        let mixed = json!([
            {"id": "n5", "text": "hello", "replyId": "other"},
            {"id": "n6", "text": "different", "replyId": "p1"}
        ]);
        assert_eq!(
            reconcile_create_note_outcome(&mixed, &json!({"text": "hello", "replyId": "p1"})),
            ReconcileOutcome::Unknown
        );
        assert_eq!(
            reconcile_create_note_outcome(&json!({"not": "array"}), &json!({"text": "hello"})),
            ReconcileOutcome::Unknown
        );
        let with_files = json!([
            {"id": "n7", "text": "hello", "files": [{"id": "f1"}, {"id": "f2"}]}
        ]);
        assert_eq!(
            reconcile_create_note_outcome(
                &with_files,
                &json!({"text": "hello", "fileIds": ["f1", "f2"]})
            ),
            ReconcileOutcome::Confirmed
        );
        assert_eq!(
            reconcile_create_note_outcome(
                &with_files,
                &json!({"text": "hello", "fileIds": ["f1", "missing"]})
            ),
            ReconcileOutcome::Unknown
        );
    }
}
