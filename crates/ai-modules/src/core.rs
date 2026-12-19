//! core モジュール。TS 版 `src/modules/core/index.ts` の段階的移植。
//!
//! Phase 0 では `version` 応答と `setName` の入口のみ実装し、
//! 引継ぎ (transfer) / modules 一覧は Phase 1 で port する。

use ai_core::{MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::Arc;

/// 状態を持たない unit モジュール。可変状態が必要になった時点で
/// `Arc<State>` フィールドに分離する (設計書 §3.3 規約)。
pub struct CoreModule;

impl CoreModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

#[async_trait]
impl Module for CoreModule {
    fn name(&self) -> &'static str {
        "core"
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

        if text.contains("って呼んで") && !text.starts_with("って呼んで") {
            return self.set_name(ctx, msg, text).await;
        }

        if text.contains("バージョン") || text.contains("version") {
            let version = env!("CARGO_PKG_VERSION");
            ctx.runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some(format!("現在のバージョンは {version} です")),
                    reply_id: Some(msg.id.clone()),
                    ..Default::default()
                })
                .await?;
            return Ok(MentionResult::handled());
        }

        Ok(MentionResult::Pass)
    }

    async fn on_context_reply(
        &self,
        ctx: &ModuleContext,
        _key: Option<&str>,
        msg: &Message,
        data: Option<&serde_json::Value>,
    ) -> anyhow::Result<ai_core::ContextResult> {
        // 「さん付けした方がいいですか？」への返信処理
        let Some(data) = data else {
            return Ok(ai_core::ContextResult::Pass);
        };
        let Some(name) = data.get("name").and_then(|v| v.as_str()) else {
            return Ok(ai_core::ContextResult::Pass);
        };

        let text = msg.text.as_deref().unwrap_or("");
        let affirmative = text.contains("はい") || text.to_lowercase().contains("yes");
        let negative = text.contains("いいえ") || text.to_lowercase().contains("no");

        if !affirmative && !negative {
            ctx.runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some(ctx.runtime.serifs.get("core.yesOrNo", &[])),
                    reply_id: Some(msg.id.clone()),
                    ..Default::default()
                })
                .await?;
            return Ok(ai_core::ContextResult::handled());
        }

        let final_name = if affirmative {
            format!("{name}さん")
        } else {
            name.to_string()
        };

        // friends に呼び名を保存
        if let Some(mut friend) = ctx.runtime.store.get_friend(&msg.user_id).await? {
            friend.name = Some(final_name.clone());
            save_friend_name(ctx, &msg.user_id, &final_name).await?;
        } else {
            save_friend_name(ctx, &msg.user_id, &final_name).await?;
        }

        ctx.runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(
                    ctx.runtime
                        .serifs
                        .get("core.setNameOk", &[("name", &final_name)]),
                ),
                reply_id: Some(msg.id.clone()),
                ..Default::default()
            })
            .await?;
        Ok(ai_core::ContextResult::handled())
    }
}

impl CoreModule {
    async fn set_name(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
        text: &str,
    ) -> anyhow::Result<MentionResult> {
        // TS 版: /^[\s\S]*?([^\s]+?)って呼んで/
        let Some(pos) = text.find("って呼んで") else {
            return Ok(MentionResult::Pass);
        };
        let prefix = &text[..pos];
        let Some(name) = prefix.split_whitespace().last() else {
            return Ok(MentionResult::Pass);
        };
        if name.is_empty() || name.chars().count() > 10 {
            ctx.runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some("お名前が長すぎます…10文字以内でお願いします".to_string()),
                    reply_id: Some(msg.id.clone()),
                    ..Default::default()
                })
                .await?;
            return Ok(MentionResult::handled());
        }

        let titles = ["さん", "くん", "君", "ちゃん", "様", "先生"];
        let with_san = titles.iter().any(|t| name.ends_with(t));

        if with_san {
            save_friend_name(ctx, &msg.user_id, name).await?;
            ctx.runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some(ctx.runtime.serifs.get("core.setNameOk", &[("name", name)])),
                    reply_id: Some(msg.id.clone()),
                    ..Default::default()
                })
                .await?;
        } else {
            // 「さん付けした方がいいですか？」と聞いて返信待ちコンテキストを登録
            let reply = ctx
                .runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some(ctx.runtime.serifs.get("core.san", &[])),
                    reply_id: Some(msg.id.clone()),
                    ..Default::default()
                })
                .await?;
            // NOTE: subscribe_reply は Bot 経由で呼ぶ必要があるため、
            // ここでは直接 store に書く簡易実装。Phase 1 で Runtime 側の API に統一する。
            let doc = ai_store::models::ContextDoc {
                module: "core".to_string(),
                key: Some(msg.user_id.clone()),
                is_chat: msg.is_chat,
                target_id: reply.id,
                data: Some(serde_json::json!({"name": name})),
                created_at: chrono::Utc::now().timestamp_millis(),
                expires_at: Some(chrono::Utc::now().timestamp_millis() + 30 * 24 * 3600 * 1000),
            };
            ctx.runtime.store.save_context(&doc).await?;
        }
        Ok(MentionResult::handled())
    }
}

async fn save_friend_name(ctx: &ModuleContext, user_id: &str, name: &str) -> anyhow::Result<()> {
    ctx.runtime.store.set_friend_name(user_id, name).await?;
    Ok(())
}
