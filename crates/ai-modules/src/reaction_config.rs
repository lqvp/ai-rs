//! reaction-config モジュール。TS 版 `src/modules/reaction-config/index.ts` の移植。
//! ユーザー毎の自動リアクション on/off 設定。

use ai_core::{Friend, InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::Arc;

pub const MODULE_KEY: &str = "reaction-config";

/// 自動リアクションが有効か (デフォルト true)。emoji-react からも使う共通判定。
pub async fn is_reaction_enabled(friend: &mut Friend) -> bool {
    friend
        .get_per_modules_data(MODULE_KEY)
        .await
        .ok()
        .and_then(|d| {
            d.get("autoReactionEnabled")
                .and_then(serde_json::Value::as_bool)
        })
        != Some(false)
}

pub struct ReactionConfigModule;

impl ReactionConfigModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

#[async_trait]
impl Module for ReactionConfigModule {
    fn name(&self) -> &'static str {
        "reaction-config"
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
        if !crate::util::msg_includes(text, &["reaction"]) {
            return Ok(MentionResult::Pass);
        }

        let extracted = crate::util::extracted_text(text).to_lowercase();

        // friend をロード。TS 版はメッセージ受信時に friend が作られるため
        // msg.friend が必ず存在する。未登録ならここで作成する (Devin Review 指摘:
        // 新規利用者が reaction off できない問題)。
        let mut friend = match ai_core::Friend::load(&ctx.runtime.store, &msg.user_id).await? {
            Some(f) => f,
            None => {
                ai_core::Friend::create(
                    &ctx.runtime.store,
                    ai_store::models::FriendUser {
                        id: msg.user_id.clone(),
                        username: msg.username.clone(),
                        host: msg.host.clone(),
                        name: None,
                        birthday: None,
                    },
                )
                .await?
            }
        };

        // 状態確認
        if extracted.contains("status") {
            let enabled = is_reaction_enabled(&mut friend).await;
            let text = format!(
                "リアクション機能: {}",
                if enabled { "有効" } else { "無効" }
            );
            crate::util::reply_note(ctx, msg, text, None).await?;
            return Ok(MentionResult::handled());
        }

        // 設定変更 - 単語単位での判定
        let words: Vec<&str> = extracted.split_whitespace().collect();

        const ENABLE_WORDS: &[&str] = &["true", "on", "enable", "オン"];
        if words.iter().any(|w| ENABLE_WORDS.contains(w)) {
            let mut data = friend.get_per_modules_data(MODULE_KEY).await?;
            data["autoReactionEnabled"] = serde_json::json!(true);
            friend.set_per_modules_data(MODULE_KEY, data).await?;
            crate::util::reply_note(
                ctx,
                msg,
                "リアクション機能を有効にしました".to_string(),
                None,
            )
            .await?;
            return Ok(MentionResult::handled());
        }

        const DISABLE_WORDS: &[&str] = &["false", "off", "disable", "オフ"];
        if words.iter().any(|w| DISABLE_WORDS.contains(w)) {
            let mut data = friend.get_per_modules_data(MODULE_KEY).await?;
            data["autoReactionEnabled"] = serde_json::json!(false);
            friend.set_per_modules_data(MODULE_KEY, data).await?;
            crate::util::reply_note(
                ctx,
                msg,
                "リアクション機能を無効にしました".to_string(),
                None,
            )
            .await?;
            return Ok(MentionResult::handled());
        }

        Ok(MentionResult::Pass)
    }
}
