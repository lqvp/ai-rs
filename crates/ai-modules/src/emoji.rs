//! emoji モジュール。TS 版 `src/modules/emoji/index.ts` の移植。
//! 「顔文字/絵文字/emoji/福笑い」メンションにランダムな手+顔の組み合わせを返す。

use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use rand::RngExt;
use std::sync::Arc;

// 配列要素は (前, 後) のペアまたは単一 (両側同じ) — TS parity
const HANDS: &[&[&str]] = &[
    &["👏"],
    &["👍"],
    &["👎"],
    &["👊"],
    &["✊"],
    &["🤛", "🤜"],
    &["🤜", "🤛"],
    &["🤞"],
    &["✌"],
    &["🤟"],
    &["🤘"],
    &["👌"],
    &["👈"],
    &["👉"],
    &["👈", "👉"],
    &["👉", "👈"],
    &["👆"],
    &["👇"],
    &["☝"],
    &["✋", "🤚"],
    &["🖐"],
    &["🖖"],
    &["👋"],
    &["🤙"],
    &["💪"],
    &["💪", "✌"],
    &["🖕"],
];

const FACES: &[&str] = &[
    "😀", "😃", "😄", "😁", "😆", "😅", "😂", "🤣", "☺️", "😊", "😇", "🙂", "🙃", "😉", "😌", "😍",
    "🥰", "😘", "😗", "😙", "😚", "😋", "😛", "😝", "😜", "🤪", "🤨", "🧐", "🤓", "😎", "🤩", "🥳",
    "😏", "😒", "😞", "😔", "😟", "😕", "🙁", "☹️", "😣", "😖", "😫", "😩", "🥺", "😢", "😭", "😤",
    "😠", "😡", "🤬", "🤯", "😳", "😱", "😨", "😰", "😥", "😓", "🤗", "🤔", "🤭", "🤫", "🤥", "😶",
    "😐", "😑", "😬", "🙄", "😯", "😦", "😧", "😮", "😲", "😴", "🤤", "😪", "😵", "🤐", "🥴", "🤢",
    "🤮", "🤧", "😷", "🤒", "🤕", "🤑", "🤠", "🗿", "🤖", "👽",
];

pub struct EmojiModule;

impl EmojiModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

#[async_trait]
impl Module for EmojiModule {
    fn name(&self) -> &'static str {
        "emoji"
    }

    async fn install(&self, _ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        // TS 版は features フラグを持たず常に有効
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
        if !crate::util::msg_includes(text, &["顔文字", "絵文字", "emoji", "福笑い"]) {
            return Ok(MentionResult::Pass);
        }
        // ThreadRng は Send でないため await の前に使い切る
        let emoji = {
            let mut rng = rand::rng();
            let hand = HANDS[rng.random_range(0..HANDS.len())];
            let face = FACES[rng.random_range(0..FACES.len())];
            let (left, right) = if hand.len() == 2 {
                (hand[0], hand[1])
            } else {
                (hand[0], hand[0])
            };
            format!("{left}{face}{right}")
        };
        let reply = ctx
            .runtime
            .serifs
            .get("emoji.suggest", &[("emoji", &emoji)]);
        crate::util::reply_note(ctx, msg, reply, None).await?;
        Ok(MentionResult::Handled {
            reaction: None,
            immediate: false,
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn tables_consistent() {
        assert_eq!(super::HANDS.len(), 27);
        assert_eq!(super::FACES.len(), 90);
    }
}
