//! ModuleContext: モジュールがランタイムへアクセスするためのハンドル。
//!
//! - モジュール単位の子 CancellationToken を持ち、ここ経由で登録したタスクは
//!   dispose 時に自動停止する (設計書 §3.3 規約)

use crate::capability::CapabilityRegistry;
use ai_config::Config;
use ai_misskey::{ApiClient, StreamingClient};
use ai_store::Store;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// ランタイム共有状態。モジュールはこれを `ModuleContext` 経由で使う。
pub struct Runtime {
    pub config: Arc<Config>,
    pub store: Store,
    pub api: ApiClient,
    pub stream: Arc<StreamingClient>,
    pub capabilities: Arc<CapabilityRegistry>,
    /// MCP が生成したメディアをアップロードまで保持する一時ストア。
    pub media_store: Arc<crate::media::MediaStore>,
    pub serifs: crate::serifs::Serifs,
    /// 認証済みボット自身のユーザー ID (自分の投稿を除外する判定用)。
    /// me() のリトライ成功が起動前提なので常に存在する。
    /// モジュールの install 状態 (info モジュール用)。
    /// (name, state) — 0=notRun, 1=active, 2=disabled, 3=failed。
    pub module_states: std::sync::Mutex<Vec<(String, u8)>>,
    pub self_user_id: Option<String>,
    /// 認証済みボット自身のユーザー名 (起動時に設定される)
    pub bot_username: Option<String>,
    shutdown: CancellationToken,
}

impl Runtime {
    /// 永続タイマーを登録する (TS 版 `setTimeoutWithPersistence` 相当)。
    /// モジュールから `ctx.runtime.set_timeout_with_persistence(...)` で呼ぶ。
    pub async fn set_timeout_with_persistence(
        &self,
        module: &str,
        delay: std::time::Duration,
        data: Option<serde_json::Value>,
    ) -> bool {
        let fire_at = chrono::Utc::now().timestamp_millis() + delay.as_millis() as i64;
        let id = format!("{}-{}", module, random_hex32());
        let doc = ai_store::models::TimerDoc {
            id,
            module: module.to_string(),
            fire_at,
            data,
        };
        if let Err(e) = self.store.insert_timer(&doc).await {
            tracing::warn!(error = %e, "failed to persist timer");
            return false;
        }
        true
    }

    pub fn new(
        config: Arc<Config>,
        store: Store,
        api: ApiClient,
        stream: Arc<StreamingClient>,
        serifs: crate::serifs::Serifs,
        shutdown: CancellationToken,
    ) -> Arc<Self> {
        let media_dir = PathBuf::from(&config.bot.memory_dir).join("media");
        tracing::info!(dir = %media_dir.display(), "media store directory configured");
        Arc::new(Self {
            config,
            store,
            api,
            stream,
            capabilities: Arc::new(CapabilityRegistry::new()),
            media_store: Arc::new(crate::media::MediaStore::with_dir(media_dir)),
            serifs,
            module_states: std::sync::Mutex::new(Vec::new()),
            self_user_id: None,
            bot_username: None,
            shutdown,
        })
    }

    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }
}

/// モジュールに渡すコンテキスト。clone しても同じモジュールを指す。
#[derive(Clone)]
pub struct ModuleContext {
    pub runtime: Arc<Runtime>,
    module_name: &'static str,
    cancellation: CancellationToken,
}

impl ModuleContext {
    pub fn new(runtime: Arc<Runtime>, module_name: &'static str) -> Self {
        Self {
            runtime,
            module_name,
            cancellation: CancellationToken::new(),
        }
    }

    pub fn module_name(&self) -> &'static str {
        self.module_name
    }

    /// このモジュールの登録タスクをすべて停止する (dispose 時に呼ばれる)。
    pub fn cancel_tasks(&self) {
        self.cancellation.cancel();
    }

    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    /// 一定間隔でタスクを実行する。前回実行が終わるまで次を実行しない (TS 版 `every` 互換)。
    /// モジュールのキャンセルトークンで自動停止する。
    pub fn every<F, Fut>(&self, interval: Duration, task: F)
    where
        F: Fn(ModuleContext) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        let cancel = self.cancellation.clone();
        let shutdown = self.runtime.shutdown.clone();
        let ctx = self.clone();
        let task = Arc::new(task);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let task = Arc::clone(&task);
                        let ctx = ctx.clone();
                        // 前回の実行完了を待ってから次を回すため同じループ内で await する
                        task(ctx).await;
                    }
                    () = cancel.cancelled() => break,
                    () = shutdown.cancelled() => break,
                }
            }
        });
    }

    /// 一度だけ実行するタイマー (TS 版 `later` 互換)。
    pub fn later<F, Fut>(&self, delay: Duration, task: F)
    where
        F: FnOnce(ModuleContext) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        let cancel = self.cancellation.clone();
        let shutdown = self.runtime.shutdown.clone();
        let ctx = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = tokio::time::sleep(delay) => task(ctx).await,
                () = cancel.cancelled() => {},
                () = shutdown.cancelled() => {},
            }
        });
    }

    /// 汎用タスクの spawn。モジュールのキャンセルに連動して中断される。
    pub fn spawn<Fut>(&self, future: Fut)
    where
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let cancel = self.cancellation.clone();
        let shutdown = self.runtime.shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = cancel.cancelled() => {},
                () = shutdown.cancelled() => {},
                () = future => {},
            }
        });
    }

    /// モジュールデータの読み込み。
    pub async fn get_data<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
    ) -> Result<Option<T>, ai_store::StoreError> {
        self.runtime
            .store
            .get_module_data::<T>(self.module_name)
            .await
    }

    /// モジュールデータの read-modify-write をストアスレッド上で不可分に行う。
    /// ノート処理はノート毎に並行タスクで走るため、get→mutate→set を
    /// ばらばらに行うと後勝ちで他ユーザーの更新が消える。
    /// クロージャには最新値 (なければ None) が渡され、(新値, 結果) を返す。
    pub async fn update_data<T, R, F>(&self, f: F) -> Result<R, ai_store::StoreError>
    where
        T: serde::Serialize + serde::de::DeserializeOwned + Send + 'static,
        F: FnOnce(Option<T>) -> (T, R) + Send + 'static,
        R: Send + 'static,
    {
        self.runtime
            .store
            .update_module_data::<T, R, F>(self.module_name, f)
            .await
    }

    /// モジュールデータの保存。
    pub async fn set_data<T: serde::Serialize + Send + 'static>(
        &self,
        data: &T,
    ) -> Result<(), ai_store::StoreError> {
        self.runtime
            .store
            .set_module_data(self.module_name, data)
            .await
    }
}

fn random_hex32() -> String {
    use rand::RngExt;
    use std::fmt::Write as _;
    let mut rng = rand::rng();
    let mut s = String::with_capacity(32);
    for _ in 0..32 {
        write!(s, "{:x}", rng.random_range(0..16u8)).unwrap();
    }
    s
}
