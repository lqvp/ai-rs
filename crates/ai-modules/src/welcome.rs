//! welcome モジュール。TS 版 `src/modules/welcome/index.ts` の移植。
//! localTimeline で初投稿 (isFirstNote) を検出し、リノート + リアクションで歓迎する。

use ai_core::{InstallOutcome, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::Arc;

pub struct WelcomeModule;

impl WelcomeModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

#[async_trait]
impl Module for WelcomeModule {
    fn name(&self) -> &'static str {
        "welcome"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        let mut conn = ctx
            .runtime
            .stream
            .use_shared_connection("localTimeline")
            .await;

        let task_ctx = ctx.clone();
        ctx.spawn(async move {
            while let Some(event) = conn.recv().await {
                if event.event_type != "note" {
                    continue;
                }
                // isFirstNote はサーバー側が付ける拡張フィールド
                let is_first = event
                    .body
                    .get("isFirstNote")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                if !is_first {
                    continue;
                }
                let Some(note_id) = event
                    .body
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(std::string::ToString::to_string)
                else {
                    continue;
                };

                // 3 秒後にリノート
                let api = task_ctx.runtime.api.clone();
                let renote_id = note_id.clone();
                task_ctx.later(std::time::Duration::from_secs(3), move |_ctx| {
                    let api = api.clone();
                    let renote_id = renote_id.clone();
                    async move {
                        if let Err(e) = api
                            .api::<serde_json::Value>(
                                "notes/create",
                                &serde_json::json!({"renoteId": renote_id}),
                                false,
                            )
                            .await
                        {
                            tracing::warn!(error = %e, "welcome renote failed");
                        }
                    }
                });

                // 5 秒後に congrats リアクション
                let api2 = task_ctx.runtime.api.clone();
                task_ctx.later(std::time::Duration::from_secs(5), move |_ctx| {
                    let api = api2.clone();
                    let note_id = note_id.clone();
                    async move {
                        let reaction = ai_misskey::Reaction::parse(":congrats:");
                        if let Err(e) = api.create_reaction(&note_id, &reaction).await {
                            tracing::warn!(error = %e, "welcome reaction failed");
                        }
                    }
                });
            }
        });

        Ok(InstallOutcome::Active)
    }
}
