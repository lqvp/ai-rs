//! Bot ランタイム: モジュールレジストリ・メンションパイプライン・永続タイマー。
//! 設計書 §3.3。モジュール登録順 = 反応優先度かつ初期化順 (TS 互換)。

use crate::context::{ModuleContext, Runtime};
use crate::module::{ContextResult, MentionResult, Module};
use ai_store::models::{ContextDoc, TimerDoc};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

pub struct Bot {
    runtime: Arc<Runtime>,
    /// 登録順 = 優先度。TS 版 registry.ts の順序を保存する。
    /// 三要素目は install 状態 (TS 版 getInstallState 相当):
    /// 0=notRun, 1=active, 2=disabled, 3=failed。active なものだけに
    /// フックとタイマーを配信する。
    modules: Vec<(Arc<dyn Module>, ModuleContext, AtomicU8)>,
    shutdown: CancellationToken,
}

impl Bot {
    pub fn new(runtime: Arc<Runtime>, shutdown: CancellationToken) -> Self {
        Self {
            runtime,
            modules: Vec::new(),
            shutdown,
        }
    }

    /// モジュールを登録する。順序が反応優先度になる。
    pub fn register(&mut self, module: Arc<dyn Module>) {
        let ctx = ModuleContext::new(Arc::clone(&self.runtime), module.name());
        // 未 install 状態は inactive 扱い (install_all 完了後にのみ配信される)
        self.modules.push((module, ctx, AtomicU8::new(0)));
    }

    /// 全モジュールを登録順に install する。
    pub async fn install_all(&self) {
        // 登録時点では全件 notRun で初期化 (info が参照する)
        {
            let mut states = self.runtime.module_states.lock().unwrap();
            states.clear();
            for (module, _, _) in &self.modules {
                states.push((module.name().to_string(), 0));
            }
        }
        for (module, ctx, state) in &self.modules {
            match module.install(ctx).await {
                Ok(crate::module::InstallOutcome::Active) => {
                    state.store(1, Ordering::Relaxed);
                    info!(module = module.name(), "module installed");
                }
                Ok(crate::module::InstallOutcome::Disabled) => {
                    state.store(2, Ordering::Relaxed);
                    info!(module = module.name(), "module disabled");
                }
                Err(e) => {
                    // 1 モジュールの失敗で全体を止めない (TS 版の installState='failed' 相当)
                    state.store(3, Ordering::Relaxed);
                    error!(module = module.name(), error = %e, "module install failed");
                }
            }
            let v = state.load(Ordering::Relaxed);
            if let Some(entry) = self
                .runtime
                .module_states
                .lock()
                .unwrap()
                .iter_mut()
                .find(|(n, _)| n == module.name())
            {
                entry.1 = v;
            }
        }
    }

    /// install が Active だったモジュールだけを返す (TS 版は install=false の
    /// モジュールがそもそも登録されないのと同等)。
    fn active_modules(&self) -> impl Iterator<Item = &(Arc<dyn Module>, ModuleContext, AtomicU8)> {
        self.modules
            .iter()
            .filter(|entry| entry.2.load(Ordering::Relaxed) == 1)
    }

    /// 全モジュールの install 状態を返す (info モジュール用)。
    /// (name, state) — state は 0=notRun, 1=active, 2=disabled, 3=failed。
    pub fn module_states(&self) -> Vec<(&'static str, u8)> {
        self.modules
            .iter()
            .map(|(m, _, s)| (m.name(), s.load(Ordering::Relaxed)))
            .collect()
    }

