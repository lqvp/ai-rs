//! constants.ts の移植

pub const TYPE_AICHAT: &str = "openai";
pub const GROUNDING_TARGET: &str = "ggg";

pub const EXA_TOOL_SEARCH: &str = "exa_search";
pub const EXA_TOOL_READ: &str = "exa_read";
pub const KAGI_TOOL_SEARCH: &str = "kagi_search";
pub const KAGI_TOOL_READ: &str = "kagi_read";
pub const KAGI_TOOL_FASTGPT: &str = "kagi_fastgpt";
pub const KAGI_TOOL_SUMMARIZE: &str = "kagi_summarize";
pub const WEB_SOURCE_READ: &str = "web_source_read";

/// 感情監査が失敗したときでも会話の温度を残す既定リアクション
pub const FALLBACK_REACTION: &str = "❤️";

pub const TIMEOUT_TIME_MS: i64 = 1000 * 60 * 30;
pub const MINUTES_TO_MS: i64 = 60 * 1000;
pub const HOURS_TO_MS: i64 = 60 * MINUTES_TO_MS;

pub const DEFAULT_RANDOMTALK_PROBABILITY: f64 = 0.02;
pub const DEFAULT_RANDOMTALK_INTERVAL_HOURS: f64 = 12.0;
pub const DEFAULT_AUTO_NOTE_INTERVAL_HOURS: f64 = 6.0;
pub const DEFAULT_AUTO_NOTE_PROBABILITY: f64 = 0.02;
pub const DEFAULT_MAX_HISTORY_LENGTH: usize = 20;
