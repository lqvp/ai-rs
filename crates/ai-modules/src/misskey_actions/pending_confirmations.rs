//! misskey-actions/pending-confirmations.ts の移植。
//! 破壊的操作の確認待ち状態管理 (TTL 5分)。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const MISSKEY_ACTION_CONFIRM_TEXT: &str = "実行";
pub const MISSKEY_ACTION_CANCEL_TEXT: &str = "キャンセル";
/// 確認応答の言い換えを受理する。日本語の定型句に加えて、master が
/// 自然に使う英語の approve / ok なども同じ操作として扱う。
pub fn parse_confirmation_decision(text: &str) -> Option<bool> {
    match text.trim().to_lowercase().as_str() {
        "実行" | "approve" | "ok" | "okay" | "yes" | "はい" | "承認" => Some(true),
        "キャンセル" | "cancel" | "no" | "いいえ" | "やめて" => Some(false),
        _ => None,
    }
}
pub const MISSKEY_ACTION_CONFIRMATION_TTL_MS: i64 = 5 * 60 * 1000;
/// 確認文ノートの最大文字数 (Misskey のノート上限)。
pub const MAX_CONFIRMATION_NOTE_CHARS: usize = 3000;
/// ノート本文を確認文に表示する上限。超える場合は digest と文字数で実行内容を特定する。
const NOTE_BODY_DISPLAY_LIMIT: usize = 1800;
const NOTE_BODY_MIN_DISPLAY_LIMIT: usize = 120;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingItem {
    pub capability_name: String,
    pub args: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingConfirmation {
    pub user_id: String,
    pub source_message_id: String,
    /// 確認待ちを登録したメッセージがチャット経由だったか。
    #[serde(default)]
    pub source_is_chat: bool,
    /// 決定論的な確認文を投稿したノートID
    pub confirmation_note_id: Option<String>,
    pub items: Vec<PendingItem>,
    pub created_at: i64,
    pub expires_at: i64,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn write_pending_atomic(path: &Path, state: &PersistedConfirmations) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let body = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}

pub struct PendingConfirmations {
    inner: Mutex<HashMap<String, PendingConfirmation>>,
    path: Option<PathBuf>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedConfirmations {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    pending: HashMap<String, PendingConfirmation>,
}

impl Default for PendingConfirmations {
    fn default() -> Self {
        Self::new()
    }
}

impl PendingConfirmations {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            path: None,
        }
    }

    /// 状態ファイルから復元し、変更のたびに JSON へ原子的に永続化する。
    pub fn with_path(path: PathBuf) -> Self {
        let pending = match std::fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<PersistedConfirmations>(&raw) {
                Ok(state) => state.pending,
                Err(e) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "pending confirmations file is corrupted; starting empty"
                    );
                    HashMap::new()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "failed to read pending confirmations file; starting empty"
                );
                HashMap::new()
            }
        };
        Self {
            inner: Mutex::new(pending),
            path: Some(path),
        }
    }

    fn persist_locked(&self, map: &HashMap<String, PendingConfirmation>) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        let state = PersistedConfirmations {
            version: 1,
            pending: map.clone(),
        };
        if let Err(e) = write_pending_atomic(path, &state) {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "failed to persist pending confirmations"
            );
        }
    }

    /// 確認待ちの登録。同一ソースメッセージなら項目を追加 (TS parity)。
    /// 別ソースメッセージの操作が既にある場合は上書きせず、既存 pending を Err で返す。
    pub async fn set(
        &self,
        user_id: &str,
        source_message_id: &str,
        source_is_chat: bool,
        capability_name: &str,
        args: serde_json::Map<String, serde_json::Value>,
    ) -> Result<PendingConfirmation, PendingConfirmation> {
        let now = now_ms();
        let item = PendingItem {
            capability_name: capability_name.to_string(),
            args,
        };
        let mut map = self.inner.lock().unwrap();
        // 期限切れ掃除
        if map.get(user_id).is_some_and(|p| now >= p.expires_at) {
            map.remove(user_id);
            self.persist_locked(&map);
        }
        if let Some(existing) = map.get_mut(user_id) {
            if existing.source_message_id == source_message_id {
                existing.items.push(item);
                existing.expires_at = now + MISSKEY_ACTION_CONFIRMATION_TTL_MS;
                let result = existing.clone();
                self.persist_locked(&map);
                return Ok(result);
            }
            return Err(existing.clone());
        }
        let pending = PendingConfirmation {
            user_id: user_id.to_string(),
            source_message_id: source_message_id.to_string(),
            source_is_chat,
            confirmation_note_id: None,
            items: vec![item],
            created_at: now,
            expires_at: now + MISSKEY_ACTION_CONFIRMATION_TTL_MS,
        };
        map.insert(user_id.to_string(), pending.clone());
        self.persist_locked(&map);
        Ok(pending)
    }

    pub async fn bind_confirmation_note(
        &self,
        user_id: &str,
        source_message_id: &str,
        note_id: &str,
    ) {
        let mut map = self.inner.lock().unwrap();
        let mut changed = false;
        if let Some(pending) = map.get_mut(user_id) {
            if pending.source_message_id == source_message_id {
                pending.confirmation_note_id = Some(note_id.to_string());
                changed = true;
            }
        }
        if changed {
            self.persist_locked(&map);
        }
    }

    /// 確認待ちの取得 (TS getPending parity)
    pub async fn get_pending(&self, user_id: &str) -> Option<PendingConfirmation> {
        let now = now_ms();
        let mut map = self.inner.lock().unwrap();
        if map.get(user_id).is_some_and(|p| now >= p.expires_at) {
            map.remove(user_id);
            self.persist_locked(&map);
        }
        map.get(user_id).cloned()
    }

    /// 生成中断時に、確認ノートへ未紐付けの pending を破棄する。
    /// 確認ノートを投稿できないまま残ると、別ソースの登録も拒否され続けるため。
    pub async fn remove_unbound_for_source(&self, user_id: &str, source_message_id: &str) -> bool {
        let mut map = self.inner.lock().unwrap();
        let should_remove = map.get(user_id).is_some_and(|pending| {
            pending.source_message_id == source_message_id && pending.confirmation_note_id.is_none()
        });
        if should_remove {
            map.remove(user_id);
            self.persist_locked(&map);
        }
        should_remove
    }

    /// 「実行」/「キャンセル」の消費 (TS consume parity)
    /// 登録元のメッセージ種別と確認文ノートへの返信を必ず一致させる。
    /// 未バインドの pending は安全側に倒して消費しない。
    pub async fn consume(
        &self,
        user_id: &str,
        confirmation_text: &str,
        confirmation_note_id: Option<&str>,
        require_confirmation_note: bool,
        source_is_chat: bool,
    ) -> Option<(bool, PendingConfirmation)> {
        let _ = require_confirmation_note;
        let now = now_ms();
        let mut map = self.inner.lock().unwrap();
        if map.get(user_id).is_some_and(|p| now >= p.expires_at) {
            map.remove(user_id);
            self.persist_locked(&map);
        }
        let pending = map.get(user_id)?.clone();

        let confirmed = parse_confirmation_decision(confirmation_text)?;
        if pending.source_is_chat != source_is_chat {
            return None;
        }
        let expected_note_id = pending.confirmation_note_id.as_deref()?;
        if confirmation_note_id != Some(expected_note_id) {
            return None;
        }
        map.remove(user_id);
        self.persist_locked(&map);
        Some((confirmed, pending))
    }

    pub async fn get(&self, user_id: &str) -> Option<PendingConfirmation> {
        let now = now_ms();
        let map = self.inner.lock().unwrap();
        map.get(user_id).filter(|p| now < p.expires_at).cloned()
    }
}

