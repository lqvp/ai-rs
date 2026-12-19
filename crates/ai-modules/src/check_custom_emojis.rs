//! check-custom-emojis モジュール。TS 版 `src/modules/check-custom-emojis/index.ts` の移植。
//! 毎日 23 時に新着カスタム絵文字をまとめて投稿する。

use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use ai_misskey::EmojiInfo;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::Mutex;

const EMOJI_PAGE_SIZE: u32 = 100;
const DEFAULT_NOTE_TEXT_LIMIT: u64 = 3000;

#[derive(Debug, Default, Serialize, Deserialize)]
struct CheckEmojisData {
    #[serde(default)]
    last_posted: Option<String>,
    #[serde(default)]
    last_emoji_id: Option<String>,
}

pub struct CheckCustomEmojisModule {
    /// 投稿処理の重複防止 (TS 版 `posting` フィールド相当)
    posting: Arc<Mutex<bool>>,
}

impl CheckCustomEmojisModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            posting: Arc::new(Mutex::new(false)),
        })
    }

    fn serif(ctx: &ModuleContext, key: &str, vars: &[(&str, &str)]) -> String {
        ctx.runtime
            .serifs
            .get(&format!("checkCustomEmojis.{key}"), vars)
    }

    /// 絵文字リストをノート本文の文字数制限に収まるよう分割する (TS 版 groupEmojiTexts)。
    fn group_emoji_texts(
        ctx: &ModuleContext,
        server_name: &str,
        emojis: &[EmojiInfo],
        max_length: usize,
    ) -> anyhow::Result<Vec<String>> {
        let entries: Vec<String> = emojis
            .iter()
            .map(|e| Self::serif(ctx, "emojiOnce", &[("emoji", &e.name)]))
            .collect();
        let num = emojis.len().to_string();
        let announcement = |text: &str| {
            Self::serif(
                ctx,
                "postOnce",
                &[("server", server_name), ("num", &num), ("text", text)],
            )
        };
        let fits = |text: &str| text.chars().count() <= max_length;

        let full = announcement(&entries.join(" "));
        if fits(&full) {
            return Ok(vec![full]);
        }

        let mut notes = Vec::new();
        let mut text = String::new();
        let mut first = true;
        for entry in &entries {
            let next = if text.is_empty() {
                entry.clone()
            } else {
                format!("{text} {entry}")
            };
            let formatted = if first {
                format!("{}\n続きは返信にあります。", announcement(&next))
            } else {
                next.clone()
            };
            if fits(&formatted) {
                text = next;
            } else {
                let note = if first {
                    format!("{}\n続きは返信にあります。", announcement(&text))
                } else {
                    text.clone()
                };
                if !fits(&note) || !fits(entry) {
                    anyhow::bail!("emoji announcement exceeds the note text limit");
                }
                notes.push(note);
                first = false;
                text = entry.clone();
            }
        }
        notes.push(if first {
            format!("{}\n続きは返信にあります。", announcement(&text))
        } else {
            text
        });
        Ok(notes)
    }

    async fn fetch_new_emojis(
        ctx: &ModuleContext,
        last_id: Option<&str>,
    ) -> anyhow::Result<Vec<EmojiInfo>> {
        if last_id.is_none() {
            // 初回は既存の全絵文字を告知せず、最新の 5 件だけを対象にする (TS parity)
            let mut newest = ctx.runtime.api.admin_emoji_list(5, None).await?;
            newest.reverse();
            return Ok(newest);
        }

        let mut emojis = Vec::new();
        let mut since_id = last_id.unwrap().to_string();
        loop {
            let page = ctx
                .runtime
                .api
                .admin_emoji_list(EMOJI_PAGE_SIZE, Some(&since_id))
                .await?;
            let page_len = page.len();
            emojis.extend(page.iter().cloned());
            if page_len < EMOJI_PAGE_SIZE as usize {
                return Ok(emojis);
            }
            let next_id = page.last().map(|e| e.id.clone()).unwrap_or_default();
            if next_id == since_id {
                anyhow::bail!("emoji pagination did not advance");
            }
            since_id = next_id;
        }
    }

    async fn save_cursor(ctx: &ModuleContext, id: &str) {
        let mut data: CheckEmojisData = ctx.get_data().await.ok().flatten().unwrap_or_default();
        data.last_emoji_id = Some(id.to_string());
        if let Err(e) = ctx.set_data(&data).await {
            tracing::warn!(error = %e, "check-custom-emojis: failed to save cursor");
        }
    }

    async fn post_new_emojis(ctx: &ModuleContext) -> anyhow::Result<()> {
        tracing::info!("start to check custom emojis");
        let data: CheckEmojisData = ctx.get_data().await?.unwrap_or_default();
        let emojis = Self::fetch_new_emojis(ctx, data.last_emoji_id.as_deref()).await?;
        if emojis.is_empty() {
            tracing::info!("no custom emojis added");
            return Ok(());
        }

        let server_name = ctx
            .runtime
            .config
            .server
            .name
            .clone()
            .unwrap_or_else(|| "このサーバー".to_string());
        let size = emojis.len();

        if !ctx.runtime.config.features.check_emojis_at_once {
            // 一気に投稿しない ver: 概要 + 各絵文字を個別投稿
            let num = size.to_string();
            let text = Self::serif(ctx, "post", &[("server", &server_name), ("num", &num)]);
            ctx.runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some(text),
                    ..Default::default()
                })
                .await?;
            for emoji in &emojis {
                let text = Self::serif(ctx, "emojiPost", &[("emoji", &emoji.name)]);
                ctx.runtime
                    .api
                    .create_note(ai_misskey::CreateNote {
                        text: Some(text),
                        ..Default::default()
                    })
                    .await?;
                Self::save_cursor(ctx, &emoji.id).await;
            }
        } else {
            let limit = ctx
                .runtime
                .api
                .meta()
                .await
                .ok()
                .and_then(|m| m.max_note_text_length)
                .unwrap_or(DEFAULT_NOTE_TEXT_LIMIT) as usize;
            let texts = Self::group_emoji_texts(ctx, &server_name, &emojis, limit)?;
            let mut iter = texts.into_iter();
            let first = iter.next().unwrap_or_default();
            let announcement = ctx
                .runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some(first),
                    ..Default::default()
                })
                .await?;
            for reply in iter {
                ctx.runtime
                    .api
                    .create_note(ai_misskey::CreateNote {
                        text: Some(reply),
                        reply_id: Some(announcement.id.clone()),
                        visibility: announcement.visibility.clone(),
                        ..Default::default()
                    })
                    .await?;
            }
            if let Some(last) = emojis.last() {
                Self::save_cursor(ctx, &last.id).await;
            }
        }
        tracing::info!("check custom emojis finished");
        Ok(())
    }

    /// 重複投稿防止つきの投稿トリガ (TS 版 `posting ??=`)。
    async fn post(ctx: &ModuleContext, posting: &Arc<Mutex<bool>>) {
        {
            let mut guard = posting.lock().unwrap();
            if *guard {
                return;
            }
            *guard = true;
        }
        if let Err(e) = Self::post_new_emojis(ctx).await {
            tracing::warn!(error = %e, "check-custom-emojis: post failed");
        }
        *posting.lock().unwrap() = false;
    }

    async fn time_check(ctx: &ModuleContext, posting: &Arc<Mutex<bool>>) {
        if crate::util::zoned_parts().hour != 23 {
            return;
        }
        let date = crate::util::today_key();
        let mut data: CheckEmojisData = ctx.get_data().await.ok().flatten().unwrap_or_default();
        if data.last_posted.as_deref() == Some(date.as_str()) {
            return;
        }
        data.last_posted = Some(date);
        let _ = ctx.set_data(&data).await;

        tracing::info!("time to check custom emojis!");
        Self::post(ctx, posting).await;
    }
}

