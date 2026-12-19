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
    let conf = ctx
        .runtime
        .config
        .llm
        .as_ref()
        .and_then(|l| l.get("openai"))
        .cloned();
    let get_str = |key: &str| {
        conf.as_ref()
            .and_then(|c| c.get(key))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    };
    let get_f64 = |key: &str| {
        conf.as_ref()
            .and_then(|c| c.get(key))
            .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
    };
    let base_url = get_str("baseUrl").unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
    OpenaiSettings {
        model: get_str("model").unwrap_or_else(|| DEFAULT_MODEL.to_string()),
        api_url: build_chat_completions_url(&base_url),
        api_key: get_str("apiKey"),
        temperature: get_f64("temperature"),
        max_tokens: get_f64("maxTokens").map(|v| v as u32),
        timeout_ms: get_f64("timeoutMs")
            .map(|v| v as u64)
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
