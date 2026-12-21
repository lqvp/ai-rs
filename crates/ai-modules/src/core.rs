//! core モジュール。TS 版 `src/modules/core/index.ts` の移植。
//! 記憶引継ぎ・呼び名設定・modules 一覧・version 応答を処理する。

use ai_core::{
    ContextResult, Friend, InstallOutcome, MentionResult, Message, Module, ModuleContext,
};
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
        Ok(InstallOutcome::Active)
    }

    async fn on_mention(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        let Some(raw_text) = &msg.text else {
            return Ok(MentionResult::Pass);
        };
        let local_host = ctx
            .runtime
            .config
            .server
            .host
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .split('/')
            .next()
            .unwrap_or("");
        let text =
            strip_leading_bot_mention(raw_text, ctx.runtime.bot_username.as_deref(), local_host);

        if self.transfer_begin(ctx, msg, text).await? {
            return Ok(MentionResult::handled());
        }
        if self.transfer_end(ctx, msg, text).await? {
            return Ok(MentionResult::handled());
        }
        if text.contains("って呼んで") && !text.starts_with("って呼んで") {
            return self.set_name(ctx, msg, text).await;
        }
        if self.modules(ctx, msg, text).await? {
            return Ok(MentionResult::handled());
        }
        if self.version(ctx, msg, text).await? {
            return Ok(MentionResult::handled());
        }

        Ok(MentionResult::Pass)
    }

    async fn on_context_reply(
        &self,
        ctx: &ModuleContext,
        key: Option<&str>,
        msg: &Message,
        data: Option<&serde_json::Value>,
    ) -> anyhow::Result<ai_core::ContextResult> {
        // 「さん付けした方がいいですか？」への返信処理
        let Some(data) = data else {
            return Ok(ContextResult::Pass);
        };
        let Some(name) = data.get("name").and_then(|v| v.as_str()) else {
            return Ok(ContextResult::Pass);
        };
        if key != Some(msg.user_id.as_str()) {
            return Ok(ContextResult::Pass);
        }

        let text = msg.text.as_deref().unwrap_or("");
        let affirmative = text.contains("はい");
        let negative = text.contains("いいえ");

        if !affirmative && !negative {
            let reply = ctx
                .runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some(ctx.runtime.serifs.get("core.yesOrNo", &[])),
                    reply_id: Some(msg.id.clone()),
                    ..Default::default()
                })
                .await?;
            save_name_confirmation_context(ctx, msg, name, &reply.id).await?;
            return Ok(ContextResult::handled());
        }

        let final_name = if affirmative {
            format!("{name}さん")
        } else {
            name.to_string()
        };

        save_friend_name(ctx, &msg.user_id, &final_name).await?;
        if let Some(key) = key {
            ctx.runtime
                .store
                .remove_contexts_by_key("core", key)
                .await?;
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
        Ok(ContextResult::handled())
    }
}

impl CoreModule {
    async fn load_friend(
        ctx: &ModuleContext,
        msg: &Message,
    ) -> Result<Option<Friend>, ai_store::StoreError> {
        if let Some(friend) = Friend::load(&ctx.runtime.store, &msg.user_id).await? {
            return Ok(Some(friend));
        }
        Friend::create(
            &ctx.runtime.store,
            ai_store::models::FriendUser {
                id: msg.user_id.clone(),
                username: msg.username.clone(),
                host: msg.host.clone(),
                name: None,
                birthday: msg.birthday.clone(),
            },
        )
        .await
        .map(Some)
    }

    /// 記憶引継ぎの合言葉を発行する (TS 版 transferBegin)。
    async fn transfer_begin(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
        text: &str,
    ) -> anyhow::Result<bool> {
        if !ai_core::text::includes_normalized(text, &["引継", "引き継ぎ", "引越", "引っ越し"])
        {
            return Ok(false);
        }
        let Some(mut friend) = Self::load_friend(ctx, msg).await? else {
            return Ok(false);
        };
        let code = friend.generate_transfer_code().await?;
        let text = ctx
            .runtime
            .serifs
            .get("core.transferCode", &[("code", &code)]);
        ctx.runtime
            .api
            .create_note(direct_reply_note(msg, text))
            .await?;
        Ok(true)
    }