    /// メンションパイプライン。設計書 §3.3 の順序:
    /// 1. コンテキスト一致の確認 → 2. モジュール順に mention → 3. fallback → 4. reaction
    pub async fn handle_mention(&self, msg: &crate::module::Message) {
        // 0. friend の upsert (TS 版は Message 作成時に new Friend され、
        // コンストラクタが doc を upsert する挙動に相当)。最終対話時刻も更新する
        {
            let now = chrono::Utc::now().timestamp_millis();
            let store = self.runtime.store.clone();
            let user_id = msg.user_id.clone();
            let username = msg.username.clone();
            let host = msg.host.clone();
            let birthday = msg.birthday.clone();
            let birthday_for_update = birthday.clone();
            match store
                .update_friend(&user_id, move |doc| {
                    doc.last_interacted_at = now;
                    if let Some(b) = birthday_for_update {
                        doc.user.birthday = Some(b);
                    }
                })
                .await
            {
                Ok(Some(())) => {}
                Ok(None) => {
                    // 未登録なら作成 (update_friend の Err と混同しない)
                    let doc = ai_store::models::FriendDoc {
                        user_id: user_id.clone(),
                        user: ai_store::models::FriendUser {
                            id: user_id,
                            username,
                            host,
                            name: None,
                            birthday,
                        },
                        love: 0,
                        married: false,
                        name: None,
                        last_interacted_at: now,
                        per_modules_data: None,
                        today_love_increments: 0,
                        last_love_incremented_at: None,
                        transfer_code: None,
                        reversi_strength: None,
                    };
                    if let Err(e) = store.save_friend(&doc).await {
                        tracing::warn!(error = %e, "failed to create friend");
                    }
                }
                Err(e) => {
                    // 一時的な DB エラーで既存 friend を love=0 の初期値で
                    // 上書きしない。次回のメンションで再試行する。
                    tracing::warn!(error = %e, "failed to update friend");
                }
            }
        }

        // 1. コンテキスト (返信待ち) 一致の確認
        if let Some((module, ctx, key, data)) = self.match_context(msg).await {
            match module
                .on_context_reply(&ctx, key.as_deref(), msg, data.as_ref())
                .await
            {
                Ok(ContextResult::Handled { reaction }) => {
                    if let Some(reaction) = reaction {
                        self.react(&msg.id, &reaction).await;
                    }
                    return;
                }
                Ok(ContextResult::Pass) => {}
                Err(e) => error!(module = module.name(), error = %e, "context hook failed"),
            }
        }

        // 2. モジュールを優先度順に呼ぶ
        for (module, ctx, _) in self.active_modules() {
            match module.on_mention(ctx, msg).await {
                Ok(MentionResult::Handled { reaction, .. }) => {
                    if let Some(reaction) = reaction {
                        self.react(&msg.id, &reaction).await;
                    }
                    return;
                }
                Ok(MentionResult::Pass) => {}
                Err(e) => error!(module = module.name(), error = %e, "mention hook failed"),
            }
        }

        // 3. fallback (aichat が主な受け手)
        for (module, ctx, _) in self.active_modules() {
            match module.on_fallback_mention(ctx, msg).await {
                Ok(MentionResult::Handled { reaction, .. }) => {
                    if let Some(reaction) = reaction {
                        self.react(&msg.id, &reaction).await;
                    }
                    return;
                }
                Ok(MentionResult::Pass) => {}
                Err(e) => error!(module = module.name(), error = %e, "fallback hook failed"),
            }
        }
    }

    async fn match_context(
        &self,
        msg: &crate::module::Message,
    ) -> Option<(
        Arc<dyn Module>,
        ModuleContext,
        Option<String>,
        Option<serde_json::Value>,
    )> {
        // TS 版: チャットは userId、ノートは replyId で検索する。
        // ノートで replyId がない場合はコンテキストにヒットしない。
        let target_id = if msg.is_chat {
            msg.user_id.clone()
        } else {
            match msg.reply_id.clone() {
                Some(id) => id,
                None => return None,
            }
        };
        let found = self
            .runtime
            .store
            .find_contexts(&target_id, msg.is_chat)
            .await
            .ok()?;

        for doc in found {
            if let Some((module, ctx, _)) = self
                .active_modules()
                .find(|(m, _, _)| m.name() == doc.module)
            {
                return Some((Arc::clone(module), ctx.clone(), doc.key, doc.data));
            }
        }
        None
    }

    /// 返信待ちコンテキストを登録 (永続化)。
    pub async fn subscribe_reply(
        &self,
        module: &str,
        key: Option<String>,
        is_chat: bool,
        target_id: &str,
        data: Option<serde_json::Value>,
        ttl: Option<std::time::Duration>,
    ) {
        let now = chrono::Utc::now().timestamp_millis();
        let doc = ContextDoc {
            module: module.to_string(),
            key,
            is_chat,
            target_id: target_id.to_string(),
            data,
            created_at: now,
            expires_at: ttl.map(|d| now + d.as_millis() as i64),
        };
        if let Err(e) = self.runtime.store.save_context(&doc).await {
            warn!(error = %e, "failed to save context");
        }
    }

