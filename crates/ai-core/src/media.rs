//! 生成メディアの一時保管。
//!
//! MCP ツール結果の画像・音声・動画をアップロードまで保持するための
//! ランタイム共有ストア。ID はランタイム内で一意で、TTL と容量上限で
//! 古いものを自動的に落とす。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

const MAX_MEDIA_ITEM_BYTES: usize = 32 * 1024 * 1024;
const MAX_MEDIA_TOTAL_BYTES: usize = 128 * 1024 * 1024;
const MEDIA_TTL_MS: i64 = 60 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRef {
    pub id: String,
    pub mime_type: String,
    pub filename: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MediaItem {
    pub id: String,
    pub mime_type: String,
    pub filename: Option<String>,
    pub data: Vec<u8>,
    pub created_at: i64,
}

#[derive(Debug, Default)]
struct MediaStoreInner {
    items: Vec<MediaItem>,
}

#[derive(Debug)]
pub struct MediaStore {
    inner: Mutex<MediaStoreInner>,
    next_id: AtomicU64,
}

impl Default for MediaStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(MediaStoreInner::default()),
            next_id: AtomicU64::new(1),
        }
    }

    /// メディアを登録する。空データ・単体上限超過・容量確保不能なら None。
    pub fn put(&self, mime_type: &str, data: Vec<u8>, filename: Option<&str>) -> Option<MediaRef> {
        if data.is_empty() || data.len() > MAX_MEDIA_ITEM_BYTES {
            return None;
        }
        let now = chrono::Utc::now().timestamp_millis();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .items
            .retain(|item| now.saturating_sub(item.created_at) <= MEDIA_TTL_MS);
        let mut total: usize = inner.items.iter().map(|item| item.data.len()).sum();
        while total + data.len() > MAX_MEDIA_TOTAL_BYTES {
            let Some(oldest) = inner
                .items
                .iter()
                .enumerate()
                .min_by_key(|(_, item)| item.created_at)
                .map(|(index, _)| index)
            else {
                break;
            };
            let removed = inner.items.remove(oldest);
            total = total.saturating_sub(removed.data.len());
        }
        if total + data.len() > MAX_MEDIA_TOTAL_BYTES {
            return None;
        }
        let id = format!("media_{}", self.next_id.fetch_add(1, Ordering::SeqCst));
        let mime_type = mime_type.to_string();
        let filename = filename.map(std::string::ToString::to_string);
        inner.items.push(MediaItem {
            id: id.clone(),
            mime_type: mime_type.clone(),
            filename: filename.clone(),
            data,
            created_at: now,
        });
        Some(MediaRef {
            id,
            mime_type,
            filename,
        })
    }

    pub fn get(&self, id: &str) -> Option<MediaItem> {
        let now = chrono::Utc::now().timestamp_millis();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .items
            .retain(|item| now.saturating_sub(item.created_at) <= MEDIA_TTL_MS);
        inner.items.iter().find(|item| item.id == id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::MediaStore;

    #[test]
    fn put_and_get_roundtrip() {
        let store = MediaStore::new();
        let first = store
            .put("image/png", vec![1, 2, 3], Some("a.png"))
            .expect("media");
        let second = store.put("audio/mpeg", vec![4, 5], None).expect("media");
        assert_ne!(first.id, second.id);
        let got = store.get(&first.id).expect("stored");
        assert_eq!(got.data, vec![1, 2, 3]);
        assert_eq!(got.mime_type, "image/png");
        assert_eq!(got.filename.as_deref(), Some("a.png"));
        assert!(store.get("media_missing").is_none());
    }

    #[test]
    fn rejects_empty_media() {
        let store = MediaStore::new();
        assert!(store.put("image/png", Vec::new(), None).is_none());
    }
}
