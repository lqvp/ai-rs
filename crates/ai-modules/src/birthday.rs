//! birthday モジュール。TS 版 `src/modules/birthday/index.ts` の移植。
//! 誕生日の friend (親愛度 3 以上) に祝いのメッセージを送る。

use ai_core::{Friend, InstallOutcome, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::Arc;

use crate::util::month_day_key;

pub struct BirthdayModule;

impl BirthdayModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    async fn crawl(ctx: &ModuleContext) {
        let today = month_day_key();

        let friends = match ctx.runtime.store.find_friends_born_on(&today).await {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(error = %e, "failed to find birthday friends");
                return;
            }
        };

        for doc in friends {
            // 親愛度が 3 以上必要
            if doc.love < 3 {
                continue;
            }
            let user_id = doc.user_id.clone();
            let mut friend = Friend::new(doc, ctx.runtime.store.clone());

            let data = match friend.get_per_modules_data("birthday").await {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!(error = %e, "failed to get module data");
                    continue;
                }
            };
            if data.get("lastBirthdayChecked").and_then(|v| v.as_str()) == Some(&today) {
                continue;
            }

            let mut new_data = data.clone();
            new_data["lastBirthdayChecked"] = serde_json::json!(today);
            if let Err(e) = friend.set_per_modules_data("birthday", new_data).await {
                tracing::warn!(error = %e, "failed to set module data");
                continue;
            }

            let text = match friend.name() {
                Some(name) => format!("お誕生日おめでとうございます、{name}🎉"),
                None => "お誕生日おめでとうございます🎉".to_string(),
            };
            if let Err(e) = ctx.runtime.api.create_chat_message(&user_id, &text).await {
                tracing::warn!(error = %e, "failed to send birthday message");
            }
        }
    }
}

#[async_trait]
impl Module for BirthdayModule {
    fn name(&self) -> &'static str {
        "birthday"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        Self::crawl(ctx).await;
        ctx.every(std::time::Duration::from_secs(180), |task_ctx| async move {
            BirthdayModule::crawl(&task_ctx).await;
        });
        Ok(InstallOutcome::Active)
    }
}
