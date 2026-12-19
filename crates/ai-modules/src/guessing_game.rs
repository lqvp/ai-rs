//! guessing-game モジュール。TS 版 `src/modules/guessing-game/index.ts` の移植。
//! 0~100 の数当てゲーム。返信コンテキストで進行する。

use ai_core::{ContextResult, InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

const MODULE_KEY: &str = "guessingGame";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GameState {
    secret: i64,
    tries: Vec<i64>,
    is_ended: bool,
    started_at: i64,
    ended_at: Option<i64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct GamesData {
    #[serde(default)]
    games: HashMap<String, GameState>,
}

pub struct GuessingGameModule;

impl GuessingGameModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    fn serif(ctx: &ModuleContext, key: &str, vars: &[(&str, &str)]) -> String {
        ctx.runtime.serifs.get(&format!("guessingGame.{key}"), vars)
    }

    async fn load_games(ctx: &ModuleContext) -> GamesData {
        ctx.get_data().await.ok().flatten().unwrap_or_default()
    }

    /// コンテキストの購読 (core.rs と同じく store 直接書き込み)。
    async fn subscribe(ctx: &ModuleContext, msg: &Message, target_id: &str) {
        let now = chrono::Utc::now().timestamp_millis();
        let doc = ai_store::models::ContextDoc {
            module: MODULE_KEY.to_string(),
            key: Some(msg.user_id.clone()),
            is_chat: msg.is_chat,
            target_id: target_id.to_string(),
            data: None,
            created_at: now,
            expires_at: Some(now + 30 * 24 * 3600 * 1000),
        };
        if let Err(e) = ctx.runtime.store.save_context(&doc).await {
            tracing::warn!(error = %e, "guessing-game: failed to subscribe");
        }
    }

    /// 購読解除。key はユーザー id (TS 版 unsubscribeReply 相当)。
    async fn unsubscribe(ctx: &ModuleContext, key: Option<&str>, _is_chat: bool) {
        let Some(key) = key else { return };
        if let Err(e) = ctx
            .runtime
            .store
            .remove_contexts_by_key(MODULE_KEY, key)
            .await
        {
            tracing::warn!(error = %e, "guessing-game: failed to unsubscribe");
        }
    }
}

#[async_trait]
impl Module for GuessingGameModule {
    fn name(&self) -> &'static str {
        MODULE_KEY
    }

    async fn install(&self, _ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        Ok(InstallOutcome::Active)
    }

    async fn on_mention(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        let Some(text) = &msg.text else {
            return Ok(MentionResult::Pass);
        };
        if !crate::util::msg_includes(text, &["数当て", "数あて"]) {
            return Ok(MentionResult::Pass);
        }

        let games = Self::load_games(ctx).await;
        let in_progress = games.games.get(&msg.user_id).is_some_and(|g| !g.is_ended);
        if in_progress {
            crate::util::reply_note(ctx, msg, Self::serif(ctx, "started", &[]), None).await?;
            return Ok(MentionResult::handled());
        }

        use rand::Rng;
        let secret = rand::rng().random_range(0..100i64);
        let mut games = games;
        games.games.insert(
            msg.user_id.clone(),
            GameState {
                secret,
                tries: Vec::new(),
                is_ended: false,
                started_at: chrono::Utc::now().timestamp_millis(),
                ended_at: None,
            },
        );
        ctx.set_data(&games).await?;

        let reply =
            crate::util::reply_note(ctx, msg, Self::serif(ctx, "started", &[]), None).await?;
        // チャットならユーザー id、ノートなら返信ノート id を購読 (TS parity)
        let target = if msg.is_chat {
            msg.user_id.clone()
        } else {
            reply.id
        };
        Self::subscribe(ctx, msg, &target).await;
        Ok(MentionResult::handled())
    }

    async fn on_context_reply(
        &self,
        ctx: &ModuleContext,
        key: Option<&str>,
        msg: &Message,
        _data: Option<&serde_json::Value>,
    ) -> anyhow::Result<ContextResult> {
        let Some(text) = msg.text.clone() else {
            return Ok(ContextResult::Pass);
        };

        let mut games = Self::load_games(ctx).await;
        let Some(game) = games.games.get_mut(&msg.user_id).filter(|g| !g.is_ended) else {
            Self::unsubscribe(ctx, key, msg.is_chat).await;
            return Ok(ContextResult::handled());
        };

        if text.contains("やめ") {
            game.is_ended = true;
            game.ended_at = Some(chrono::Utc::now().timestamp_millis());
            crate::util::reply_note(ctx, msg, Self::serif(ctx, "cancel", &[]), None).await?;
            Self::unsubscribe(ctx, key, msg.is_chat).await;
            let _ = ctx.set_data(&games).await;
            return Ok(ContextResult::handled());
        }

        // 最初に出現する数字列を推測値とする (TS 版 /[0-9]+/ 相当)
        let extracted = crate::util::extracted_text(&text);
        let digits: String = extracted
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let has_digits_before = extracted.chars().any(|c| c.is_ascii_digit());

        if !has_digits_before {
            let reply =
                crate::util::reply_note(ctx, msg, Self::serif(ctx, "nan", &[]), None).await?;
            Self::subscribe(ctx, msg, &reply.id).await;
            return Ok(ContextResult::handled());
        }

        if digits.len() > 3 {
            return Ok(ContextResult::handled());
        }

        let g: i64 = digits.parse().unwrap_or(0);
        let firsttime = !game.tries.contains(&g);
        game.tries.push(g);

        let num = g.to_string();
        let (text, end) = if game.secret < g {
            let key = if firsttime { "less" } else { "lessAgain" };
            (Self::serif(ctx, key, &[("num", &num)]), false)
        } else if game.secret > g {
            let key = if firsttime { "grater" } else { "graterAgain" };
            (Self::serif(ctx, key, &[("num", &num)]), false)
        } else {
            let tries = game.tries.len().to_string();
            (Self::serif(ctx, "congrats", &[("tries", &tries)]), true)
        };

        if end {
            game.is_ended = true;
            game.ended_at = Some(chrono::Utc::now().timestamp_millis());
            Self::unsubscribe(ctx, key, msg.is_chat).await;
        }
        let _ = ctx.set_data(&games).await;

        let reply = crate::util::reply_note(ctx, msg, text, None).await?;
        if !end {
            Self::subscribe(ctx, msg, &reply.id).await;
        }
        Ok(ContextResult::handled())
    }
}