    /// 合言葉で記憶を引き継ぐ (TS 版 transferEnd)。合言葉は使い捨て。
    async fn transfer_end(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
        text: &str,
    ) -> anyhow::Result<bool> {
        let Some(code) = extract_transfer_code(text) else {
            return Ok(false);
        };
        if !transfer_note_is_private(
            msg.visibility.as_deref(),
            &msg.visible_user_ids,
            ctx.runtime.self_user_id.as_deref(),
            &msg.user_id,
        ) {
            ctx.runtime.store.revoke_transfer_code(code).await?;
            let text = ctx.runtime.serifs.get("core.transferNeedDirect", &[]);
            ctx.runtime
                .api
                .create_note(direct_reply_note(msg, text))
                .await?;
            return Ok(true);
        }
        let Some(mut friend) = Self::load_friend(ctx, msg).await? else {
            return Ok(false);
        };
        let succeeded = friend.transfer_memory(code).await?;
        let text = if succeeded {
            let name = friend.name().map_or_else(String::new, |n| format!("、{n}"));
            ctx.runtime
                .serifs
                .get("core.transferDone", &[("name", &name)])
        } else {
            ctx.runtime.serifs.get("core.transferFailed", &[])
        };
        ctx.runtime
            .api
            .create_note(direct_reply_note(msg, text))
            .await?;
        Ok(true)
    }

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
        if name.is_empty() || name.encode_utf16().count() > 10 {
            ctx.runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some(ctx.runtime.serifs.get("core.tooLong", &[])),
                    reply_id: Some(msg.id.clone()),
                    ..Default::default()
                })
                .await?;
            return Ok(MentionResult::handled());
        }
        if !safe_for_interpolate(name) {
            ctx.runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some(ctx.runtime.serifs.get("core.invalidName", &[])),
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
            save_name_confirmation_context(ctx, msg, name, &reply.id).await?;
        }
        Ok(MentionResult::handled())
    }

    /// 登録モジュール名の一覧を返す (TS 版 modules)。
    async fn modules(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
        text: &str,
    ) -> anyhow::Result<bool> {
        if !crate::util::or_match(text, &["modules"]) {
            return Ok(false);
        }
        let names = ctx
            .runtime
            .module_states
            .lock()
            .unwrap()
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>()
            .join("\n");
        ctx.runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(format!("```\n{names}\n```")),
                reply_id: Some(msg.id.clone()),
                ..Default::default()
            })
            .await?;
        Ok(true)
    }

    /// バージョン応答 (TS 版 version)。
    async fn version(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
        text: &str,
    ) -> anyhow::Result<bool> {
        if !crate::util::or_match(text, &["v", "version", "バージョン"]) {
            return Ok(false);
        }
        let version = env!("CARGO_PKG_VERSION");
        ctx.runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(format!("```\nv{version}\n```")),
                reply_id: Some(msg.id.clone()),
                ..Default::default()
            })
            .await?;
        Ok(true)
    }
}

fn direct_reply_note(msg: &Message, text: String) -> ai_misskey::CreateNote {
    let mut extra = serde_json::Map::new();
    extra.insert(
        "visibleUserIds".to_string(),
        serde_json::json!([msg.user_id]),
    );
    ai_misskey::CreateNote {
        text: Some(text),
        reply_id: Some(msg.id.clone()),
        visibility: Some("specified".to_string()),
        extra,
        ..Default::default()
    }
}

fn transfer_note_is_private(
    visibility: Option<&str>,
    visible_user_ids: &[String],
    bot_user_id: Option<&str>,
    sender_user_id: &str,
) -> bool {
    if visibility != Some("specified") {
        return false;
    }
    let Some(bot_user_id) = bot_user_id else {
        return false;
    };
    !visible_user_ids.is_empty()
        && visible_user_ids.iter().any(|id| id == bot_user_id)
        && visible_user_ids
            .iter()
            .all(|id| id == bot_user_id || id == sender_user_id)
}

fn strip_leading_bot_mention<'a>(
    text: &'a str,
    bot_username: Option<&str>,
    local_host: &str,
) -> &'a str {
    let Some(bot_username) = bot_username else {
        return text;
    };
    let (mentions, rest) = ai_core::mentions::scan_leading_mentions(text);
    let Some((username, host)) = mentions.first() else {
        return text;
    };
    let is_bot = username.eq_ignore_ascii_case(bot_username)
        && host
            .as_deref()
            .is_none_or(|h| h.eq_ignore_ascii_case(local_host));
    if is_bot {
        rest
    } else {
        text
    }
}

