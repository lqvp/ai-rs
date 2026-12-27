//! session-lifecycle.ts の移植。セッションの分岐解決・直列化・期限管理。

use super::affinity_store::normalize_acct;
use super::history_repository::{AiChatHist, ChatHistoryRepository};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

#[allow(clippy::large_enum_variant)]
pub enum ReplySessionResolution {
    Ok {
        session: AiChatHist,
        is_branch: bool,
        is_user_note_reply: bool,
        is_old_turn_reply: bool,
    },
    SnapshotMissing {
        reply_target_id: String,
    },
}

pub struct MessageRef {
    pub user_id: String,
    pub username: String,
    pub host: Option<String>,
    pub is_chat: bool,
    pub reply_id: Option<String>,
}

/// 返信セッションの解決 (TS resolveReplySession parity)。
/// 古いターンへの分岐は履歴スナップショットから派生する
pub fn resolve_reply_session(
    exist: &AiChatHist,
    msg: &MessageRef,
    prefer_linear_continuation: bool,
) -> ReplySessionResolution {
    let reply_target_id = if msg.is_chat {
        None
    } else {
        msg.reply_id.clone()
    };
    let latest_post_id = exist
        .latest_post_id
        .clone()
        .unwrap_or_else(|| exist.post_id.clone());

    let mut bot_reply_target_ids = std::collections::HashSet::new();
    if let Some(id) = &exist.latest_post_id {
        bot_reply_target_ids.insert(id.clone());
    }
    bot_reply_target_ids.insert(exist.post_id.clone());
    if let Some(snapshots) = &exist.history_snapshots {
        for key in snapshots.keys() {
            bot_reply_target_ids.insert(key.clone());
        }
    }

    let is_bot_reply_target = reply_target_id
        .as_ref()
        .is_some_and(|id| bot_reply_target_ids.contains(id));
    let is_user_note_reply = reply_target_id.is_some() && !is_bot_reply_target;
    let is_different_user = exist
        .owner_user_id
        .as_ref()
        .is_some_and(|o| o != &msg.user_id);
    let is_old_turn_reply = is_bot_reply_target
        && reply_target_id
            .as_ref()
            .is_some_and(|id| id != &latest_post_id);
    let prefer_linear = prefer_linear_continuation && !is_different_user;
    let is_branch =
        reply_target_id.is_some() && (is_different_user || (is_old_turn_reply && !prefer_linear));

    let mut exist = exist.clone();
    if !exist.from_mention && exist.owner_user_id.as_deref() == Some(msg.user_id.as_str()) {
        exist.owner_responded = Some(true);
    }

    let mut target_session = exist.clone();
    if is_branch {
        if let Some(ref target_id) = reply_target_id {
            let snapshot = exist
                .history_snapshots
                .as_ref()
                .and_then(|s| s.get(target_id));
            let base_history = if is_bot_reply_target {
                snapshot
                    .cloned()
                    .or(if Some(target_id) == Some(&latest_post_id) {
                        exist.history.clone()
                    } else {
                        None
                    })
            } else {
                exist.history.clone()
            };
            let Some(base_history) = base_history else {
                return ReplySessionResolution::SnapshotMissing {
                    reply_target_id: target_id.clone(),
                };
            };

            target_session = AiChatHist {
                session_id: Some(uuid::Uuid::new_v4().to_string()),
                // 分岐はまだ投稿していない — 元の会話の postId を引き継ぐと
                // postId 参照で元の会話と混線するためクリアする
                post_id: String::new(),
                latest_post_id: None,
                post_ids: Some(Vec::new()),
                owner_user_id: Some(msg.user_id.clone()),
                owner_acct: Some(normalize_acct(&msg.username, &msg.host)),
                owner_responded: Some(exist.owner_user_id.as_deref() == Some(msg.user_id.as_str())),
                follow_up_used: Some(false),
                history: Some(base_history),
                history_snapshots: Some(HashMap::new()),
                ..exist.clone()
            };
        }
    }

    if !target_session.from_mention
        && target_session.owner_user_id.as_deref() == Some(msg.user_id.as_str())
    {
        target_session.owner_responded = Some(true);
    }

    ReplySessionResolution::Ok {
        session: target_session,
        is_branch,
        is_user_note_reply,
        is_old_turn_reply,
    }
}

/// セッション単位の直列化ロック (TS sessionLocks parity)。
/// Rust では key ごとの tokio Mutex で実装する
pub struct SessionLocks {
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl Default for SessionLocks {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionLocks {
    pub fn new() -> Self {
        Self {
            locks: Mutex::new(HashMap::new()),
        }
    }

    /// 誰も保持していないロックを掃除する (セッション sweep から呼ぶ)。
    /// strong_count == 1 はテーブルだけが参照している状態 = 使用中でない
    pub async fn cleanup(&self) {
        let mut locks = self.locks.lock().await;
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    }

    pub async fn get_lock(&self, key: &str) -> Arc<Mutex<()>> {
        let mut locks = self.locks.lock().await;
        locks
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub async fn has_active_or_queued(&self, key: &str) -> bool {
        let locks = self.locks.lock().await;
        match locks.get(key) {
            Some(lock) => lock.try_lock().is_err(),
            None => false,
        }
    }
}

/// 同一ノートの重複到着ガード (TS inFlightNoteIds parity)
pub struct InFlightNotes {
    inner: Mutex<std::collections::HashSet<String>>,
}

impl Default for InFlightNotes {
    fn default() -> Self {
        Self::new()
    }
}

impl InFlightNotes {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(std::collections::HashSet::new()),
        }
    }

    pub async fn try_acquire(&self, note_id: &str) -> bool {
        let mut set = self.inner.lock().await;
        if set.contains(note_id) {
            return false;
        }
        set.insert(note_id.to_string());
        true
    }

    pub async fn release(&self, note_id: &str) {
        self.inner.lock().await.remove(note_id);
    }
}

/// `try_acquire` したノート ID を、通常終了でも panic でも解放するガード。
/// Drop は async ではないため、tokio ランタイム上なら解放タスクを spawn する。
pub struct InFlightNoteGuard {
    notes: Arc<InFlightNotes>,
    note_id: String,
}

impl InFlightNoteGuard {
    pub fn new(notes: Arc<InFlightNotes>, note_id: String) -> Self {
        Self { notes, note_id }
    }
}

impl Drop for InFlightNoteGuard {
    fn drop(&mut self) {
        let notes = Arc::clone(&self.notes);
        let note_id = self.note_id.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                notes.release(&note_id).await;
            });
        }
    }
}

/// セッション検索 (TS findContextSession parity)
pub async fn find_context_session(
    history: &ChatHistoryRepository,
    session_id: Option<&str>,
    is_chat: bool,
    user_id: &str,
    reply_id: Option<&str>,
) -> Option<AiChatHist> {
    if let Some(sid) = session_id {
        if let Some(found) = history.find_by_session_id(sid).await {
            return Some(found);
        }
    }
    if is_chat {
        return history.find_chat(user_id).await;
    }
    if let Some(rid) = reply_id {
        return history.find_by_post_id(rid).await;
    }
    None
}
