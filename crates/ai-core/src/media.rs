//! 生成メディアの一時保管。
//!
//! MCP ツール結果の画像・音声・動画をアップロードまで保持するための
//! ランタイム共有ストア。ディレクトリが指定された場合はメタデータだけを
//! メモリに置き、本体はディスクへ保存する。ID はランタイム内で一意で、
//! TTL と容量上限で古いものを自動的に落とす。

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MediaMeta {
    id: String,
    mime_type: String,
    filename: Option<String>,
    created_at: i64,
    size: usize,
}

#[derive(Debug, Clone)]
struct StoredMedia {
    meta: MediaMeta,
    /// メモリのみのストアでは本体を保持し、ディスクストアでは None。
    data: Option<Vec<u8>>,
}

#[derive(Debug, Default)]
struct MediaStoreInner {
    items: Vec<StoredMedia>,
}

#[derive(Debug)]
pub struct MediaStore {
    inner: Mutex<MediaStoreInner>,
    next_id: AtomicU64,
    dir: Option<PathBuf>,
}

impl Default for MediaStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaStore {
    /// メモリのみのストア。テストや一時実行向け。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(MediaStoreInner::default()),
            next_id: AtomicU64::new(1),
            dir: None,
        }
    }

    /// 指定ディレクトリを本体の保存先にするストア。
    /// ディレクトリは最初の `put` 時に作成する。
    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        let store = Self {
            inner: Mutex::new(MediaStoreInner::default()),
            next_id: AtomicU64::new(1),
            dir: Some(dir.into()),
        };
        store.load_existing();
        store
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
        self.cleanup_expired(&mut inner, now);
        let mut total: usize = inner.items.iter().map(|item| item.meta.size).sum();
        while total + data.len() > MAX_MEDIA_TOTAL_BYTES {
            let Some(oldest) = inner
                .items
                .iter()
                .enumerate()
                .min_by_key(|(_, item)| item.meta.created_at)
                .map(|(index, _)| index)
            else {
                break;
            };
            let removed = inner.items.remove(oldest);
            self.remove_files(&removed.meta.id);
            total = total.saturating_sub(removed.meta.size);
        }
        if total + data.len() > MAX_MEDIA_TOTAL_BYTES {
            return None;
        }
        let id = format!("media_{}", self.next_id.fetch_add(1, Ordering::SeqCst));
        let meta = MediaMeta {
            id: id.clone(),
            mime_type: mime_type.to_string(),
            filename: filename.map(std::string::ToString::to_string),
            created_at: now,
            size: data.len(),
        };
        if let Some(dir) = &self.dir {
            if let Err(e) = fs::create_dir_all(dir) {
                tracing::warn!(dir = %dir.display(), error = %e, "failed to create media dir");
                return None;
            }
            let data_path = dir.join(format!("{id}.bin"));
            if let Err(e) = write_atomic(&data_path, &data) {
                tracing::warn!(path = %data_path.display(), error = %e, "failed to write media");
                return None;
            }
            let meta_path = dir.join(format!("{id}.json"));
            let Ok(meta_bytes) = serde_json::to_vec(&meta) else {
                let _ = fs::remove_file(&data_path);
                return None;
            };
            if let Err(e) = write_atomic(&meta_path, &meta_bytes) {
                tracing::warn!(path = %meta_path.display(), error = %e, "failed to write media metadata");
                let _ = fs::remove_file(&data_path);
                return None;
            }
            inner.items.push(StoredMedia { meta, data: None });
        } else {
            inner.items.push(StoredMedia {
                meta,
                data: Some(data),
            });
        }
        Some(MediaRef {
            id,
            mime_type: mime_type.to_string(),
            filename: filename.map(std::string::ToString::to_string),
        })
    }

    pub fn get(&self, id: &str) -> Option<MediaItem> {
        let now = chrono::Utc::now().timestamp_millis();
        let stored = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.cleanup_expired(&mut inner, now);
            inner.items.iter().find(|item| item.meta.id == id).cloned()
        }?;
        let data = if let Some(data) = stored.data {
            data
        } else {
            let dir = self.dir.as_ref()?;
            let path = dir.join(format!("{}.bin", stored.meta.id));
            match fs::read(&path) {
                Ok(data) => data,
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "failed to read media");
                    return None;
                }
            }
        };
        Some(MediaItem {
            id: stored.meta.id,
            mime_type: stored.meta.mime_type,
            filename: stored.meta.filename,
            data,
            created_at: stored.meta.created_at,
        })
    }

    fn cleanup_expired(&self, inner: &mut MediaStoreInner, now: i64) {
        let mut i = 0;
        while i < inner.items.len() {
            if now.saturating_sub(inner.items[i].meta.created_at) > MEDIA_TTL_MS {
                let removed = inner.items.remove(i);
                self.remove_files(&removed.meta.id);
            } else {
                i += 1;
            }
        }
    }

    fn remove_files(&self, id: &str) {
        if let Some(dir) = &self.dir {
            let _ = fs::remove_file(dir.join(format!("{id}.bin")));
            let _ = fs::remove_file(dir.join(format!("{id}.json")));
        }
    }

    fn load_existing(&self) {
        let Some(dir) = &self.dir else {
            return;
        };
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let now = chrono::Utc::now().timestamp_millis();
        let mut loaded = Vec::new();
        let mut meta_ids = HashSet::new();
        let mut max_id = 0_u64;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if let Some(id) = parse_media_id(name) {
                max_id = max_id.max(id);
            }
            if path.extension().and_then(|ext| ext.to_str()) == Some("tmp") {
                let _ = fs::remove_file(&path);
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let meta = match fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str::<MediaMeta>(&text).ok())
            {
                Some(meta) if meta.id == stem => meta,
                _ => continue,
            };
            meta_ids.insert(meta.id.clone());
            if now.saturating_sub(meta.created_at) > MEDIA_TTL_MS {
                let _ = fs::remove_file(dir.join(format!("{}.bin", meta.id)));
                let _ = fs::remove_file(&path);
                continue;
            }
            loaded.push(StoredMedia { meta, data: None });
        }
        // メタデータのない孤立した本体ファイルを片付ける。
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("bin") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                if !meta_ids.contains(stem) {
                    let _ = fs::remove_file(&path);
                }
            }
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.items = loaded;
        self.next_id.store(max_id + 1, Ordering::SeqCst);
    }
}

