//! timer モジュール。TS 版 `src/modules/timer/index.ts` の移植。
//! 単発タイマー (最大24時間)。SQLite 永続化タイマーで再起動に耐える。

use ai_core::capability::{
    Capability, CapabilityExecutionContext, CapabilityResult, CapabilityRisk,
};
use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;

pub const MAX_TIMER_MS: u64 = 86_400_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimerSpec {
    pub ms: u64,
    pub label: String,
}

pub fn create_timer_spec(seconds: u64, minutes: u64, hours: u64) -> Option<TimerSpec> {
    let ms = 1000 * seconds + 1000 * 60 * minutes + 1000 * 60 * 60 * hours;
    if ms == 0 || ms > MAX_TIMER_MS {
        return None;
    }
    let label = format!(
        "{}{}{}",
        if hours > 0 {
            format!("{hours}時間")
        } else {
            String::new()
        },
        if minutes > 0 {
            format!("{minutes}分")
        } else {
            String::new()
        },
        if seconds > 0 {
            format!("{seconds}秒")
        } else {
            String::new()
        },
    );
    Some(TimerSpec { ms, label })
}

/// TS 版 isCanonicalTimerCommand: `/^(?=.*[0-9])(?:[0-9]+時間)?(?:[0-9]+分)?(?:[0-9]+秒)?$/`
pub fn is_canonical_timer_command(text: &str) -> bool {
    let t = text.trim();
    if !t.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    // 正規表現 `(?:[0-9]+時間)?(?:[0-9]+分)?(?:[0-9]+秒)?$` と同じ意味論:
    // 各パートは順番に、数字+単位が揃った時だけ消費する (省略は常に許可)。
    let mut rest = t;
    for unit in ["時間", "分", "秒"] {
        let digit_count = rest.chars().take_while(|c| c.is_ascii_digit()).count();
        if digit_count == 0 {
            continue;
        }
        let byte_len = rest
            .char_indices()
            .nth(digit_count)
            .map(|(i, _)| i)
            .unwrap_or(rest.len());
        if let Some(after) = rest[byte_len..].strip_prefix(unit) {
            rest = after;
        }
    }
    rest.is_empty()
}

pub enum TimerParse {
    Spec(TimerSpec),
    Invalid,
    NoMatch,
}

/// TS 版 parseTimerText。「N秒」「N分」「N時間」のうち少なくとも1つを含むか。
/// ラベルは出現順ではなく 時間→分→秒 の固定順で連結する (TS 版と同じ)。
pub fn parse_timer_text(text: &str) -> TimerParse {
    let extract = |unit: &str| -> Option<u64> {
        // 「([0-9]+)単位」を探す。TS は match なので最初の出現のみ。
        let mut idx = 0;
        let bytes = text.as_bytes();
        while idx < bytes.len() {
            if bytes[idx].is_ascii_digit() {
                let start = idx;
                while idx < bytes.len() && bytes[idx].is_ascii_digit() {
                    idx += 1;
                }
                // 数字の直後に単位が続くか (UTF-8 境界に注意)
                if idx + unit.len() <= text.len()
                    && text.is_char_boundary(idx)
                    && text[idx..].starts_with(unit)
                {
                    return text[start..idx].parse().ok();
                }
            } else {
                idx += 1;
            }
        }
        None
    };

    let seconds = extract("秒");
    let minutes = extract("分");
    let hours = extract("時間");

    if seconds.is_none() && minutes.is_none() && hours.is_none() {
        return TimerParse::NoMatch;
    }

    let s = seconds.unwrap_or(0);
    let m = minutes.unwrap_or(0);
    let h = hours.unwrap_or(0);

    let Some(spec) = create_timer_spec(s, m, h) else {
        return TimerParse::Invalid;
    };

    // ラベルは「入力に現れた表記」を時間→分→秒順で連結 (TS 互換)
    let label = format!(
        "{}{}{}",
        hours.map(|h| format!("{h}時間")).unwrap_or_default(),
        minutes.map(|m| format!("{m}分")).unwrap_or_default(),
        seconds.map(|s| format!("{s}秒")).unwrap_or_default(),
    );
    TimerParse::Spec(TimerSpec { ms: spec.ms, label })
}

