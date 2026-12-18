//! sleep-report モジュール。TS 版 `src/modules/sleep-report/index.ts` の移植。
//! 前回稼働時刻との差分 = スリープ時間として起動時に報告する。

use ai_core::{InstallOutcome, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::Arc;

pub struct SleepReportModule;

impl SleepReportModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

#[async_trait]
impl Module for SleepReportModule {
    fn name(&self) -> &'static str {
        "sleepReport"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        // 前回の last_waking_at との差分を計算。
        // 定期書き込みは install_all 完了後に開始されるため、ここで読む値は
        // 前回のプロセスが書いたものになる (TS 版の lastSleepedAt 相当)。
        let now = chrono::Utc::now().timestamp_millis();
        let last: Option<i64> = ctx
            .runtime
            .store
            .get_meta("last_waking_at")
            .await
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok());

        if let Some(last) = last {
            let sleep_ms = now - last;
            let sleep_hours = sleep_ms as f64 / 1000.0 / 60.0 / 60.0;

            // 0.1 時間 (6 分) 未満は報告しない (TS 版と同じ)
            if sleep_hours >= 0.1 {
                let text = if sleep_hours >= 1.0 {
                    format!(
                        "んぅ、{}時間くらい寝ちゃってたみたいです",
                        sleep_hours.round() as i64
                    )
                } else {
                    ctx.runtime.serifs.get("sleepReport.reportUtatane", &[])
                };
                if let Err(e) = ctx
                    .runtime
                    .api
                    .create_note(ai_misskey::CreateNote {
                        text: Some(text),
                        ..Default::default()
                    })
                    .await
                {
                    tracing::warn!(error = %e, "sleep report post failed");
                }
            }
        }
        Ok(InstallOutcome::Active)
    }
}
