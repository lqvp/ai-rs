//! auto-note.ts の移植。自律ノート投稿のゲート判定。

use super::types::AiChat;

pub struct AutoNoteConfig {
    pub enabled: bool,
    pub disable_night_posting: bool,
    pub night_start: i64,
    pub night_end: i64,
    pub probability: Option<f64>,
    pub prompt: Option<String>,
}

fn now_hour_jst() -> i64 {
    chrono::Utc::now()
        .with_timezone(&chrono_tz::Asia::Tokyo)
        .format("%H")
        .to_string()
        .parse()
        .unwrap_or(0)
}

/// 投稿ゲート判定 (TS postAutoNote 前半の parity)。通過すべきなら Some(prompt)
pub fn evaluate_auto_note_gate(
    config: &AutoNoteConfig,
    requires_openai_key: bool,
    has_api_key: bool,
) -> Result<String, &'static str> {
    if !config.enabled {
        return Err("disabled");
    }
    if config.disable_night_posting {
        let hour = now_hour_jst();
        if hour >= config.night_start || hour < config.night_end {
            return Err("night");
        }
    }
    if let Some(probability) = config.probability {
        if !probability.is_nan() && rand::random::<f64>() >= probability {
            return Err("probability");
        }
    }
    if (requires_openai_key && !has_api_key) || config.prompt.is_none() {
        return Err("missing_config");
    }
    Ok(config.prompt.clone().unwrap_or_default())
}

/// 生成結果の検証 (TS parity — エラー/非文字列なら None)
pub fn validate_auto_note_text(text: &str) -> Option<String> {
    let normalized = text.trim();
    if normalized.is_empty() {
        return None;
    }
    Some(normalized.to_string())
}