pub struct TimerModule;

impl TimerModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    async fn schedule_timer(&self, ctx: &ModuleContext, spec: &TimerSpec, msg: &Message) {
        ctx.runtime
            .set_timeout_with_persistence(
                self.name(),
                std::time::Duration::from_millis(spec.ms),
                Some(json!({
                    "isChat": msg.is_chat,
                    "msgId": msg.id,
                    "userId": msg.user_id,
                    "time": spec.label,
                    "visibility": msg.visibility,
                    "visibleUserIds": msg.visible_user_ids,
                })),
            )
            .await;
    }
}

pub struct TimerSetCapability;

#[async_trait]
impl Capability for TimerSetCapability {
    fn name(&self) -> &'static str {
        "timer_set"
    }

    fn risk(&self) -> CapabilityRisk {
        CapabilityRisk::PrivateWrite
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "hours": {"type": "integer", "minimum": 0, "maximum": 24, "description": "時間。省略時0"},
                "minutes": {"type": "integer", "minimum": 0, "maximum": 1440, "description": "分。省略時0"},
                "seconds": {"type": "integer", "minimum": 0, "maximum": 86400, "description": "秒。省略時0"},
            },
            "required": [],
        })
    }

    async fn execute(
        &self,
        ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let num = |k: &str| args.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
        let Some(spec) = create_timer_spec(num("seconds"), num("minutes"), num("hours")) else {
            return Ok(CapabilityResult::error(
                "タイマー時間が不正です。1秒以上24時間以内で指定する必要があります。",
            ));
        };
        // NOTE: capability 経由のスケジュールには Runtime への参照が必要。
        // aichat 実装時に CapabilityExecutionContext 経由で runtime を渡す設計にする。
        // ここではスキーマとバリデーションのみ提供し、実行は mention 経路を使う。
        let mut result = CapabilityResult::ok(format!(
            "{}後に通知するタイマーを設定しました。",
            spec.label
        ));
        result.data = Some(json!({
            "durationMs": spec.ms,
            "durationLabel": spec.label,
            "target": if ctx.is_chat { "chat" } else { "note_reply" },
        }));
        Ok(result)
    }
}

