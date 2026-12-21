//! kazutori モジュール。TS 版 `src/modules/kazutori/index.ts` の移植。
//! 0~100 の数取りゲーム。最大のユニークな数字を取った人が勝ち。

use ai_core::{ContextResult, InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const MODULE_KEY: &str = "kazutori";
const LIMIT_MINUTES: i64 = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Vote {
    user_id: String,
    username: String,
    host: Option<String>,
    number: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Game {
    votes: Vec<Vote>,
    is_ended: bool,
    started_at: i64,
    post_id: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct KazutoriData {
    /// 直近のゲーム。TS 版はコレクション末尾を recentGame とみなすが、
    /// 実質同時に存在するのは 1 件なので単一スロットで表現する
    #[serde(default)]
    recent_game: Option<Game>,
}

pub struct KazutoriModule;

impl KazutoriModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    fn serif(ctx: &ModuleContext, key: &str, vars: &[(&str, &str)]) -> String {
        ctx.runtime.serifs.get(&format!("kazutori.{key}"), vars)
    }

    fn acct(username: &str, host: &Option<String>) -> String {
        match host {
            Some(host) => format!("@{username}@{host}"),
            None => format!("@{username}"),
        }
    }

    async fn load(ctx: &ModuleContext) -> KazutoriData {
        ctx.get_data().await.ok().flatten().unwrap_or_default()
    }

    async fn subscribe(ctx: &ModuleContext, post_id: &str) {
        let now = chrono::Utc::now().timestamp_millis();
        let doc = ai_store::models::ContextDoc {
            module: MODULE_KEY.to_string(),
            key: None,
            is_chat: false,
            target_id: post_id.to_string(),
            data: None,
            created_at: now,
            expires_at: Some(now + 30 * 24 * 3600 * 1000),
        };
        if let Err(e) = ctx.runtime.store.save_context(&doc).await {
            tracing::warn!(error = %e, "kazutori: failed to subscribe");
        }
    }

    async fn unsubscribe(ctx: &ModuleContext, post_id: &str) {
        if let Err(e) = ctx
            .runtime
            .store
            .remove_context(MODULE_KEY, None, post_id)
            .await
        {
            tracing::warn!(error = %e, "kazutori: failed to unsubscribe");
        }
    }

    /// 終了すべきゲームがないかチェック (TS 版 crawleGameEnd)
    async fn crawl_game_end(ctx: &ModuleContext) {
        let mut data = Self::load(ctx).await;
        let Some(game) = data.recent_game.as_mut().filter(|g| !g.is_ended) else {
            return;
        };
        let now = chrono::Utc::now().timestamp_millis();
        if now - game.started_at < 1000 * 60 * LIMIT_MINUTES {
            return;
        }
        let mut game = game.clone();
        Self::finish(ctx, &mut game).await;
        if let Some(slot) = data.recent_game.as_mut() {
            *slot = game;
        }
        let _ = ctx.set_data(&data).await;
    }

    /// ゲームを終わらせる (TS 版 finish)
    async fn finish(ctx: &ModuleContext, game: &mut Game) {
        game.is_ended = true;
        tracing::info!("kazutori game finished");

        // お流れ
        if game.votes.len() <= 1 {
            let _ = ctx
                .runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some(Self::serif(ctx, "onagare", &[])),
                    renote_id: Some(game.post_id.clone()),
                    ..Default::default()
                })
                .await;
            Self::unsubscribe(ctx, &game.post_id).await;
            return;
        }

        let mut results: Vec<String> = Vec::new();
        let mut winner: Option<&Vote> = None;

        for i in (0..=100).rev() {
            let users: Vec<&Vote> = game.votes.iter().filter(|x| x.number == i).collect();
            if users.len() == 1 {
                let u = users[0];
                let acct = Self::acct(&u.username, &u.host);
                if winner.is_none() {
                    winner = Some(u);
                    let icon = if i == 100 { "💯" } else { "🎉" };
                    results.push(format!("{icon} **{i}**: $[jelly {acct}]"));
                } else {
                    results.push(format!("➖ {i}: {acct}"));
                }
            } else if users.len() > 1 {
                let accts: Vec<String> = users
                    .iter()
                    .map(|u| Self::acct(&u.username, &u.host))
                    .collect();
                results.push(format!("❌ {i}: {}", accts.join(" ")));
            }
        }

        // 勝者の呼び名を friends から引く (TS 版 lookupFriend)
        let winner_name = if let Some(w) = winner {
            match ai_core::Friend::load(&ctx.runtime.store, &w.user_id).await {
                Ok(Some(f)) => f.name().map(std::string::ToString::to_string),
                _ => None,
            }
        } else {
            None
        };

        let tail = if let Some(w) = winner {
            let acct = Self::acct(&w.username, &w.host);
            // TS 版: 呼び名があれば `userさん(name)`、なければ `userさん`
            let user = match &winner_name {
                Some(name) => format!("{acct}さん({name})"),
                None => format!("{acct}さん"),
            };
            Self::serif(ctx, "finishWithWinner", &[("user", &user)])
        } else {
            Self::serif(ctx, "finishWithNoWinner", &[])
        };

        let text = format!("{}\n\n{}", results.join("\n"), tail);
        let _ = ctx
            .runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(text),
                cw: Some(Self::serif(ctx, "finish", &[])),
                renote_id: Some(game.post_id.clone()),
                ..Default::default()
            })
            .await;
        Self::unsubscribe(ctx, &game.post_id).await;
    }
}

