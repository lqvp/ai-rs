//! openai-settings.ts の移植

use ai_core::ModuleContext;

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com";
pub const DEFAULT_MODEL: &str = "gpt-4o-mini";
pub const DEFAULT_TIMEOUT_MS: u64 = 120_000;

#[derive(Debug, Clone)]
pub struct OpenaiSettings {
    pub model: String,
    pub api_url: String,
    pub api_key: Option<String>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u32>,
    pub timeout_ms: u64,
}

pub fn build_chat_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let base = if trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1")
    };
    format!("{base}/chat/completions")
}

/// config.llm.openai から設定を解決 (TS parity)
pub fn resolve_openai_settings(ctx: &ModuleContext) -> OpenaiSettings {
    let conf = ctx.runtime.config.llm_openai();
    let base_url = conf
        .and_then(|c| c.base_url.clone())
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
    OpenaiSettings {
        model: conf
            .and_then(|c| c.model.clone())
            .unwrap_or_else(|| DEFAULT_MODEL.to_string()),
        api_url: build_chat_completions_url(&base_url),
        api_key: conf.and_then(|c| c.api_key.clone()),
        temperature: conf.and_then(|c| c.temperature),
        // 負値や 0 を as u32 で巨大値に変換しない (設定ミスで上限が
        // 実質無制限になるのを防ぐ)。
        max_tokens: conf
            .and_then(|c| c.max_tokens)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v > 0),
        timeout_ms: conf
            .and_then(|c| c.timeout_ms)
            .and_then(|v| u64::try_from(v).ok())
            .filter(|v| *v > 0)
            .unwrap_or(DEFAULT_TIMEOUT_MS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completions_url() {
        assert_eq!(
            build_chat_completions_url("https://api.openai.com"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            build_chat_completions_url("https://x.example/v1/"),
            "https://x.example/v1/chat/completions"
        );
    }
}
