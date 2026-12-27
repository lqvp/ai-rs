//! history-repository.ts の移植。会話セッション履歴の永続化。
//! TS 版は loki + postId インデックスだが、Rust 版は `JsonFileStore<Vec>` に
//! 全件保持しインメモリインデックスを参照時に再構築する
//! (セッション数は数百規模で十分高速)。

use super::json_file_store::JsonFileStore;
use super::types::{ChatHistoryItem, TimelineContext};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

pub const TIMEOUT_TIME_MS: i64 = 1000 * 60 * 30;

/// 履歴ファイルの無制限成長を防ぐ保持上限 (ST-03)。
/// セッション分岐で残るレコードが蓄積し続けるため、期限切れを掃除したうえで
/// 総数をキャップする。会話継続中のものは expires_at が未来なので残る
const MAX_HISTORY_RECORDS: usize = 2000;

fn prune_histories(histories: &mut Vec<AiChatHist>, now: i64) {
    histories.retain(|h| {
        let expires_at = h.expires_at.unwrap_or(h.created_at + TIMEOUT_TIME_MS);
        now < expires_at
    });
    if histories.len() > MAX_HISTORY_RECORDS {
        // created_at の古い順に落とす
        histories.sort_by_key(|h| h.created_at);
        let excess = histories.len() - MAX_HISTORY_RECORDS;
        histories.drain(..excess);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReplyHistoryAudience {
    Public,
    Home,
    Specified(Vec<String>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiChatHist {
    #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(rename = "postId")]
    pub post_id: String,
    #[serde(rename = "latestPostId", skip_serializing_if = "Option::is_none")]
    pub latest_post_id: Option<String>,
    #[serde(rename = "postIds", skip_serializing_if = "Option::is_none")]
    pub post_ids: Option<Vec<String>>,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    #[serde(rename = "updatedAt", skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
    #[serde(rename = "expiresAt", skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    pub r#type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<ChatHistoryItem>>,
    /// 履歴 trimming で失われた分も含む累積履歴件数
    #[serde(rename = "historyEntryCount", skip_serializing_if = "Option::is_none")]
    pub history_entry_count: Option<usize>,
    /// 各返信ノート投稿時点の履歴スナップショット (古いターンへの分岐用)
    #[serde(rename = "historySnapshots", skip_serializing_if = "Option::is_none")]
    pub history_snapshots: Option<HashMap<String, Vec<ChatHistoryItem>>>,
    #[serde(rename = "friendName", skip_serializing_if = "Option::is_none")]
    pub friend_name: Option<String>,
    #[serde(rename = "originalNoteId", skip_serializing_if = "Option::is_none")]
    pub original_note_id: Option<String>,
    #[serde(rename = "fromMention")]
    pub from_mention: bool,
    #[serde(rename = "isFallbackMention", skip_serializing_if = "Option::is_none")]
    pub is_fallback_mention: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grounding: Option<bool>,
    #[serde(rename = "youtubeUrls", skip_serializing_if = "Option::is_none")]
    pub youtube_urls: Option<Vec<String>>,
    #[serde(rename = "isChat", skip_serializing_if = "Option::is_none")]
    pub is_chat: Option<bool>,
    /// このセッションに混入した最も限定されたノート公開範囲
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    #[serde(
        rename = "replyHistoryAudience",
        skip_serializing_if = "Option::is_none"
    )]
    pub reply_history_audience: Option<ReplyHistoryAudience>,
    #[serde(rename = "chatUserId", skip_serializing_if = "Option::is_none")]
    pub chat_user_id: Option<String>,
    #[serde(rename = "ownerUserId", skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
    #[serde(rename = "ownerAcct", skip_serializing_if = "Option::is_none")]
    pub owner_acct: Option<String>,
    /// bot起点セッションでオーナーの本文返信を観測済みか
    #[serde(rename = "ownerResponded", skip_serializing_if = "Option::is_none")]
    pub owner_responded: Option<bool>,
    #[serde(rename = "followUpUsed", skip_serializing_if = "Option::is_none")]
    pub follow_up_used: Option<bool>,
    #[serde(rename = "timelineContext", skip_serializing_if = "Option::is_none")]
    pub timeline_context: Option<TimelineContext>,
}

fn create_default_histories() -> Vec<AiChatHist> {
    Vec::new()
}

fn normalize_histories(raw: serde_json::Value) -> Vec<AiChatHist> {
    serde_json::from_value(raw).unwrap_or_default()
}

/// セッション履歴のリポジトリ (TS ChatHistoryRepository parity)。
/// postIds (スライディングウィンドウ) も含めて検索できる
#[derive(Clone)]
pub struct ChatHistoryRepository {
    store: Arc<JsonFileStore<Vec<AiChatHist>>>,
}

impl ChatHistoryRepository {
    pub fn new(file_path: PathBuf) -> Self {
        Self {
            store: Arc::new(JsonFileStore::new(
                file_path,
                create_default_histories,
                normalize_histories,
                false,
            )),
        }
    }

    pub async fn all(&self) -> Vec<AiChatHist> {
        self.store.load().await.unwrap_or_default()
    }

    pub async fn find_by_session_id(&self, session_id: &str) -> Option<AiChatHist> {
        self.all()
            .await
            .into_iter()
            .find(|h| h.session_id.as_deref() == Some(session_id))
    }

    /// ノートIDで引く (最新投稿またはスライディングウィンドウ内 — TS parity)
    pub async fn find_by_post_id(&self, post_id: &str) -> Option<AiChatHist> {
        let all = self.all().await;
        if let Some(direct) = all.iter().find(|h| h.post_id == post_id) {
            return Some(direct.clone());
        }
        all.into_iter().find(|h| {
            h.latest_post_id.as_deref() == Some(post_id)
                || h.post_ids
                    .as_ref()
                    .is_some_and(|ids| ids.contains(&post_id.to_string()))
        })
    }

    pub async fn find_any_by_post_ids(&self, post_ids: &[String]) -> Option<AiChatHist> {
        for post_id in post_ids {
            if let Some(found) = self.find_by_post_id(post_id).await {
                return Some(found);
            }
        }
        None
    }

    pub async fn find_by_original_note_id(&self, note_id: &str) -> Option<AiChatHist> {
        self.all()
            .await
            .into_iter()
            .find(|h| h.original_note_id.as_deref() == Some(note_id))
    }

    /// チャットの継続中の会話を引く (TS parity)
    pub async fn find_chat(&self, chat_user_id: &str) -> Option<AiChatHist> {
        self.all()
            .await
            .into_iter()
            .find(|h| h.is_chat == Some(true) && h.chat_user_id.as_deref() == Some(chat_user_id))
    }

    pub async fn find_expired(&self, now: i64) -> Vec<AiChatHist> {
        self.all()
            .await
            .into_iter()
            .filter(|h| {
                let expires_at = h.expires_at.unwrap_or(h.created_at + TIMEOUT_TIME_MS);
                now >= expires_at
            })
            .collect()
    }

    pub async fn insert(&self, record: AiChatHist) {
        let now = chrono::Utc::now().timestamp_millis();
        let _ = self
            .store
            .update(|histories| {
                histories.push(record.clone());
                prune_histories(histories, now);
                ((), true)
            })
            .await;
    }

    pub async fn update(&self, record: &AiChatHist) {
        let record = record.clone();
        let now = chrono::Utc::now().timestamp_millis();
        let _ = self
            .store
            .update(|histories| {
                prune_histories(histories, now);
                // sessionId 優先、なければ postId で同一レコードを探す (TS parity は loki の object identity)
                if let Some(sid) = &record.session_id {
                    if let Some(existing) = histories
                        .iter_mut()
                        .find(|h| h.session_id.as_deref() == Some(sid.as_str()))
                    {
                        *existing = record.clone();
                        return ((), true);
                    }
                    // sessionId 付きのレコードは新規セッションとして追加する。
                    // postId フォールバックで元の会話を上書きすると、分岐セッションが
                    // 元の履歴を消してしまう (postId は分岐時に引き継がれるため)
                    histories.push(record.clone());
                    return ((), true);
                }
                if let Some(existing) = histories.iter_mut().find(|h| h.post_id == record.post_id) {
                    *existing = record.clone();
                    return ((), true);
                }
                histories.push(record.clone());
                ((), true)
            })
            .await;
    }

    pub async fn remove(&self, record: &AiChatHist) {
        let session_id = record.session_id.clone();
        let post_id = record.post_id.clone();
        let _ = self
            .store
            .update(|histories| {
                let before = histories.len();
                histories.retain(|h| {
                    if let Some(sid) = &session_id {
                        h.session_id.as_deref() != Some(sid.as_str())
                    } else {
                        h.post_id != post_id
                    }
                });
                ((), histories.len() != before)
            })
            .await;
    }
}
