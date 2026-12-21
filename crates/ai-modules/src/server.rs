//! server モジュール。TS 版 `src/modules/server/index.ts` の移植。
//! serverStats チャンネルを監視し、CPU 使用率が高いと警告投稿する。

use ai_core::{InstallOutcome, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::Arc;
use tokio::sync::Mutex;

/// 内部状態。`&self` 規約のため Arc<State> に分離 (設計書 §3.3)。
struct ServerState {
    recent_stat: Mutex<Option<f64>>,
    /// 1 秒毎のログ 1 分間分
    stats_logs: Mutex<Vec<Option<f64>>>,
    warned: Mutex<bool>,
    /// 前回警告した時刻 (ミリ秒)。1 時間のクールダウン用。
    last_warned_at: Mutex<Option<i64>>,
}

pub struct ServerModule {
    state: Arc<ServerState>,
}

impl ServerModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(ServerState {
                recent_stat: Mutex::new(None),
                stats_logs: Mutex::new(Vec::new()),
                warned: Mutex::new(false),
                last_warned_at: Mutex::new(None),
            }),
        })
    }
}

#[async_trait]
impl Module for ServerModule {
    fn name(&self) -> &'static str {
        "server"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        if !ctx.runtime.config.features.server_monitoring {
            return Ok(InstallOutcome::Disabled);
        }

        // serverStats 購読: 最新値だけ保持
        let mut conn = ctx
            .runtime
            .stream
            .use_shared_connection("serverStats")
            .await;
        let state = self.state.clone();
        ctx.spawn(async move {
            while let Some(event) = conn.recv().await {
                if event.event_type != "stats" {
                    continue;
                }
                // バージョン差を吸収するため cpu_usage / cpu の両方を許容 (TS 版互換)
                let cpu = event
                    .body
                    .get("cpu_usage")
                    .or_else(|| event.body.get("cpu"))
                    .and_then(serde_json::Value::as_f64);
                if let Some(cpu) = cpu {
                    *state.recent_stat.lock().await = Some(cpu);
                }
            }
        });

        // 1 秒毎にログをためる
        let state = self.state.clone();
        ctx.every(std::time::Duration::from_secs(1), move |_ctx| {
            let state = state.clone();
            async move {
                let stat = *state.recent_stat.lock().await;
                let mut logs = state.stats_logs.lock().await;
                logs.insert(0, stat);
                if logs.len() > 60 {
                    logs.pop();
                }
            }
        });

        // 3 秒毎に平均をチェック
        let state = self.state.clone();
        let ctx2 = ctx.clone();
        ctx.every(std::time::Duration::from_secs(3), move |task_ctx| {
            let state = state.clone();
            let ctx2 = ctx2.clone();
            async move {
                let logs = state.stats_logs.lock().await;
                if logs.is_empty() {
                    return;
                }
                let avg: f64 =
                    logs.iter().map(|s| s.unwrap_or(0.0) * 100.0).sum::<f64>() / logs.len() as f64;
                drop(logs);

                let mut warned = state.warned.lock().await;
                if avg >= 70.0 {
                    // TS 版の warn ガード:
                    // 1. 前回警告から一旦落ち着いた状態 (<=30%) を経験していなければ警告しない
                    // 2. 前の警告から 1 時間経っていなければ警告しない
                    let now = chrono::Utc::now().timestamp_millis();
                    let cooldown_ok = {
                        let last = state.last_warned_at.lock().await;
                        last.is_none_or(|t| now - t >= 1000 * 60 * 60)
                    };
                    if !*warned && cooldown_ok {
                        *warned = true;
                        *state.last_warned_at.lock().await = Some(now);
                        drop(warned);
                        let text = ctx2.runtime.serifs.get("server.cpu", &[]);
                        if let Err(e) = ctx2
                            .runtime
                            .api
                            .create_note(ai_misskey::CreateNote {
                                text: Some(text),
                                ..Default::default()
                            })
                            .await
                        {
                            tracing::warn!(error = %e, "server warn post failed");
                        }
                    }
                } else if avg <= 30.0 {
                    *warned = false;
                }
                drop(task_ctx);
            }
        });

        Ok(InstallOutcome::Active)
    }
}
