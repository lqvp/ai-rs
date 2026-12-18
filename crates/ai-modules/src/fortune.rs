//! fortune モジュール。TS 版 `src/modules/fortune/index.ts` の移植。
//! 日付+ユーザーIDでシードした決定論的なおみくじ。

use ai_core::capability::{
    Capability, CapabilityExecutionContext, CapabilityResult, CapabilityRisk,
};
use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use rand::Rng;
use serde_json::json;
use std::sync::Arc;

use crate::util::{today_key, SeededRng};
use crate::vocabulary::gen_item;

/// TS 版 blessing 配列と同一。
pub const BLESSING: &[&str] = &[
    "藍吉",
    "ヨタ吉",
    "ゼタ吉",
    "エクサ吉",
    "ペタ吉",
    "テラ吉",
    "ギガ吉",
    "メガ吉",
    "キロ吉",
    "ヘクト吉",
    "デカ吉",
    "デシ吉",
    "センチ吉",
    "ミリ吉",
    "マイクロ吉",
    "ナノ吉",
    "ピコ吉",
    "フェムト吉",
    "アト吉",
    "ゼプト吉",
    "ヨクト吉",
    "超吉",
    "大大吉",
    "大吉",
    "吉",
    "中吉",
    "小吉",
    "凶",
    "大凶",
];

const CANONICAL_FORTUNE_COMMANDS: &[&str] = &[
    "占",
    "占い",
    "うらな",
    "うらない",
    "運勢",
    "今日の運勢",
    "おみくじ",
];

/// TS 版 isCanonicalFortuneCommand: 末尾の終端記号を除いた完全一致。
pub fn is_canonical_fortune_command(text: &str) -> bool {
    let normalized = text
        .trim()
        .trim_end_matches(['！', '!', '。', '.', '〜', 'ー', '?', '？']);
    CANONICAL_FORTUNE_COMMANDS.contains(&normalized)
}

pub struct FortuneResult {
    pub omikuji: String,
    pub lucky_item: String,
    pub text: String,
    pub cw: String,
}

/// 日付+ユーザーIDで決定論的に引く。同日中は同じ結果 (再起動しても変わらない)。
pub fn draw_fortune(user_id: &str, friend_name: Option<&str>) -> FortuneResult {
    let seed = format!("{}@{}", today_key(), user_id);
    let mut rng = SeededRng::from_seed(&seed);
    let omikuji = BLESSING[rng.random_range(0..BLESSING.len())].to_string();
    let lucky_item = gen_item(&mut rng);
    let text = format!("**{omikuji}🎉**\nラッキーアイテム: {lucky_item}");
    let cw = match friend_name {
        Some(name) => format!("私が今日の{name}の運勢を占いました..."),
        None => "私が今日のあなたの運勢を占いました...".to_string(),
    };
    FortuneResult {
        omikuji,
        lucky_item,
        text,
        cw,
    }
}

pub struct FortuneDrawCapability;

#[async_trait]
impl Capability for FortuneDrawCapability {
    fn name(&self) -> &'static str {
        "fortune_draw"
    }

    fn risk(&self) -> CapabilityRisk {
        CapabilityRisk::Read
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {},
            "required": [],
        })
    }

    async fn execute(
        &self,
        ctx: &CapabilityExecutionContext,
        _args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let result = draw_fortune(&ctx.user_id, ctx.friend_name.as_deref());
        let mut res = CapabilityResult::ok(format!(
            "今日の運勢は{}、ラッキーアイテムは{}です。",
            result.omikuji, result.lucky_item
        ));
        res.data = Some(json!({
            "omikuji": result.omikuji,
            "luckyItem": result.lucky_item,
        }));
        Ok(res)
    }
}

pub struct FortuneModule;

impl FortuneModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

#[async_trait]
impl Module for FortuneModule {
    fn name(&self) -> &'static str {
        "fortune"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        ctx.runtime
            .capabilities
            .register(Arc::new(FortuneDrawCapability))
            .await;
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
        let config = &ctx.runtime.config;
        let extracted = crate::util::extracted_text(text);
        if !crate::util::passes_orchestrator_gate(
            config,
            &extracted,
            is_canonical_fortune_command(&extracted),
        ) {
            return Ok(MentionResult::Pass);
        }

        // TS 版 msg.includes(['占', 'うらな', '運勢', 'おみくじ'])
        if !["占", "うらな", "運勢", "おみくじ"]
            .iter()
            .any(|k| text.contains(k))
        {
            return Ok(MentionResult::Pass);
        }

        // friend name は store の friends から引く (未登録なら None)
        let friend_name = ctx
            .runtime
            .store
            .get_friend(&msg.user_id)
            .await
            .ok()
            .flatten()
            .and_then(|f| f.name);

        let result = draw_fortune(&msg.user_id, friend_name.as_deref());
        ctx.runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(result.text),
                cw: Some(result.cw),
                reply_id: Some(msg.id.clone()),
                ..Default::default()
            })
            .await?;

        Ok(MentionResult::handled())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fortune_is_deterministic_same_day() {
        let a = draw_fortune("user1", None);
        let b = draw_fortune("user1", None);
        assert_eq!(a.omikuji, b.omikuji);
        assert_eq!(a.lucky_item, b.lucky_item);
    }

    #[test]
    fn fortune_differs_by_user() {
        // 同じ日に別ユーザーなら (高確率で) 違う結果。
        // 決定論なので稀に一致し得るが、omikuji と item の両方が一致する確率は低い。
        let results: Vec<_> = (0..20)
            .map(|i| {
                let f = draw_fortune(&format!("user{i}"), None);
                (f.omikuji, f.lucky_item)
            })
            .collect();
        let unique: std::collections::HashSet<_> = results.iter().collect();
        assert!(unique.len() > 1);
    }

    #[test]
    fn canonical_commands() {
        assert!(is_canonical_fortune_command("占い"));
        assert!(is_canonical_fortune_command("今日の運勢"));
        assert!(is_canonical_fortune_command("おみくじ！"));
        assert!(!is_canonical_fortune_command("占ってほしい"));
    }
}