#[async_trait]
impl Module for KazutoriModule {
    fn name(&self) -> &'static str {
        MODULE_KEY
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        // 1 秒毎に終了チェック (TS 版 every(1000, crawleGameEnd, { immediate: true }))
        let first_ctx = ctx.clone();
        ctx.spawn(async move {
            Self::crawl_game_end(&first_ctx).await;
        });
        ctx.every(
            std::time::Duration::from_secs(1),
            move |task_ctx| async move {
                Self::crawl_game_end(&task_ctx).await;
            },
        );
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
        if !crate::util::msg_includes(text, &["数取り"]) {
            return Ok(MentionResult::Pass);
        }

        let data = Self::load(ctx).await;
        if let Some(game) = &data.recent_game {
            if !game.is_ended {
                // 現在アクティブなゲームがある (TS 版は renote 付きで返信)
                crate::util::reply_note_with(
                    ctx,
                    msg,
                    Self::serif(ctx, "alreadyStarted", &[]),
                    Some(serde_json::json!({ "renoteId": game.post_id })),
                )
                .await?;
                return Ok(MentionResult::handled());
            }
            // 直近のゲームから 1 時間経っていない場合
            let now = chrono::Utc::now().timestamp_millis();
            if now - game.started_at < 1000 * 60 * 60 {
                crate::util::reply_note(ctx, msg, Self::serif(ctx, "matakondo", &[]), None).await?;
                return Ok(MentionResult::handled());
            }
        }

        let minutes = LIMIT_MINUTES.to_string();
        let post = ctx
            .runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(Self::serif(ctx, "intro", &[("minutes", &minutes)])),
                ..Default::default()
            })
            .await?;

        let mut data = data;
        data.recent_game = Some(Game {
            votes: Vec::new(),
            is_ended: false,
            started_at: chrono::Utc::now().timestamp_millis(),
            post_id: post.id.clone(),
        });
        ctx.set_data(&data).await?;

        Self::subscribe(ctx, &post.id).await;
        tracing::info!("new kazutori game started");
        Ok(MentionResult::handled())
    }

    async fn on_context_reply(
        &self,
        ctx: &ModuleContext,
        _key: Option<&str>,
        msg: &Message,
        _data: Option<&serde_json::Value>,
    ) -> anyhow::Result<ContextResult> {
        let Some(text) = msg.text.clone() else {
            return Ok(ContextResult::handled_with_reaction("hmm"));
        };

        let extracted = crate::util::extracted_text(&text);
        let digits: String = extracted
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(char::is_ascii_digit)
            .collect();
        if digits.is_empty() {
            return Ok(ContextResult::handled_with_reaction("hmm"));
        }
        let num: i64 = match digits.parse() {
            Ok(n) => n,
            Err(_) => return Ok(ContextResult::handled_with_reaction("hmm")),
        };
        if !(0..=100).contains(&num) {
            return Ok(ContextResult::handled_with_reaction("confused"));
        }

        // 重複チェックと投票記録を不可分に行う (並行投票の消失防止)
        let user_id = msg.user_id.clone();
        let username = msg.username.clone();
        let host = msg.host.clone();
        let outcome = ctx
            .update_data::<KazutoriData, u8, _>(move |cur| {
                let mut data = cur.unwrap_or_default();
                let Some(game) = data.recent_game.as_mut().filter(|g| !g.is_ended) else {
                    return (data, 0u8); // ゲームなし
                };
                if game.votes.iter().any(|x| x.user_id == user_id) {
                    return (data, 1u8); // 重複
                }
                tracing::info!("voted {num} by {user_id}");
                game.votes.push(Vote {
                    user_id,
                    username,
                    host,
                    number: num,
                });
                (data, 2u8)
            })
            .await?;
        return Ok(match outcome {
            0 => ContextResult::handled(),
            1 => ContextResult::handled_with_reaction("confused"),
            _ => ContextResult::handled_with_reaction("like"),
        });
    }
}