fn extract_transfer_code(text: &str) -> Option<&str> {
    let inner = text.strip_prefix('「')?.strip_suffix('」')?;
    if inner.len() == 32 && inner.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(inner)
    } else {
        None
    }
}

fn safe_for_interpolate(text: &str) -> bool {
    const INVALID_CHARS: &[char] = &['@', '#', '*', ':', '(', ')', '[', ']', ' ', '　'];
    !text.chars().any(|c| INVALID_CHARS.contains(&c))
}

async fn save_name_confirmation_context(
    ctx: &ModuleContext,
    msg: &Message,
    name: &str,
    reply_id: &str,
) -> anyhow::Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    let target_id = if msg.is_chat {
        msg.user_id.clone()
    } else {
        reply_id.to_string()
    };
    let doc = ai_store::models::ContextDoc {
        module: "core".to_string(),
        key: Some(msg.user_id.clone()),
        is_chat: msg.is_chat,
        target_id,
        data: Some(serde_json::json!({"name": name})),
        created_at: now,
        expires_at: Some(now + 30 * 24 * 3600 * 1000),
    };
    ctx.runtime.store.save_context(&doc).await?;
    Ok(())
}

async fn save_friend_name(ctx: &ModuleContext, user_id: &str, name: &str) -> anyhow::Result<()> {
    ctx.runtime.store.set_friend_name(user_id, name).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        extract_transfer_code, safe_for_interpolate, strip_leading_bot_mention,
        transfer_note_is_private,
    };

    #[test]
    fn transfer_code_uses_inner_quoted_text() {
        let code = "0123456789abcdef0123456789abcdef";
        assert_eq!(extract_transfer_code(&format!("「{code}」")), Some(code));
        assert_eq!(extract_transfer_code("「」"), None);
        assert_eq!(extract_transfer_code("「こんにちは」"), None);
        assert_eq!(extract_transfer_code("「abcdef"), None);
        assert_eq!(extract_transfer_code("abcdef」"), None);
    }

    #[test]
    fn strips_leading_bot_mention_before_command_matching() {
        assert_eq!(
            strip_leading_bot_mention("@ai modules", Some("ai"), "example.com"),
            "modules"
        );
        assert_eq!(
            strip_leading_bot_mention("@ai@example.com version", Some("ai"), "example.com"),
            "version"
        );
        assert_eq!(
            strip_leading_bot_mention("@ai@other.example version", Some("ai"), "example.com"),
            "@ai@other.example version"
        );
        assert_eq!(
            strip_leading_bot_mention("version", Some("ai"), "example.com"),
            "version"
        );
    }

    #[test]
    fn transfer_note_must_be_direct_to_bot_only() {
        let bot = Some("bot");
        assert!(transfer_note_is_private(
            Some("specified"),
            &["bot".to_string()],
            bot,
            "sender"
        ));
        assert!(transfer_note_is_private(
            Some("specified"),
            &["bot".to_string(), "sender".to_string()],
            bot,
            "sender"
        ));
        assert!(!transfer_note_is_private(
            Some("specified"),
            &["bot".to_string(), "other".to_string()],
            bot,
            "sender"
        ));
        assert!(!transfer_note_is_private(
            Some("public"),
            &["bot".to_string()],
            bot,
            "sender"
        ));
        assert!(!transfer_note_is_private(
            Some("specified"),
            &[],
            bot,
            "sender"
        ));
        assert!(!transfer_note_is_private(
            Some("specified"),
            &["sender".to_string()],
            bot,
            "sender"
        ));
        assert!(!transfer_note_is_private(
            Some("specified"),
            &[],
            None,
            "sender"
        ));
    }

    #[test]
    fn interpolate_safety_matches_ts_charset() {
        assert!(safe_for_interpolate("れい"));
        assert!(!safe_for_interpolate("れい@example.com"));
        assert!(!safe_for_interpolate("れい ちゃん"));
        assert!(!safe_for_interpolate("れい　ちゃん"));
    }
}
