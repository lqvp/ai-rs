//! dice モジュール。TS 版 `src/modules/dice/index.ts` の移植。
//! nDm 形式のダイスロール。mention フック + capability 登録。

use ai_core::capability::{
    Capability, CapabilityExecutionContext, CapabilityResult, CapabilityRisk,
};
use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use rand::Rng;
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiceSpec {
    pub times: u32,
    pub sides: u32,
}

/// TS 版 parseDiceSpec と同一のルール: 1〜10 個、2〜1000 面。
pub fn parse_dice_spec(text: &str) -> Option<DiceSpec> {
    // ([0-9]+)[dD]([0-9]+)
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'd' || bytes[i] == b'D') {
                let times_str = &text[start..i];
                let d_pos = i;
                i += 1;
                let num_start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if num_start < i {
                    let sides_str = &text[num_start..i];
                    if let (Ok(times), Ok(sides)) =
                        (times_str.parse::<u32>(), sides_str.parse::<u32>())
                    {
                        let _ = d_pos;
                        if (1..=10).contains(&times) && (2..=1000).contains(&sides) {
                            return Some(DiceSpec { times, sides });
                        }
                        return None;
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

/// TS 版 isCanonicalDiceCommand: `/^[0-9]+[dD][0-9]+\s*(?:を?振って)?[！!。.〜ー]*$/`
pub fn is_canonical_dice_command(text: &str) -> bool {
    let t = text.trim();
    let bytes = t.as_bytes();
    let mut i = 0;
    // [0-9]+
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        return false;
    }
    // [dD]
    if i >= bytes.len() || (bytes[i] != b'd' && bytes[i] != b'D') {
        return false;
    }
    i += 1;
    // [0-9]+
    let digit_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == digit_start {
        return false;
    }
    // 残りは空白 + 任意で「を?振って」+ 終端記号のみ
    let rest = t[i..].trim();
    // TS 正規表現 `(?:を?振って)?` — 「振って」→「を」の順で剥がす
    let rest = rest.strip_suffix("振って").unwrap_or(rest);
    let rest = rest.strip_suffix('を').unwrap_or(rest);
    rest.chars()
        .all(|c| matches!(c, '！' | '!' | '。' | '.' | '〜' | 'ー'))
}

pub fn roll_dice(spec: DiceSpec) -> Vec<u32> {
    let mut rng = rand::rng();
    (0..spec.times)
        .map(|_| rng.random_range(1..=spec.sides))
        .collect()
}

pub struct DiceRollCapability;

#[async_trait]
impl Capability for DiceRollCapability {
    fn name(&self) -> &'static str {
        "dice_roll"
    }

    fn risk(&self) -> CapabilityRisk {
        CapabilityRisk::Read
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "times": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 10,
                    "description": "振るダイスの個数",
                },
                "sides": {
                    "type": "integer",
                    "minimum": 2,
                    "maximum": 1000,
                    "description": "ダイスの面数",
                },
            },
            "required": ["times", "sides"],
        })
    }

    async fn execute(
        &self,
        _ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let times = args.get("times").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let sides = args.get("sides").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let spec = DiceSpec { times, sides };
        let results = roll_dice(spec);
        let total: u32 = results.iter().sum();
        let joined = results
            .iter()
            .map(|r| r.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let mut result = CapabilityResult::ok(format!(
            "{times}d{sides}の出目は {joined} です。合計は{total}です。"
        ));
        result.data = Some(json!({
            "times": times,
            "sides": sides,
            "results": results,
            "total": total,
        }));
        Ok(result)
    }
}

pub struct DiceModule;

impl DiceModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

#[async_trait]
impl Module for DiceModule {
    fn name(&self) -> &'static str {
        "dice"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        ctx.runtime
            .capabilities
            .register(Arc::new(DiceRollCapability))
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
            is_canonical_dice_command(&extracted),
        ) {
            return Ok(MentionResult::Pass);
        }

        let Some(spec) = parse_dice_spec(text) else {
            return Ok(MentionResult::Pass);
        };

        let results = roll_dice(spec);
        let joined = results
            .iter()
            .map(|r| r.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let done = ctx
            .runtime
            .serifs
            .get("dice.done", &[("res", joined.as_str())]);
        ctx.runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(done),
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
    fn parses_valid_specs() {
        assert_eq!(
            parse_dice_spec("2d6振って"),
            Some(DiceSpec { times: 2, sides: 6 })
        );
        assert_eq!(
            parse_dice_spec("1D100"),
            Some(DiceSpec {
                times: 1,
                sides: 100
            })
        );
    }

    #[test]
    fn rejects_out_of_range() {
        assert_eq!(parse_dice_spec("11d6"), None);
        assert_eq!(parse_dice_spec("2d1"), None);
        assert_eq!(parse_dice_spec("2d1001"), None);
        assert_eq!(parse_dice_spec("サイコロ"), None);
    }

    #[test]
    fn canonical_commands() {
        assert!(is_canonical_dice_command("2d6"));
        assert!(is_canonical_dice_command("2d6振って"));
        assert!(is_canonical_dice_command("2d6を振って"));
        assert!(is_canonical_dice_command("2d6!"));
        assert!(!is_canonical_dice_command("2d6の結果を教えて"));
        assert!(!is_canonical_dice_command("d6"));
    }

    #[test]
    fn rolls_within_range() {
        let results = roll_dice(DiceSpec {
            times: 10,
            sides: 6,
        });
        assert_eq!(results.len(), 10);
        assert!(results.iter().all(|&r| (1..=6).contains(&r)));
    }
}
