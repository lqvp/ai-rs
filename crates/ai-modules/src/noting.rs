//! noting モジュール。TS 版 `src/modules/noting/index.ts` の移植。
//! 10 分毎に 4% の確率でランダム投稿する。

use ai_core::{InstallOutcome, Module, ModuleContext};
use async_trait::async_trait;
use rand::RngExt;
use std::sync::Arc;

use crate::vocabulary::gen_item;

pub struct NotingModule;

impl NotingModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    async fn post(ctx: &ModuleContext) -> anyhow::Result<()> {
        // TS 版: 「静的 notes 配列の各要素」+「genItem 系 3 関数」から一様選択。
        // thread_rng は Send でないため await 前のスコープで選択を完了させる。
        let text = {
            let mut rng = rand::rng();
            let len = ctx.runtime.serifs.array_len("noting.notes").unwrap_or(0);
            let total = len + 3;
            let idx = rng.random_range(0..total.max(1));
            if idx < len {
                ctx.runtime
                    .serifs
                    .array_get("noting.notes", idx)
                    .unwrap_or_else(|| "ゴロゴロ…".to_string())
            } else {
                let item = gen_item(&mut rng);
                let key = match idx - len {
                    0 => "noting.want",
                    1 => "noting.see",
                    _ => "noting.expire",
                };
                ctx.runtime.serifs.get(key, &[("item", &item)])
            }
        };

        ctx.runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(text),
                ..Default::default()
            })
            .await?;
        Ok(())
    }
}

#[async_trait]
impl Module for NotingModule {
    fn name(&self) -> &'static str {
        "noting"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        // TS 版は `=== false` のときだけ無効化される (未定義なら有効)。
        // config 側で serde default true にしてあるため bool 判定で十分。
        if !ctx.runtime.config.features.noting {
            return Ok(InstallOutcome::Disabled);
        }
        ctx.every(std::time::Duration::from_secs(600), |task_ctx| async move {
            let roll = {
                let mut rng = rand::rng();
                rng.random_range(0.0..1.0f64)
            };
            if roll < 0.04 {
                if let Err(e) = NotingModule::post(&task_ctx).await {
                    tracing::warn!(error = %e, "noting post failed");
                }
            }
        });
        Ok(InstallOutcome::Active)
    }
}