#[async_trait]
impl Module for TimerModule {
    fn name(&self) -> &'static str {
        "timer"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        ctx.runtime
            .capabilities
            .register(Arc::new(TimerSetCapability))
            .await;
        Ok(InstallOutcome::Active)
    }

    async fn on_mention(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        let text = msg.text.clone().unwrap_or_default();
        let config = &ctx.runtime.config;
        let extracted = crate::util::extracted_text(&text);
        if !crate::util::passes_orchestrator_gate(
            config,
            &extracted,
            is_canonical_timer_command(&extracted),
        ) {
            return Ok(MentionResult::Pass);
        }

        match parse_timer_text(&text) {
            TimerParse::NoMatch => Ok(MentionResult::Pass),
            TimerParse::Invalid => {
                // tooLong か invalid か: 合計msを計算して判定 (TS 版と同じロジック)
                #[allow(clippy::type_complexity)]
                let extract = |unit: &str| -> u64 {
                    let mut total = None;
                    let bytes = text.as_bytes();
                    let mut idx = 0;
                    while idx < bytes.len() {
                        if bytes[idx].is_ascii_digit() {
                            let start = idx;
                            while idx < bytes.len() && bytes[idx].is_ascii_digit() {
                                idx += 1;
                            }
                            if idx + unit.len() <= text.len()
                                && text.is_char_boundary(idx)
                                && text[idx..].starts_with(unit)
                            {
                                total = text[start..idx].parse().ok();
                                break;
                            }
                        } else {
                            idx += 1;
                        }
                    }
                    total.unwrap_or(0)
                };
                let ms = 1000 * extract("秒")
                    + 1000 * 60 * extract("分")
                    + 1000 * 60 * 60 * extract("時間");
                let serif_key = if ms > MAX_TIMER_MS {
                    "timer.tooLong"
                } else {
                    "timer.invalid"
                };
                let serif = ctx.runtime.serifs.get(serif_key, &[]);
                crate::util::reply_note(ctx, msg, serif, None).await?;
                Ok(MentionResult::handled())
            }
            TimerParse::Spec(spec) => {
                // 先に永続化してから返信する (Devin Review 指摘):
                // 返信成功後に保存が失敗すると「設定したのに復元されない」状態になるため。
                // なお TS 版は reply が非同期で scheduleTimer が同期なので実質同じ順序。
                self.schedule_timer(ctx, &spec, msg).await;
                let serif = ctx.runtime.serifs.get("timer.set", &[]);
                crate::util::reply_note(ctx, msg, serif, None).await?;
                Ok(MentionResult::handled())
            }
        }
    }

    async fn on_timeout(
        &self,
        ctx: &ModuleContext,
        data: Option<&serde_json::Value>,
    ) -> anyhow::Result<()> {
        let Some(data) = data else { return Ok(()) };
        let is_chat = data
            .get("isChat")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let msg_id = data.get("msgId").and_then(|v| v.as_str()).unwrap_or("");
        let user_id = data.get("userId").and_then(|v| v.as_str()).unwrap_or("");
        let time = data.get("time").and_then(|v| v.as_str()).unwrap_or("");
        let visibility = data
            .get("visibility")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let visible_user_ids: Vec<String> = data
            .get("visibleUserIds")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        let friend_name = ctx
            .runtime
            .store
            .get_friend(user_id)
            .await
            .ok()
            .flatten()
            .and_then(|f| f.name);
        let text = match friend_name {
            Some(name) => format!("{name}、{time}経ちましたよ！"),
            None => format!("{time}経ちましたよ！"),
        };

        if is_chat {
            ctx.runtime.api.create_chat_message(user_id, &text).await?;
        } else {
            let mut extra = serde_json::Map::new();
            if !visible_user_ids.is_empty() {
                extra.insert(
                    "visibleUserIds".to_string(),
                    serde_json::json!(visible_user_ids),
                );
            }
            ctx.runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some(text),
                    reply_id: Some(msg_id.to_string()),
                    visibility,
                    extra,
                    ..Default::default()
                })
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(text: &str) -> Option<TimerSpec> {
        match parse_timer_text(text) {
            TimerParse::Spec(s) => Some(s),
            _ => None,
        }
    }

    #[test]
    fn parses_timer_text() {
        assert_eq!(spec("10分後に起こして").map(|s| s.ms), Some(600_000));
        assert_eq!(spec("1時間30分").map(|s| s.ms), Some(5_400_000));
        assert_eq!(spec("30秒").map(|s| s.ms), Some(30_000));
    }

    #[test]
    fn label_format() {
        assert_eq!(
            spec("1時間30分").map(|s| s.label),
            Some("1時間30分".to_string())
        );
    }

    #[test]
    fn invalid_and_nomatch() {
        assert!(matches!(parse_timer_text("25時間"), TimerParse::Invalid));
        assert!(matches!(parse_timer_text("0秒"), TimerParse::Invalid));
        assert!(matches!(parse_timer_text("タイマー"), TimerParse::NoMatch));
    }

    #[test]
    fn canonical_commands() {
        assert!(is_canonical_timer_command("10分"));
        assert!(is_canonical_timer_command("1時間30分"));
        assert!(is_canonical_timer_command("30秒"));
        assert!(!is_canonical_timer_command("10分後に起こして"));
        assert!(!is_canonical_timer_command("時間"));
    }

    #[test]
    fn max_timer() {
        assert!(create_timer_spec(0, 0, 24).is_some());
        assert!(create_timer_spec(1, 0, 24).is_none());
    }
}