    /// 永続タイマーの復元と発火ループ。
    pub async fn start_persistent_timers(&self) {
        // 稼働記録: 5 分毎に last_waking_at を書き込む (TS 版 logWaking 相当)。
        // sleep-report はこの値と起動時刻の差分をスリープ時間として報告する。
        {
            let store = self.runtime.store.clone();
            let shutdown = self.runtime.shutdown_token();
            tokio::spawn(async move {
                loop {
                    let now = chrono::Utc::now().timestamp_millis().to_string();
                    if let Err(e) = store.set_meta("last_waking_at", &now).await {
                        tracing::warn!(error = %e, "failed to write last_waking_at");
                    }
                    tokio::select! {
                        () = tokio::time::sleep(std::time::Duration::from_secs(300)) => {},
                        () = shutdown.cancelled() => break,
                    }
                }
            });
        }

        // 期限切れ contexts の掃除 (設計書 §7.1 TTL)
        let store = self.runtime.store.clone();
        let now = chrono::Utc::now().timestamp_millis();
        let _ = store
            .exec(move |conn| {
                conn.execute(
                    "DELETE FROM contexts WHERE expires_at IS NOT NULL AND expires_at < ?1",
                    [now],
                )?;
                Ok(())
            })
            .await;

        let shutdown = self.shutdown.clone();
        let runtime = Arc::clone(&self.runtime);
        // Active なモジュールだけをスナップショットする
        // (無効化されたモジュールはタイマーを登録しないし、無効化前の
        // 永続化タイマーも発火させない — TS 版は install=false で
        // timeoutCallback 自体が登録されないのと同等)
        let modules: Vec<(Arc<dyn Module>, ModuleContext)> = self
            .active_modules()
            .map(|(m, c, _)| (Arc::clone(m), c.clone()))
            .collect();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(5));
            let mut ticks = 0u64;
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let now = chrono::Utc::now().timestamp_millis();
                        ticks += 1;
                        // 期限切れ context の物理削除は起動時だけだと増え続けるため、
                        // 5分間隔で定期的にも掃除する (読み出し側の expires_at 条件と併用)。
                        if ticks.is_multiple_of(60) {
                            let cleanup_now = now;
                            let _ = runtime
                                .store
                                .exec(move |conn| {
                                    conn.execute(
                                        "DELETE FROM contexts WHERE expires_at IS NOT NULL AND expires_at < ?1",
                                        [cleanup_now],
                                    )?;
                                    Ok(())
                                })
                                .await;
                        }
                        let Ok(due) = runtime.store.due_timers(now).await else { continue };
                        for timer in due {
                            let _ = runtime.store.delete_timer(&timer.id).await;
                            if let Some((module, ctx)) = modules.iter().find(|(m, _)| m.name() == timer.module) {
                                let module = Arc::clone(module);
                                let ctx = ctx.clone();
                                tokio::spawn(async move {
                                    if let Err(e) = module.on_timeout(&ctx, timer.data.as_ref()).await {
                                        error!(module = module.name(), error = %e, "timeout callback failed");
                                    }
                                });
                            }
                        }
                    }
                    () = shutdown.cancelled() => break,
                }
            }
        });
    }

    /// 永続タイマーを登録する (TS 版 `setTimeoutWithPersistence` 相当)。
    pub async fn set_timeout_with_persistence(
        &self,
        module: &str,
        delay: std::time::Duration,
        data: Option<serde_json::Value>,
    ) {
        let fire_at = chrono::Utc::now().timestamp_millis() + delay.as_millis() as i64;
        let id = format!("{}-{}", module, uuid_like());
        let doc = TimerDoc {
            id,
            module: module.to_string(),
            fire_at,
            data,
        };
        if let Err(e) = self.runtime.store.insert_timer(&doc).await {
            warn!(error = %e, "failed to persist timer");
        }
    }

    async fn react(&self, note_id: &str, reaction: &str) {
        let reaction = ai_misskey::Reaction::parse(reaction);
        if let Err(e) = self.runtime.api.create_reaction(note_id, &reaction).await {
            warn!(error = %e, "failed to react");
        }
    }

    /// graceful shutdown: 全モジュールの dispose とタスク停止。
    pub async fn shutdown(&self) {
        for (module, ctx, _) in self.active_modules() {
            ctx.cancel_tasks();
            if let Err(e) = module.dispose().await {
                warn!(module = module.name(), error = %e, "dispose failed");
            }
        }
    }
}

fn uuid_like() -> String {
    use rand::RngExt;
    use std::fmt::Write as _;
    let mut rng = rand::rng();
    let mut s = String::with_capacity(32);
    for _ in 0..32 {
        write!(s, "{:x}", rng.random_range(0..16u8)).unwrap();
    }
    s
}
