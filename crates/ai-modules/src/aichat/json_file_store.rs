//! json-file-store.ts の移植。
//! アトミック書き込み (temp+rename)・mtime/size 変更検知による再読込・
//! 破損時の隔離 (resetOnCorrupt でない限りデフォルトへ戻さず手動修正待ち)・
//! 更新の直列化 (tokio Mutex) まで TS parity。

use serde::{de::DeserializeOwned, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

const DANGEROUS_KEYS: [&str; 3] = ["__proto__", "constructor", "prototype"];

/// 危険キーを再帰的に除去 (TS parity — JSON プロトタイプ汚染対策)
pub fn strip_dangerous_keys(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.into_iter().map(strip_dangerous_keys).collect())
        }
        serde_json::Value::Object(obj) => {
            let mut out = serde_json::Map::new();
            for (key, val) in obj {
                if DANGEROUS_KEYS.contains(&key.as_str()) {
                    continue;
                }
                out.insert(key, strip_dangerous_keys(val));
            }
            serde_json::Value::Object(out)
        }
        v => v,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileSignature {
    mtime_ms: i64,
    size: u64,
}

pub struct JsonFileStore<T>
where
    T: Serialize + DeserializeOwned + Clone + Send + 'static,
{
    file_path: PathBuf,
    create_default: Box<dyn Fn() -> T + Send + Sync>,
    reset_on_corrupt: bool,
    inner: Arc<Mutex<StoreInner<T>>>,
}

struct StoreInner<T> {
    state: Option<T>,
    last_stat: Option<FileSignature>,
    last_corrupt_sig: Option<String>,
    corrupted_on_disk: bool,
    normalize: Box<dyn Fn(serde_json::Value) -> T + Send + Sync>,
}