/// @ を全角に置き換えてメンション展開を防ぐ (TS displayValue parity)
pub fn display_value(value: &serde_json::Value, max_length: usize) -> String {
    let raw = match value {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let normalized = raw
        .replace('@', "＠")
        .replace("\r\n", "⏎")
        .replace('\n', "⏎")
        .trim()
        .to_string();
    if normalized.chars().count() > max_length {
        let truncated: String = normalized.chars().take(max_length).collect();
        format!("{truncated}…")
    } else {
        normalized
    }
}

fn user_target_label(args: &serde_json::Map<String, serde_json::Value>) -> String {
    if let Some(id) = args.get("userId").and_then(|v| v.as_str()) {
        if !id.trim().is_empty() {
            return display_value(&serde_json::json!(id), 160);
        }
    }
    let username = args
        .get("username")
        .and_then(|v| v.as_str())
        .unwrap_or("未指定ユーザー");
    let host = args.get("host").and_then(|v| v.as_str());
    let label = match host {
        Some(h) => format!("{username}@{h}"),
        None => username.to_string(),
    };
    display_value(&serde_json::json!(label), 160)
}

fn note_id_label(args: &serde_json::Map<String, serde_json::Value>) -> String {
    display_value(
        &args
            .get("noteId")
            .cloned()
            .unwrap_or(serde_json::json!("未指定ノート")),
        160,
    )
}

/// 実行本文から計算する短い SHA-256 digest (先頭16hex)。
/// 表示用に @ を全角化する前の生テキストを対象にする。
fn content_digest(raw: &str) -> String {
    sha256_hex_prefix16(raw)
}

#[allow(
    clippy::chunks_exact_to_as_chunks,
    clippy::format_collect,
    clippy::many_single_char_names,
    clippy::needless_range_loop,
    clippy::unreadable_literal
)]
pub(crate) fn sha256_hex(input: &str) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = input.as_bytes().to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.chunks_exact(64) {
        let mut w = [0_u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        let mut f = state[5];
        let mut g = state[6];
        let mut h = state[7];
        for (i, k) in K.iter().enumerate() {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(*k)
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    state.iter().map(|v| format!("{v:08x}")).collect()
}

fn sha256_hex_prefix16(input: &str) -> String {
    sha256_hex(input)[..16].to_string()
}

/// ノート本文の表示。上限以内なら全文、超える場合は先頭 + 全文字数 + 生本文の digest。
fn format_note_body(raw: &str, limit: usize) -> String {
    let total = raw.chars().count();
    if total <= limit {
        return display_value(&serde_json::json!(raw), limit);
    }
    let normalized = display_value(&serde_json::json!(raw), total);
    let head: String = normalized.chars().take(limit).collect();
    format!(
        "{head}…（全{total}文字, 本文digest: {}）",
        content_digest(raw)
    )
}

/// 確認項目のフォーマット (TS formatConfirmationItem parity)
pub fn format_confirmation_item(item: &PendingItem) -> String {
    format_confirmation_item_with_limit(item, NOTE_BODY_DISPLAY_LIMIT)
}

fn format_confirmation_item_with_limit(item: &PendingItem, body_limit: usize) -> String {
    let args = &item.args;
    match item.capability_name.as_str() {
        "misskey_follow_user" => format!("ユーザー {} をフォロー", user_target_label(args)),
        "misskey_unfollow_user" => format!("ユーザー {} のフォローを解除", user_target_label(args)),
        "misskey_create_note" => {
            let raw_text = match args.get("text") {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            let mut details = vec![format!("本文: {}", format_note_body(&raw_text, body_limit))];
            if let Some(v) = args.get("visibility").and_then(|v| v.as_str()) {
                details.push(format!(
                    "公開範囲: {}",
                    display_value(&serde_json::json!(v), 30)
                ));
            }
            if let Some(cw) = args.get("cw").and_then(|v| v.as_str()) {
                details.push(format!("CW: {}", display_value(&serde_json::json!(cw), 80)));
            }
            if let Some(rid) = args.get("replyId").and_then(|v| v.as_str()) {
                details.push(format!(
                    "返信先: {}",
                    display_value(&serde_json::json!(rid), 80)
                ));
            }
            if let Some(rnid) = args.get("renoteId").and_then(|v| v.as_str()) {
                details.push(format!(
                    "引用先: {}",
                    display_value(&serde_json::json!(rnid), 80)
                ));
            }
            if let Some(files) = args.get("fileIds").and_then(|v| v.as_array()) {
                let ids: Vec<&str> = files
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .collect();
                if !ids.is_empty() {
                    details.push(format!(
                        "添付: {}",
                        display_value(&serde_json::json!(ids.join(", ")), 160)
                    ));
                }
            }
            if args
                .get("localOnly")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                details.push("ローカルのみ".to_string());
            }
            format!("ノートを作成（{}）", details.join("、"))
        }
        "misskey_upload_file" => {
            let mut details = Vec::new();
            if let Some(media_id) = args.get("mediaId").and_then(|v| v.as_str()) {
                details.push(format!(
                    "mediaId: {}",
                    display_value(&serde_json::json!(media_id), 80)
                ));
            }
            if let Some(url) = args.get("url").and_then(|v| v.as_str()) {
                details.push(format!(
                    "URL: {}",
                    display_value(&serde_json::json!(url), 160)
                ));
            }
            if let Some(name) = args.get("name").and_then(|v| v.as_str()) {
                details.push(format!(
                    "名前: {}",
                    display_value(&serde_json::json!(name), 80)
                ));
            }
            if details.is_empty() {
                "ファイルをアップロード".to_string()
            } else {
                format!("ファイルをアップロード（{}）", details.join("、"))
            }
        }
        "misskey_delete_note" => format!("ノート {} を削除", note_id_label(args)),
        "misskey_renote_note" => format!("ノート {} をリノート", note_id_label(args)),
        "misskey_unrenote_note" => format!("ノート {} のリノートを解除", note_id_label(args)),
        "misskey_react_note" => format!(
            "ノート {} にリアクション {}",
            note_id_label(args),
            display_value(
                &args
                    .get("reaction")
                    .cloned()
                    .unwrap_or(serde_json::json!("")),
                60
            )
        ),
        "misskey_unreact_note" => format!("ノート {} のリアクションを解除", note_id_label(args)),
        other => format!("{other} を実行"),
    }
}

/// 確認文全体のフォーマット (TS formatPendingMisskeyActionConfirmation parity)
pub fn format_pending_confirmation(pending: &PendingConfirmation) -> String {
    // TS formatPendingMisskeyActionConfirmation parity — verbatim
    let build = |body_limit: usize| {
        let mut lines = vec!["以下のMisskey操作はまだ実行されていません。".to_string()];
        for (i, item) in pending.items.iter().enumerate() {
            lines.push(format!(
                "{}. {}",
                i + 1,
                format_confirmation_item_with_limit(item, body_limit)
            ));
        }
        lines.push(format!(
            "実行する場合は「{MISSKEY_ACTION_CONFIRM_TEXT}」、止める場合は「{MISSKEY_ACTION_CANCEL_TEXT}」とだけ返信してください。（5分以内）"
        ));
        lines.join("\n")
    };
    let mut limit = NOTE_BODY_DISPLAY_LIMIT;
    let mut text = build(limit);
    while text.chars().count() > MAX_CONFIRMATION_NOTE_CHARS && limit > NOTE_BODY_MIN_DISPLAY_LIMIT
    {
        limit = (limit / 2).max(NOTE_BODY_MIN_DISPLAY_LIMIT);
        text = build(limit);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "ai-rs-pending-confirmations-{}-{label}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn create_note_args(text: &str) -> serde_json::Map<String, serde_json::Value> {
        let mut args = serde_json::Map::new();
        args.insert("text".to_string(), serde_json::json!(text));
        args
    }

    #[test]
    fn parse_confirmation_decision_accepts_synonyms() {
        for text in [
            "実行", "approve", "Approve", "OK", "okay", "yes", "はい", "承認",
        ] {
            assert_eq!(parse_confirmation_decision(text), Some(true), "{text}");
        }
        for text in ["キャンセル", "cancel", "CANCEL", "no", "いいえ", "やめて"] {
            assert_eq!(parse_confirmation_decision(text), Some(false), "{text}");
        }
        assert_eq!(parse_confirmation_decision("approve please"), None);
    }

    async fn store_with_pending(source_is_chat: bool, bind_note: bool) -> PendingConfirmations {
        let store = PendingConfirmations::new();
        store
            .set(
                "u1",
                "m1",
                source_is_chat,
                "misskey_create_note",
                create_note_args("hello"),
            )
            .await
            .unwrap();
        if bind_note {
            store.bind_confirmation_note("u1", "m1", "note-1").await;
        }
        store
    }

    #[tokio::test]
    async fn remove_unbound_for_source_removes_only_unbound_matching_source() {
        let store = store_with_pending(false, false).await;
        assert!(store.remove_unbound_for_source("u1", "m1").await);
        assert!(store.get("u1").await.is_none());

        let bound = store_with_pending(false, true).await;
        assert!(!bound.remove_unbound_for_source("u1", "m1").await);
        assert!(bound.get("u1").await.is_some());

        let other_source = store_with_pending(false, false).await;
        assert!(!other_source.remove_unbound_for_source("u1", "m2").await);
        assert!(other_source.get("u1").await.is_some());
    }

    #[test]
    fn sha256_prefix_matches_known_vector() {
        assert_eq!(sha256_hex_prefix16("abc"), "ba7816bf8f01cfea");
    }

    #[tokio::test]
    async fn set_appends_items_for_same_source() {
        let store = PendingConfirmations::new();
        let first = store
            .set("u1", "m1", false, "cap_a", create_note_args("a"))
            .await
            .unwrap();
        assert_eq!(first.items.len(), 1);
        assert!(!first.source_is_chat);

        let second = store
            .set("u1", "m1", false, "cap_b", create_note_args("b"))
            .await
            .unwrap();
        assert_eq!(second.items.len(), 2);
        assert_eq!(second.items[1].capability_name, "cap_b");
        assert!(second.expires_at >= first.expires_at);
    }

    #[tokio::test]
    async fn set_rejects_different_source_without_overwriting() {
        let store = PendingConfirmations::new();
        store
            .set("u1", "m1", false, "cap_a", create_note_args("a"))
            .await
            .unwrap();

        let existing = store
            .set("u1", "m2", true, "cap_b", create_note_args("b"))
            .await
            .unwrap_err();
        assert_eq!(existing.source_message_id, "m1");
        assert_eq!(existing.items.len(), 1);

        let current = store.get_pending("u1").await.unwrap();
        assert_eq!(current.source_message_id, "m1");
        assert_eq!(current.items.len(), 1);
        assert_eq!(current.items[0].capability_name, "cap_a");
    }

    #[tokio::test]
    async fn expired_pending_is_cleaned_and_replaced() {
        let store = PendingConfirmations::new();
        store
            .set("u1", "m1", false, "cap_a", create_note_args("a"))
            .await
            .unwrap();
        {
            let mut map = store.inner.lock().unwrap();
            map.get_mut("u1").unwrap().expires_at = 0;
        }
        assert!(store.get("u1").await.is_none());

        let next = store
            .set("u1", "m2", false, "cap_b", create_note_args("b"))
            .await
            .unwrap();
        assert_eq!(next.source_message_id, "m2");
        assert_eq!(next.items.len(), 1);
    }

    #[test]
    fn format_confirmation_item_shows_full_short_body() {
        let item = PendingItem {
            capability_name: "misskey_create_note".to_string(),
            args: create_note_args("hello @user\nline2"),
        };
        let formatted = format_confirmation_item(&item);
        assert!(formatted.contains("本文: hello ＠user⏎line2"));
    }

    #[test]
    fn format_confirmation_item_shows_upload_target_and_file_ids() {
        let upload = PendingItem {
            capability_name: "misskey_upload_file".to_string(),
            args: serde_json::json!({
                "url": "https://example.com/cat.png",
                "name": "cat.png",
            })
            .as_object()
            .unwrap()
            .clone(),
        };
        let formatted = format_confirmation_item(&upload);
        assert!(formatted.contains("URL: https://example.com/cat.png"));
        assert!(formatted.contains("名前: cat.png"));

        let mut args = create_note_args("hello");
        args.insert(
            "fileIds".to_string(),
            serde_json::json!(["file_1", "file_2"]),
        );
        let note = PendingItem {
            capability_name: "misskey_create_note".to_string(),
            args,
        };
        let formatted = format_confirmation_item(&note);
        assert!(formatted.contains("添付: file_1, file_2"));
    }

    #[test]
    fn format_pending_confirmation_identifies_long_body() {
        let body = format!("{}@{}", "あ".repeat(1700), "い".repeat(1299));
        assert_eq!(body.chars().count(), 3000);
        let pending = PendingConfirmation {
            user_id: "u1".to_string(),
            source_message_id: "m1".to_string(),
            source_is_chat: false,
            confirmation_note_id: None,
            items: vec![PendingItem {
                capability_name: "misskey_create_note".to_string(),
                args: create_note_args(&body),
            }],
            created_at: 0,
            expires_at: 0,
        };
        let text = format_pending_confirmation(&pending);
        assert!(text.chars().count() <= MAX_CONFIRMATION_NOTE_CHARS);
        assert!(text.contains("全3000文字"));
        assert!(text.contains(&format!("本文digest: {}", content_digest(&body))));
        // digest は @ 全角化前の生本文から計算される
        let normalized = body.replace('@', "＠");
        assert!(!text.contains(&content_digest(&normalized)));
        let head: String = normalized.chars().take(NOTE_BODY_DISPLAY_LIMIT).collect();
        assert!(text.contains(&head));
    }

    #[test]
    fn format_pending_confirmation_stays_within_note_limit_for_multiple_items() {
        let long = "あ".repeat(3000);
        let pending = PendingConfirmation {
            user_id: "u1".to_string(),
            source_message_id: "m1".to_string(),
            source_is_chat: false,
            confirmation_note_id: None,
            items: vec![
                PendingItem {
                    capability_name: "misskey_create_note".to_string(),
                    args: create_note_args(&long),
                },
                PendingItem {
                    capability_name: "misskey_create_note".to_string(),
                    args: create_note_args(&long),
                },
            ],
            created_at: 0,
            expires_at: 0,
        };
        let text = format_pending_confirmation(&pending);
        assert!(text.chars().count() <= MAX_CONFIRMATION_NOTE_CHARS);
        assert_eq!(text.matches("本文digest:").count(), 2);
    }

    #[tokio::test]
    async fn consume_requires_matching_note_id_even_in_chat() {
        let store = store_with_pending(true, true).await;
        assert!(store
            .consume("u1", "実行", Some("other-note"), false, true)
            .await
            .is_none());
        assert!(store.get("u1").await.is_some());

        let (confirmed, pending) = store
            .consume("u1", "実行", Some("note-1"), false, true)
            .await
            .unwrap();
        assert!(confirmed);
        assert_eq!(pending.source_message_id, "m1");
        assert!(store.get("u1").await.is_none());
    }

    #[tokio::test]
    async fn consume_rejects_source_kind_mismatch() {
        let store = store_with_pending(true, true).await;
        assert!(store
            .consume("u1", "実行", Some("note-1"), false, false)
            .await
            .is_none());
        assert!(store.get("u1").await.is_some());
    }

    #[tokio::test]
    async fn consume_accepts_approve_synonym() {
        let store = store_with_pending(true, true).await;
        let (confirmed, _) = store
            .consume("u1", "approve", Some("note-1"), false, true)
            .await
            .unwrap();
        assert!(confirmed);
        assert!(store.get("u1").await.is_none());
    }

    #[tokio::test]
    async fn consume_rejects_unbound_pending() {
        let store = store_with_pending(false, false).await;
        assert!(store
            .consume("u1", "実行", Some("note-1"), false, false)
            .await
            .is_none());
        assert!(store
            .consume("u1", "実行", Some("m1"), false, false)
            .await
            .is_none());
        assert!(store.get("u1").await.is_some());
    }

    #[tokio::test]
    async fn consume_rejects_missing_reply_id() {
        let store = store_with_pending(false, true).await;
        assert!(store
            .consume("u1", "実行", None, false, false)
            .await
            .is_none());
        assert!(store.get("u1").await.is_some());
    }

    #[tokio::test]
    async fn cancel_succeeds_with_matching_binding() {
        let store = store_with_pending(false, true).await;
        let (confirmed, pending) = store
            .consume("u1", "キャンセル", Some("note-1"), true, false)
            .await
            .unwrap();
        assert!(!confirmed);
        assert_eq!(pending.items.len(), 1);
        assert!(store.get("u1").await.is_none());
    }

    #[tokio::test]
    async fn pending_and_note_binding_persist_across_restart() {
        let dir = TempDir::new("persist");
        let path = dir.path().join("aichat-pending-confirmations.json");
        {
            let store = PendingConfirmations::with_path(path.clone());
            store
                .set(
                    "u1",
                    "m1",
                    true,
                    "misskey_create_note",
                    create_note_args("hello"),
                )
                .await
                .unwrap();
            store.bind_confirmation_note("u1", "m1", "note-1").await;
        }

        let restored = PendingConfirmations::with_path(path);
        let pending = restored.get_pending("u1").await.unwrap();
        assert_eq!(pending.source_message_id, "m1");
        assert!(pending.source_is_chat);
        assert_eq!(pending.confirmation_note_id.as_deref(), Some("note-1"));
        assert_eq!(pending.items.len(), 1);
        assert_eq!(pending.items[0].capability_name, "misskey_create_note");
        assert_eq!(
            pending.items[0].args.get("text"),
            Some(&serde_json::json!("hello"))
        );
    }
}
