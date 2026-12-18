//! time-signal モジュール。TS 版 `src/modules/time-signal/index.ts` の移植。
//! 毎日 0 時 (JST) に日付変わりの投稿をする。

use ai_core::{InstallOutcome, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::Arc;

use crate::util::{
    days_left_in_year, format_japanese_date, is_leap_year, ms_until_next_hour, today_key,
};

pub struct TimeSignalModule;

impl TimeSignalModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    async fn post(ctx: &ModuleContext) -> anyhow::Result<()> {
        let today = format_japanese_date();
        let year: i32 = today_key()[..4].parse().unwrap_or(2000);
        let base_days = if is_leap_year(year) { 366.0 } else { 365.0 };
        let left_days = days_left_in_year();
        let percentage = ((left_days as f64 / base_days) * 1000.0).round() / 10.0;

        let text =
            format!("{today} になったよ！\n今年は残り{left_days}日、あと{percentage}%だよ！");
        ctx.runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(text),
                ..Default::default()
            })
            .await?;
        Ok(())
    }

    fn schedule_next(ctx: &ModuleContext) {
        let delay_ms = ms_until_next_hour(0);
        tracing::info!("next time signal in {}s", delay_ms / 1000);
        ctx.later(
            std::time::Duration::from_millis(delay_ms),
            move |task_ctx| async move {
                if let Err(e) = Self::post(&task_ctx).await {
                    tracing::warn!(error = %e, "time-signal post failed");
                }
                // 再帰的に次回をスケジュール
                Self::schedule_next(&task_ctx);
            },
        );
    }
}

#[async_trait]
impl Module for TimeSignalModule {
    fn name(&self) -> &'static str {
        "time-signal"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        if !ctx.runtime.config.features.time_signal {
            return Ok(InstallOutcome::Disabled);
        }
        Self::schedule_next(ctx);
        Ok(InstallOutcome::Active)
    }
}