fn parse_media_id(name: &str) -> Option<u64> {
    let stem = name
        .strip_suffix(".json")
        .or_else(|| name.strip_suffix(".bin"))
        .unwrap_or(name);
    stem.strip_prefix("media_")?.parse::<u64>().ok()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("media.tmp");
    let tmp = path.with_file_name(format!("{file_name}.tmp"));
    fs::write(&tmp, bytes)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{MediaMeta, MediaStore, MEDIA_TTL_MS};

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

    #[test]
    fn disk_store_persists_and_continues_ids() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = MediaStore::with_dir(dir.path());
        let first = store
            .put("video/mp4", vec![1, 2, 3], Some("a.mp4"))
            .expect("media");
        assert_eq!(first.id, "media_1");
        assert!(dir.path().join("media_1.bin").exists());
        assert!(dir.path().join("media_1.json").exists());
        drop(store);

        let store = MediaStore::with_dir(dir.path());
        let got = store.get("media_1").expect("stored");
        assert_eq!(got.data, vec![1, 2, 3]);
        assert_eq!(got.mime_type, "video/mp4");
        let second = store.put("image/png", vec![4, 5], None).expect("media");
        assert_eq!(second.id, "media_2");
    }

    #[test]
    fn disk_store_removes_expired_items_on_startup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let meta = MediaMeta {
            id: "media_1".to_string(),
            mime_type: "image/png".to_string(),
            filename: None,
            created_at: chrono::Utc::now().timestamp_millis() - MEDIA_TTL_MS - 1,
            size: 3,
        };
        std::fs::write(
            dir.path().join("media_1.json"),
            serde_json::to_vec(&meta).expect("meta"),
        )
        .expect("write meta");
        std::fs::write(dir.path().join("media_1.bin"), [1, 2, 3]).expect("write data");
        let store = MediaStore::with_dir(dir.path());
        assert!(store.get("media_1").is_none());
        assert!(!dir.path().join("media_1.bin").exists());
        assert!(!dir.path().join("media_1.json").exists());
    }
}
