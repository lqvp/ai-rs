//! valentine モジュール。TS 版 `src/modules/valentine/index.ts` の移植。
//! 2/14 に親愛度 5 以上の friend へチョコを配る。

use ai_core::{Friend, InstallOutcome, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::Arc;

use crate::util::{today_key, zoned_parts};

pub struct ValentineModule;

impl ValentineModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    async fn crawl(ctx: &ModuleContext) {
        let now = zoned_parts();
        if !(now.month == 2 && now.day == 14) {
            return;
        }
        let date = today_key();

        let friends = match ctx.runtime.store.list_friends().await {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(error = %e, "failed to list friends");
                return;
            }
        };

        for doc in friends {
            // 親愛度が 5 以上必要
            if doc.love < 5 {
                continue;
            }
            let user_id = doc.user_id.clone();
            let mut friend = Friend::new(doc, ctx.runtime.store.clone());

            let data = match friend.get_per_modules_data("valentine").await {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!(error = %e, "failed to get module data");
                    continue;
                }
            };
            if data.get("lastChocolated").and_then(|v| v.as_str()) == Some(&date) {
                continue;
            }

            let mut new_data = data.clone();
            new_data["lastChocolated"] = serde_json::json!(date);
            if let Err(e) = friend.set_per_modules_data("valentine", new_data).await {
                tracing::warn!(error = %e, "failed to set module data");
                continue;
            }

            let text = match friend.name() {
                Some(name) => format!("{name}、その... チョコレート作ったのでよかったらどうぞ！🍫"),
                None => "その... チョコレート作ったのでよかったらどうぞ！🍫".to_string(),
            };
            if let Err(e) = ctx.runtime.api.create_chat_message(&user_id, &text).await {
                tracing::warn!(error = %e, "failed to send valentine message");
            }
        }
    }
}

#[async_trait]
impl Module for ValentineModule {
    fn name(&self) -> &'static str {
        "valentine"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        // TS 版は immediate: true で即時実行するが await はしない。
        // install をブロックすると起動中のメンション購読開始が遅れるため
        // 別タスクで実行する (Devin Review 指摘)。
        let first_ctx = ctx.clone();
        ctx.spawn(async move {
            ValentineModule::crawl(&first_ctx).await;
        });
        ctx.every(std::time::Duration::from_secs(180), |task_ctx| async move {
            ValentineModule::crawl(&task_ctx).await;
        });
        Ok(InstallOutcome::Active)
    }
}
