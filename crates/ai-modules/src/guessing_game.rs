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

        use rand::RngExt;
        let secret = rand::rng().random_range(0..100i64);
        let now = chrono::Utc::now().timestamp_millis();
        let user_id = msg.user_id.clone();
        // 並行して走る他ユーザー・他ノートの更新を消さないよう、
        // 進行中判定と挿入をストアスレッド上で不可分に行う
        let inserted = ctx
            .update_data::<GamesData, bool, _>(move |cur| {
                let mut data = cur.unwrap_or_default();
                let in_progress = data.games.get(&user_id).is_some_and(|g| !g.is_ended);
                if !in_progress {
                    data.games.insert(
                        user_id,
                        GameState {
                            secret,
                            tries: Vec::new(),
                            is_ended: false,
                            started_at: now,
                            ended_at: None,
                        },
                    );
                }
                (data, !in_progress)
            })
            .await?;
        if !inserted {
            crate::util::reply_note(ctx, msg, Self::serif(ctx, "started", &[]), None).await?;
            return Ok(MentionResult::handled());
        }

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
        if key != Some(msg.user_id.as_str()) {
            return Ok(ContextResult::Pass);
        }

        let Some(text) = msg.text.clone() else {
            return Ok(ContextResult::Pass);
        };

        if text.contains("やめ") {
            // 終了フラグを先に不可分更新してから通知する
            let now = chrono::Utc::now().timestamp_millis();
            let user_id = msg.user_id.clone();
            let existed = ctx
                .update_data::<GamesData, bool, _>(move |cur| {
                    let mut data = cur.unwrap_or_default();
                    let mut found = false;
                    if let Some(game) = data.games.get_mut(&user_id).filter(|g| !g.is_ended) {
                        game.is_ended = true;
                        game.ended_at = Some(now);
                        found = true;
                    }
                    (data, found)
                })
                .await?;
            crate::util::reply_note(ctx, msg, Self::serif(ctx, "cancel", &[]), None).await?;
            Self::unsubscribe(ctx, key, msg.is_chat).await;
            if !existed {
                tracing::debug!("guessing-game: cancel for missing game");
            }
            return Ok(ContextResult::handled());
        }

        let games = Self::load_games(ctx).await;
        if games.games.get(&msg.user_id).is_none_or(|g| g.is_ended) {
            Self::unsubscribe(ctx, key, msg.is_chat).await;
            return Ok(ContextResult::handled());
        }

        // 最初に出現する数字列を推測値とする (TS 版 /[0-9]+/ 相当)
        let extracted = crate::util::extracted_text(&text);
        let digits: String = extracted
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(char::is_ascii_digit)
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

        // 回答の記録と結果判定を不可分に行う (並行ノート処理での更新消失を防ぐ)
        let now = chrono::Utc::now().timestamp_millis();
        let user_id = msg.user_id.clone();
        let outcome = ctx
            .update_data::<GamesData, Option<(bool, i8, usize)>, _>(move |cur| {
                let mut data = cur.unwrap_or_default();
                let result =
                    if let Some(game) = data.games.get_mut(&user_id).filter(|g2| !g2.is_ended) {
                        let firsttime = !game.tries.contains(&g);
                        game.tries.push(g);
                        // cmp: -1=secret smaller (less), 0=hit, 1=secret bigger (grater)
                        let cmp = if game.secret < g {
                            -1i8
                        } else {
                            i8::from(game.secret > g)
                        };
                        let end = cmp == 0;
                        if end {
                            game.is_ended = true;
                            game.ended_at = Some(now);
                        }
                        Some((firsttime, cmp, game.tries.len()))
                    } else {
                        None
                    };
                (data, result)
            })
            .await?;

        let Some((firsttime, cmp, tries)) = outcome else {
            // ゲームが既に終わっていた/消えていた場合はコンテキストを閉じる
            Self::unsubscribe(ctx, key, msg.is_chat).await;
            return Ok(ContextResult::handled());
        };

        let end = cmp == 0;
        let num = g.to_string();
        let text = if cmp == -1 {
            let key = if firsttime { "less" } else { "lessAgain" };
            Self::serif(ctx, key, &[("num", &num)])
        } else if cmp == 1 {
            let key = if firsttime { "grater" } else { "graterAgain" };
            Self::serif(ctx, key, &[("num", &num)])
        } else {
            Self::serif(ctx, "congrats", &[("tries", &tries.to_string())])
        };

        if end {
            Self::unsubscribe(ctx, key, msg.is_chat).await;
        }

        let reply = crate::util::reply_note(ctx, msg, text, None).await?;
        if !end {
            Self::subscribe(ctx, msg, &reply.id).await;
        }
        Ok(ContextResult::handled())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_core::{Runtime, Serifs};
    use ai_misskey::{ApiClient, StreamingClient};

    #[tokio::test]
    async fn only_the_owner_can_clean_up_guessing_game_subscriptions() {
        let config = ai_config::load_str(include_str!("../../../example.config.toml")).unwrap();
        let handle = ai_store::open_in_memory().unwrap();
        let api =
            ApiClient::new("http://127.0.0.1:0/api", "test".to_string().into(), None).unwrap();
        let stream = StreamingClient::connect("ws://127.0.0.1:0", "test", None);
        let serifs = Serifs::load(&config.bot.memory_dir);
        let runtime = Runtime::new(
            Arc::new(config),
            handle.store.clone(),
            api,
            stream,
            serifs,
            tokio_util::sync::CancellationToken::new(),
        );
        let ctx = ModuleContext::new(runtime, MODULE_KEY);
        let module = GuessingGameModule::new();
        let owner = Message {
            id: "reply".into(),
            user_id: "owner".into(),
            username: "player".into(),
            host: None,
            birthday: None,
            text: Some("50".into()),
            is_chat: false,
            reply_id: Some("game-note".into()),
            quote_id: None,
            visibility: None,
            visible_user_ids: vec![],
            raw: serde_json::Value::Null,
        };
        let targets = ["game-note", "hint-note"];
        for target in targets {
            GuessingGameModule::subscribe(&ctx, &owner, target).await;
        }
        let matched = handle
            .store
            .find_contexts("game-note", false)
            .await
            .unwrap();
        let key = matched[0].key.as_deref();
        let mut other = owner.clone();
        other.user_id = "other".into();
        assert!(matches!(
            module
                .on_context_reply(&ctx, key, &other, None)
                .await
                .unwrap(),
            ContextResult::Pass
        ));
        assert!(matches!(
            module
                .on_context_reply(&ctx, None, &owner, None)
                .await
                .unwrap(),
            ContextResult::Pass
        ));
        for target in targets {
            assert_eq!(
                handle
                    .store
                    .find_contexts(target, false)
                    .await
                    .unwrap()
                    .len(),
                1
            );
        }

        // An owner can still clear every subscription for a stale game.
        assert!(matches!(
            module
                .on_context_reply(&ctx, key, &owner, None)
                .await
                .unwrap(),
            ContextResult::Handled { .. }
        ));
        for target in targets {
            assert!(handle
                .store
                .find_contexts(target, false)
                .await
                .unwrap()
                .is_empty());
        }
        handle.shutdown().await;
    }
}