impl<T> JsonFileStore<T>
where
    T: Serialize + DeserializeOwned + Clone + Send + 'static,
{
    pub fn new(
        file_path: PathBuf,
        create_default: impl Fn() -> T + Send + Sync + 'static,
        normalize: impl Fn(serde_json::Value) -> T + Send + Sync + 'static,
        reset_on_corrupt: bool,
    ) -> Self {
        Self {
            file_path,
            create_default: Box::new(create_default),
            reset_on_corrupt,
            inner: Arc::new(Mutex::new(StoreInner {
                state: None,
                last_stat: None,
                last_corrupt_sig: None,
                corrupted_on_disk: false,
                normalize: Box::new(normalize),
            })),
        }
    }

    pub fn path(&self) -> &PathBuf {
        &self.file_path
    }

    pub async fn is_corrupted(&self) -> bool {
        self.inner.lock().await.corrupted_on_disk
    }

    fn file_signature(path: &PathBuf) -> Option<FileSignature> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let mtime_ms = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis() as i64;
        Some(FileSignature {
            mtime_ms,
            size: meta.len(),
        })
    }

    /// 破損検知つき再読込 (TS reloadIfChanged parity)
    async fn reload_if_changed(
        inner: &mut StoreInner<T>,
        path: &PathBuf,
        create_default: &(dyn Fn() -> T + Send + Sync),
        strict: bool,
        reset_on_corrupt: bool,
    ) -> Result<(), String> {
        let sig = Self::file_signature(path);
        let Some(sig) = sig else {
            // ファイルが存在しない/通常ファイルでない
            let exists = path.exists();
            if !exists {
                if inner.state.is_none() {
                    inner.state = Some((inner.normalize)(
                        serde_json::to_value(create_default()).unwrap_or_default(),
                    ));
                }
                inner.last_stat = None;
                inner.corrupted_on_disk = false;
                inner.last_corrupt_sig = None;
                return Ok(());
            }
            if strict {
                return Err(format!(
                    "{} が通常ファイルではないため更新を中止しました",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ));
            }
            if inner.state.is_none() {
                inner.state = Some((inner.normalize)(
                    serde_json::to_value(create_default()).unwrap_or_default(),
                ));
            }
            return Ok(());
        };

        // 変更がなければそのまま
        if inner.state.is_some() && inner.last_stat == Some(sig) {
            return Ok(());
        }

        let raw = match std::fs::read_to_string(path) {
            Ok(r) => r,
            Err(e) => {
                if strict {
                    return Err(format!("読み込み失敗: {e}"));
                }
                if inner.state.is_none() {
                    inner.state = Some((inner.normalize)(
                        serde_json::to_value(create_default()).unwrap_or_default(),
                    ));
                }
                inner.last_stat = Some(sig);
                return Ok(());
            }
        };

        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) {
            inner.state = Some((inner.normalize)(strip_dangerous_keys(parsed)));
            inner.last_stat = Some(sig);
            inner.corrupted_on_disk = false;
            inner.last_corrupt_sig = None;
            Ok(())
        } else {
            // 破損 — シグネチャが同じなら再ログしない (TS parity)
            let corrupt_sig = format!("{}:{}", sig.mtime_ms, sig.size);
            if inner.last_corrupt_sig.as_deref() != Some(&corrupt_sig) {
                tracing::warn!(path = %path.display(), "json store corrupted");
                inner.last_corrupt_sig = Some(corrupt_sig);
            }
            inner.corrupted_on_disk = true;
            if reset_on_corrupt {
                inner.state = Some((inner.normalize)(
                    serde_json::to_value(create_default()).unwrap_or_default(),
                ));
                inner.corrupted_on_disk = false;
            } else if inner.state.is_none() {
                inner.state = Some((inner.normalize)(
                    serde_json::to_value(create_default()).unwrap_or_default(),
                ));
            }
            inner.last_stat = Some(sig);
            if strict && inner.corrupted_on_disk {
                return Err(format!(
                    "破損状態の {} への更新を中止しました（手動修正待ち）",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ));
            }
            Ok(())
        }
    }

    async fn atomic_write(path: &PathBuf, value: &serde_json::Value) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension("tmp");
        let body = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
        tokio::fs::write(&tmp, body)
            .await
            .map_err(|e| e.to_string())?;
        tokio::fs::rename(&tmp, path)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 現在値の読み出し (TS load parity)
    pub async fn load(&self) -> Result<T, String> {
        let mut inner = self.inner.lock().await;
        Self::reload_if_changed(
            &mut inner,
            &self.file_path,
            self.create_default.as_ref(),
            false,
            self.reset_on_corrupt,
        )
        .await?;
        Ok(inner.state.clone().expect("state initialized"))
    }

    /// 同意判定では読み込みエラー時にキャッシュや既定値へフォールバックしない。
    pub async fn load_checked(
        &self,
        decode: impl FnOnce(serde_json::Value) -> Result<T, String>,
    ) -> Result<T, String> {
        let inner = self.inner.lock().await;
        let raw = match std::fs::read_to_string(&self.file_path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && inner.last_stat.is_none() => {
                return Ok((self.create_default)());
            }
            Err(e) => return Err(e.to_string()),
        };
        let value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        decode(strip_dangerous_keys(value))
    }

    /// 直列化された更新 (TS update parity)。
    /// mutator は (next, write) を返す — write=false なら永続化しない
    pub async fn update<R>(&self, mutator: impl FnOnce(&mut T) -> (R, bool)) -> Result<R, String> {
        let mut inner = self.inner.lock().await;
        Self::reload_if_changed(
            &mut inner,
            &self.file_path,
            self.create_default.as_ref(),
            true,
            self.reset_on_corrupt,
        )
        .await?;
        if inner.corrupted_on_disk {
            return Err(format!(
                "破損状態の {} への更新を中止しました（手動修正待ち）",
                self.file_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ));
        }
        let mut working = inner.state.clone().expect("state initialized");
        let (result, write) = mutator(&mut working);
        let normalized = (inner.normalize)(strip_dangerous_keys(
            serde_json::to_value(&working).map_err(|e| e.to_string())?,
        ));
        if write {
            Self::atomic_write(
                &self.file_path,
                &serde_json::to_value(&normalized).map_err(|e| e.to_string())?,
            )
            .await?;
            // 書き込み後のシグネチャを記録して自前の変更を再読込しない
            inner.last_stat = Self::file_signature(&self.file_path);
        }
        inner.state = Some(normalized);
        Ok(result)
    }
}
