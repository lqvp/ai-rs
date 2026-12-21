//! utils/exa.ts の移植。Exa API 検索/本文取得。

use super::private_url::is_allowed_public_url;

const EXA_TIMEOUT_SECS: u64 = 30;
const EXA_SEARCH_ENDPOINT: &str = "https://api.exa.ai/search";
const EXA_CONTENTS_ENDPOINT: &str = "https://api.exa.ai/contents";
const EXA_DEFAULT_MAX_RESULTS: usize = 5;
const EXA_DEFAULT_READ_MAX_CHARACTERS: usize = 4000;
const EXA_MAX_READ_CHARACTERS: usize = 5_000_000;

fn clamp_max_results(value: Option<usize>) -> usize {
    value.unwrap_or(EXA_DEFAULT_MAX_RESULTS).clamp(1, 5)
}

fn clamp_read_max_characters(value: Option<usize>) -> usize {
    value
        .unwrap_or(EXA_DEFAULT_READ_MAX_CHARACTERS)
        .clamp(1, EXA_MAX_READ_CHARACTERS)
}

fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() > max {
        format!("{}...", crate::util::truncate_chars(value, max))
    } else {
        value.to_string()
    }
}

fn client() -> reqwest::Client {
    ai_misskey::bundled_roots_client_builder()
        .timeout(std::time::Duration::from_secs(EXA_TIMEOUT_SECS))
        .build()
        .unwrap_or_default()
}

/// 本文取得 (TS exaContents parity)
pub async fn exa_contents(
    url: &str,
    api_key: &Option<String>,
    max_characters: Option<usize>,
) -> String {
    let Ok(parsed) = url::Url::parse(url) else {
        return "Error: invalid URL.".to_string();
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return "Error: only http/https URLs are supported.".to_string();
    }
    if !is_allowed_public_url(url) {
        return "Error: private or local URLs are not allowed.".to_string();
    }
    let Some(api_key) = api_key else {
        return "Error: exa contents requires an apiKey (configure [integrations.exa].apiKey)."
            .to_string();
    };

    let max_characters = clamp_read_max_characters(max_characters);
    let body = serde_json::json!({
        "urls": [url],
        "text": { "maxCharacters": max_characters },
    });

    let result = client()
        .post(EXA_CONTENTS_ENDPOINT)
        .header("Content-Type", "application/json")
        .header("x-api-key", api_key)
        .json(&body)
        .send()
        .await;

    match result {
        Ok(response) => {
            if !response.status().is_success() {
                return format!(
                    "Error: exa API returned status {}",
                    response.status().as_u16()
                );
            }
            let data: serde_json::Value = match response.json().await {
                Ok(d) => d,
                Err(e) => return format!("Error: exaContents failed: {e}"),
            };
            let item = data
                .get("results")
                .and_then(|r| r.as_array())
                .and_then(|arr| arr.first());
            let text = item
                .and_then(|i| i.get("text"))
                .and_then(|t| t.as_str())
                .map_or_default(|t| t.trim().to_string());
            if item.is_none() || text.is_empty() {
                return "exa contents returned no content.".to_string();
            }
            let title = item
                .and_then(|i| i.get("title"))
                .and_then(|t| t.as_str())
                .unwrap_or("(no title)");
            let result_url = item
                .and_then(|i| i.get("url"))
                .and_then(|u| u.as_str())
                .unwrap_or(url);
            format!("{title}\nURL: {result_url}\n{text}")
        }
        Err(e) => format!("Error: exaContents failed: {e}"),
    }
}

/// 検索 (TS exaSearch parity)
pub async fn exa_search(
    query: &str,
    api_key: &Option<String>,
    max_results: Option<usize>,
) -> String {
    let Some(api_key) = api_key else {
        return "Error: exa search requires an apiKey (configure [integrations.exa].apiKey)."
            .to_string();
    };
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return "Error: exa search query is empty.".to_string();
    }
    let num_results = clamp_max_results(max_results);

    let body = serde_json::json!({
        "query": trimmed,
        "type": "auto",
        "numResults": num_results,
        "contents": { "highlights": true },
    });

    let result = client()
        .post(EXA_SEARCH_ENDPOINT)
        .header("Content-Type", "application/json")
        .header("x-api-key", api_key)
        .json(&body)
        .send()
        .await;

    match result {
        Ok(response) => {
            if !response.status().is_success() {
                return format!(
                    "Error: exa API returned status {}",
                    response.status().as_u16()
                );
            }
            let data: serde_json::Value = match response.json().await {
                Ok(d) => d,
                Err(e) => return format!("Error: exaSearch failed: {e}"),
            };
            let items: Vec<&serde_json::Value> = data
                .get("results")
                .and_then(|r| r.as_array())
                .map_or_default(|arr| arr.iter().take(num_results).collect());
            if items.is_empty() {
                return "exa search returned no results.".to_string();
            }
            let mut sections = Vec::new();
            for (index, item) in items.iter().enumerate() {
                let url = item.get("url").and_then(|u| u.as_str()).unwrap_or("");
                let title = item
                    .get("title")
                    .and_then(|t| t.as_str())
                    .unwrap_or("(no title)");
                let highlights: Vec<String> = item
                    .get("highlights")
                    .and_then(|h| h.as_array())
                    .map_or_default(|arr| {
                        arr.iter()
                            .filter_map(|h| h.as_str().map(std::string::ToString::to_string))
                            .collect()
                    });
                let summary = item.get("summary").and_then(|s| s.as_str()).unwrap_or("");
                let text = item.get("text").and_then(|t| t.as_str()).unwrap_or("");
                let snippet = if !highlights.is_empty() {
                    truncate(&highlights.join("\n"), 1200)
                } else if !summary.is_empty() {
                    truncate(summary, 1200)
                } else {
                    truncate(text, 1200)
                };
                sections.push(format!("[{}] {title}\nURL: {url}\n{snippet}", index + 1));
            }
            sections.join("\n\n")
        }
        Err(e) => format!("Error: exaSearch failed: {e}"),
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;

    #[test]
    fn truncate_japanese_does_not_panic() {
        let value = "あ".repeat(500);
        let out = truncate(&value, 100);
        assert_eq!(out.chars().count(), 103);
    }
}
