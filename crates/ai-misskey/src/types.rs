//! Misskey API の型定義。必要フィールドのみ serde で定義し未知フィールドは無視。
//! サーバーバージョン差によるフィールド欠落に耐えるよう default を徹底 (設計書 §5.1)。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default, rename = "isCat")]
    pub is_cat: bool,
    #[serde(default)]
    pub birthday: Option<String>,
    #[serde(default, rename = "avatarUrl")]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub cw: Option<String>,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default, rename = "userId")]
    pub user_id: String,
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default, rename = "visibleUserIds")]
    pub visible_user_ids: Vec<String>,
    #[serde(default, rename = "replyId")]
    pub reply_id: Option<String>,
    #[serde(default, rename = "renoteId")]
    pub renote_id: Option<String>,
    #[serde(default, rename = "channelId")]
    pub channel_id: Option<String>,
    #[serde(default, rename = "fileIds")]
    pub file_ids: Vec<String>,
    #[serde(default)]
    pub files: Vec<DriveFile>,
    #[serde(default)]
    pub reply: Option<Box<Note>>,
    #[serde(default)]
    pub renote: Option<Box<Note>>,
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default, rename = "createdAt")]
    pub created_at: Option<String>,
    #[serde(default)]
    pub poll: Option<NotePoll>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DriveFile {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, rename = "type")]
    pub content_type: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    #[serde(default, rename = "fromUser")]
    pub from_user: Option<User>,
    #[serde(default, rename = "fromUserId")]
    pub from_user_id: String,
    #[serde(default, rename = "toUser")]
    pub to_user: Option<User>,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Notification {
    #[serde(default)]
    pub id: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default, rename = "userId")]
    pub user_id: Option<String>,
    #[serde(default)]
    pub note: Option<Note>,
    #[serde(default)]
    pub reaction: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EmojiInfo {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub category: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServerMeta {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default, rename = "maxFileSize")]
    pub max_file_size: Option<u64>,
    #[serde(default, rename = "maxNoteTextLength")]
    pub max_note_text_length: Option<u64>,
}

/// notes/create のパラメータ。既知フィールドは型付き、それ以外は flatten で通す。
#[derive(Debug, Clone, Default, Serialize)]
pub struct CreateNote {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cw: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "localOnly")]
    pub local_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "replyId")]
    pub reply_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "renoteId")]
    pub renote_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "channelId")]
    pub channel_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "fileIds")]
    pub file_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll: Option<CreatePoll>,
    /// 未知フィールドの通過経路 (API 拡張への追従用)
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreatePoll {
    pub choices: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "expiresAt")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "expiredAfter")]
    pub expired_after: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multiple: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NotePoll {
    #[serde(default)]
    pub choices: Vec<PollChoice>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PollChoice {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub votes: i64,
}

/// リアクション文字列の 3 形式 (設計書 §5.1)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reaction {
    /// Unicode 絵文字 (例: 👍)
    Unicode(String),
    /// ローカルカスタム絵文字 → `:name@.:`
    LocalCustom(String),
    /// リモートカスタム絵文字 → `:name@host:`
    RemoteCustom { name: String, host: String },
}

impl Reaction {
    /// API 送信用の文字列表現。
    pub fn to_api_string(&self) -> String {
        match self {
            Reaction::Unicode(e) => e.clone(),
            Reaction::LocalCustom(name) => format!(":{name}@.:"),
            Reaction::RemoteCustom { name, host } => format!(":{name}@{host}:"),
        }
    }

    /// 受信した文字列からパースする。
    pub fn parse(s: &str) -> Reaction {
        if let Some(inner) = s.strip_prefix(':').and_then(|s| s.strip_suffix(':')) {
            match inner.split_once('@') {
                // `:name@host:` — ホスト指定あり (`.` と空はローカル)
                Some((name, host)) => {
                    if host == "." || host.is_empty() {
                        return Reaction::LocalCustom(name.to_string());
                    }
                    return Reaction::RemoteCustom {
                        name: name.to_string(),
                        host: host.to_string(),
                    };
                }
                // `:name:` — ホスト省略はローカルカスタム絵文字
                None => return Reaction::LocalCustom(inner.to_string()),
            }
        }
        Reaction::Unicode(s.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reaction_roundtrip() {
        assert_eq!(Reaction::parse("👍").to_api_string(), "👍");
        assert_eq!(Reaction::parse(":test@.:").to_api_string(), ":test@.:");
        assert_eq!(Reaction::parse(":test:").to_api_string(), ":test@.:");
        assert_eq!(
            Reaction::parse(":test@example.com:").to_api_string(),
            ":test@example.com:"
        );
        assert!(matches!(
            Reaction::parse(":test@.:"),
            Reaction::LocalCustom(_)
        ));
        assert!(matches!(
            Reaction::parse(":test@example.com:"),
            Reaction::RemoteCustom { .. }
        ));
    }

    #[test]
    fn note_tolerates_missing_fields() {
        let note: Note = serde_json::from_str(r#"{"id": "abc"}"#).unwrap();
        assert_eq!(note.id, "abc");
        assert!(note.text.is_none());
    }

    #[test]
    fn create_note_skips_none() {
        let note = CreateNote {
            text: Some("hello".to_string()),
            ..Default::default()
        };
        let json = serde_json::to_value(&note).unwrap();
        assert_eq!(json.get("text").unwrap(), "hello");
        assert!(json.get("cw").is_none());
    }
}
