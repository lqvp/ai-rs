//! ping モジュール。TS 版 `src/modules/ping/index.ts` の移植。
//! Phase 0 の骨格検証用: メンション → 投稿 → notes/show → 詳細レイテンシ返信。

use ai_core::{MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Instant;

/// 状態を持たない unit モジュール。可変状態が必要になった時点で
/// `Arc<State>` フィールドに分離する (設計書 §3.3 規約)。
pub struct PingModule;

impl PingModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

#[async_trait]
impl Module for PingModule {
    fn name(&self) -> &'static str {
        "ping"
    }

    async fn install(&self, _ctx: &ModuleContext) -> anyhow::Result<ai_core::InstallOutcome> {
        Ok(ai_core::InstallOutcome::Active)
    }

    async fn on_mention(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        let Some(text) = &msg.text else {
            return Ok(MentionResult::Pass);
        };
        if !text.contains("ping") {
            return Ok(MentionResult::Pass);
        }

        let start = Instant::now();

        // 1. 自分のノート作成 → Misskey 内部処理 + HTTPS RTT
        let posted = ctx
            .runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some("🏓 PONG!".to_string()),
                reply_id: Some(msg.id.clone()),
                ..Default::default()
            })
            .await?;

        let total_ms = start.elapsed().as_secs_f64() * 1000.0;

        // 2. 実際にノートが DB に書き込まれた時刻を取りに行く
        let detail = ctx.runtime.api.show_note(&posted.id).await?;
        let server_diff = detail
            .created_at
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|created| chrono::Utc::now().timestamp_millis() - created.timestamp_millis())
            .unwrap_or(0);

        // 詳細レイテンシ返信 (少し遅延させる TS 版の挙動は簡略化して即時)
        let reply = format!(
            "⏱️ **詳細レイテンシ**\n総時間: {total_ms:.2} ms\nサーバー時刻差: {server_diff} ms"
        );
        let note_id = msg.id.clone();
        let task_ctx = ctx.clone();
        ctx.spawn(async move {
            if let Err(e) = task_ctx
                .runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some(reply),
                    reply_id: Some(note_id.clone()),
                    ..Default::default()
                })
                .await
            {
                tracing::warn!(error = %e, "failed to reply ping details");
            }
        });

        Ok(MentionResult::Handled {
            reaction: Some("🏓".to_string()),
            immediate: true,
        })
    }
}