#[async_trait]
impl Module for CheckCustomEmojisModule {
    fn name(&self) -> &'static str {
        "checkCustomEmojis"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        if !ctx.runtime.config.features.check_emojis {
            return Ok(InstallOutcome::Disabled);
        }
        // 3 分毎に時刻チェック (23 時台に 1 日 1 回投稿)。immediate 相当として
        // 起動直後にも 1 回回す。
        let posting = Arc::clone(&self.posting);
        let first_ctx = ctx.clone();
        let first_posting = Arc::clone(&posting);
        ctx.spawn(async move {
            Self::time_check(&first_ctx, &first_posting).await;
        });
        ctx.every(std::time::Duration::from_secs(180), move |task_ctx| {
            let posting = Arc::clone(&posting);
            async move {
                Self::time_check(&task_ctx, &posting).await;
            }
        });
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
        if !crate::util::msg_includes(
            text,
            &[
                "カスタム絵文字チェック",
                "カスタムえもじチェック",
                "カスタムえもじを調べて",
                "カスタムえもじを確認",
            ],
        ) {
            return Ok(MentionResult::Pass);
        }

        // master 以外からの要求は無視 (handled 扱い、TS parity)
        let is_master = msg.username == ctx.runtime.config.bot.master.clone().unwrap_or_default()
            && msg.host.is_none();
        if !is_master {
            tracing::info!("check custom emojis requested but not master");
            return Ok(MentionResult::handled());
        }
        tracing::info!("check custom emojis requested");

        Self::post(ctx, &Arc::clone(&self.posting)).await;
        Ok(MentionResult::handled_with_reaction("like"))
    }
}
