//! misskey-actions/pending-confirmations.ts の移植。
//! 破壊的操作の確認待ち状態管理 (TTL 5分)。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

pub const MISSKEY_ACTION_CONFIRM_TEXT: &str = "実行";
pub const MISSKEY_ACTION_CANCEL_TEXT: &str = "キャンセル";
pub const MISSKEY_ACTION_CONFIRMATION_TTL_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingItem {
    pub capability_name: String,
    pub args: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone)]
pub struct PendingConfirmation {
    pub user_id: String,
    pub source_message_id: String,
    /// 決定論的な確認文を投稿したノートID
    pub confirmation_note_id: Option<String>,
    pub items: Vec<PendingItem>,
    pub created_at: i64,
    pub expires_at: i64,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub struct PendingConfirmations {
    inner: Mutex<HashMap<String, PendingConfirmation>>,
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
        }
    }

    /// 確認待ちの登録。同一ソースメッセージなら項目を追加 (TS parity)
    pub async fn set(
        &self,
        user_id: &str,
        source_message_id: &str,
        capability_name: &str,
        args: serde_json::Map<String, serde_json::Value>,
    ) -> PendingConfirmation {
        let now = now_ms();
        let item = PendingItem {
            capability_name: capability_name.to_string(),
            args,
        };
        let mut map = self.inner.lock().unwrap();
        // 期限切れ掃除
        if map
            .get(user_id)
            .map(|p| now >= p.expires_at)
            .unwrap_or(false)
        {
            map.remove(user_id);
        }
        if let Some(existing) = map.get_mut(user_id) {
            if existing.source_message_id == source_message_id {
                existing.items.push(item);
                existing.expires_at = now + MISSKEY_ACTION_CONFIRMATION_TTL_MS;
                return existing.clone();
            }
        }
        let pending = PendingConfirmation {
            user_id: user_id.to_string(),
            source_message_id: source_message_id.to_string(),
            confirmation_note_id: None,
            items: vec![item],
            created_at: now,
            expires_at: now + MISSKEY_ACTION_CONFIRMATION_TTL_MS,
        };
        map.insert(user_id.to_string(), pending.clone());
        pending
    }

    pub async fn bind_confirmation_note(
        &self,
        user_id: &str,
        source_message_id: &str,
        note_id: &str,
    ) {
        let mut map = self.inner.lock().unwrap();
        if let Some(pending) = map.get_mut(user_id) {
            if pending.source_message_id == source_message_id {
                pending.confirmation_note_id = Some(note_id.to_string());
            }
        }
    }

    /// 確認待ちの取得 (TS getPending parity)
    pub async fn get_pending(&self, user_id: &str) -> Option<PendingConfirmation> {
        let now = now_ms();
        let mut map = self.inner.lock().unwrap();
        if map
            .get(user_id)
            .map(|p| now >= p.expires_at)
            .unwrap_or(false)
        {
            map.remove(user_id);
        }
        map.get(user_id).cloned()
    }

    /// 「実行」/「キャンセル」の消費 (TS consume parity)
    pub async fn consume(
        &self,
        user_id: &str,
        confirmation_text: &str,
        confirmation_note_id: Option<&str>,
        require_confirmation_note: bool,
    ) -> Option<(bool, PendingConfirmation)> {
        let now = now_ms();
        let mut map = self.inner.lock().unwrap();
        if map
            .get(user_id)
            .map(|p| now >= p.expires_at)
            .unwrap_or(false)
        {
            map.remove(user_id);
        }
        let pending = map.get(user_id)?.clone();

        let normalized = confirmation_text.trim();
        if normalized != MISSKEY_ACTION_CONFIRM_TEXT && normalized != MISSKEY_ACTION_CANCEL_TEXT {
            return None;
        }
        if require_confirmation_note
            && (pending.confirmation_note_id.is_none()
                || confirmation_note_id != pending.confirmation_note_id.as_deref())
        {
            return None;
        }
        map.remove(user_id);
        Some((normalized == MISSKEY_ACTION_CONFIRM_TEXT, pending))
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

/// 確認項目のフォーマット (TS formatConfirmationItem parity)
pub fn format_confirmation_item(item: &PendingItem) -> String {
    let args = &item.args;
    match item.capability_name.as_str() {
        "misskey_follow_user" => format!("ユーザー {} をフォロー", user_target_label(args)),
        "misskey_unfollow_user" => format!("ユーザー {} のフォローを解除", user_target_label(args)),
        "misskey_create_note" => {
            let mut details = vec![format!(
                "本文: {}",
                display_value(
                    &args.get("text").cloned().unwrap_or(serde_json::json!("")),
                    700
                )
            )];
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
            if args
                .get("localOnly")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                details.push("ローカルのみ".to_string());
            }
            format!("ノートを作成（{}）", details.join("、"))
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
    let mut lines = vec!["以下のMisskey操作はまだ実行されていません。".to_string()];
    for (i, item) in pending.items.iter().enumerate() {
        lines.push(format!("{}. {}", i + 1, format_confirmation_item(item)));
    }
    lines.push(format!(
        "実行する場合は「{}」、止める場合は「{}」とだけ返信してください。（5分以内）",
        MISSKEY_ACTION_CONFIRM_TEXT, MISSKEY_ACTION_CANCEL_TEXT
    ));
    lines.join("\n")
}
