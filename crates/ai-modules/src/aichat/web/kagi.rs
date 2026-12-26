//! utils/kagi.ts の移植。Kagi API 検索/抽出/FastGPT/要約。

use super::private_url::is_allowed_public_url;

const KAGI_TIMEOUT_SECS: u64 = 30;
const KAGI_LLM_TIMEOUT_SECS: u64 = 120;
const KAGI_V1_ENDPOINT: &str = "https://kagi.com/api/v1";
const KAGI_V0_ENDPOINT: &str = "https://kagi.com/api/v0";
const KAGI_DEFAULT_MAX_RESULTS: usize = 5;
const KAGI_MAX_RESULTS_LIMIT: usize = 10;
const KAGI_DEFAULT_READ_MAX_CHARACTERS: usize = 4000;
const KAGI_DEFAULT_READ_TOTAL_MAX_CHARACTERS: usize = 8000;
const KAGI_MAX_READ_CHARACTERS: usize = 100_000;
const KAGI_DEFAULT_SEARCH_EXTRACT_MAX_CHARACTERS: usize = 4000;
const KAGI_DEFAULT_FASTGPT_MAX_CHARACTERS: usize = 8000;

pub const KAGI_EXTRACT_PAGE_SEPARATOR: &str = "\n\n<!-- kagi-extract-page-break -->\n\n";

fn clamp_max_results(value: Option<usize>) -> usize {
    value
        .unwrap_or(KAGI_DEFAULT_MAX_RESULTS)
        .clamp(1, KAGI_MAX_RESULTS_LIMIT)
}

fn clamp_max_characters(value: Option<usize>, default: usize) -> usize {
    value.unwrap_or(default).clamp(1, KAGI_MAX_READ_CHARACTERS)
}

fn clamp_extract_count(value: Option<usize>) -> usize {
    value.unwrap_or(0).min(5)
}

/// TS `clientTimeoutMs(serverTimeoutSeconds)` の秒版:
/// `min(max(ceil(server + 5) * 1000, 30000), 130000)`。
/// Kagi API に渡す timeout より HTTP クライアント側を長く取り、応答待ちで
/// 早めに切れないようにする。
fn client_timeout_secs(server_timeout_seconds: Option<u64>) -> u64 {
    server_timeout_seconds.map_or(KAGI_TIMEOUT_SECS, |s| (s + 5).clamp(30, 130))
}

fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() > max {
        format!("{}...", crate::util::truncate_chars(value, max))
    } else {
        value.to_string()
    }
}

fn v1_headers() -> reqwest::header::HeaderMap {
    let mut h = reqwest::header::HeaderMap::new();
    h.insert("Content-Type", "application/json".parse().unwrap());
    h
}

fn client(timeout_secs: u64) -> reqwest::Client {
    ai_misskey::bundled_roots_client_builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .build()
        .unwrap_or_default()
}

fn response_error(data: &serde_json::Value, prefix: &str) -> Option<String> {
    // Kagi v1 は `errors` 配列、legacy v0 は `error` 配列を返す
    let error = data.get("errors").or_else(|| data.get("error"))?;
    if error.is_array() && error.as_array().is_none_or(std::vec::Vec::is_empty) {
        return None;
    }
    if error.is_null() {
        return None;
    }
    Some(format!(
        "Error: kagi {prefix}: {}",
        serde_json::to_string(error).unwrap_or_default()
    ))
}

fn v1_auth_header(api_key: &str) -> String {
    format!("Bearer {api_key}")
}

async fn kagi_status_error(response: reqwest::Response, prefix: &str) -> String {
    let status = response.status().as_u16();
    let data = response.json::<serde_json::Value>().await.ok();
    if let Some(error) = data.as_ref().and_then(|d| response_error(d, prefix)) {
        return format!("{error} (status {status})");
    }
    format!("Error: kagi API returned status {status}")
}

fn format_kagi_error(err: &reqwest::Error, source: &str) -> String {
    if let Some(status) = err.status() {
        return format!("Error: kagi API returned status {}", status.as_u16());
    }
    format!("Error: {source} failed: {err}")
}

pub struct KagiSearchOptions {
    pub api_key: Option<String>,
    pub max_results: Option<usize>,
    pub workflow: Option<String>,
    pub lens_id: Option<String>,
    pub region: Option<String>,
    pub safe_search: Option<bool>,
    pub extract_count: Option<usize>,
    pub extract_max_characters: Option<usize>,
    pub timeout_seconds: Option<u64>,
    pub extract_timeout_seconds: Option<u64>,
}

/// 検索 (TS kagiSearch parity — workflow別コレクション+interesting finds/news)
pub async fn kagi_search(query: &str, options: &KagiSearchOptions) -> String {
    let Some(api_key) = &options.api_key else {
        return "Error: kagi search requires an apiKey (configure [llm.kagi].apiKey).".to_string();
    };
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return "Error: kagi search query is empty.".to_string();
    }

    let workflow = options
        .workflow
        .clone()
        .unwrap_or_else(|| "search".to_string());
    let limit = clamp_max_results(options.max_results);
    let extract_count = clamp_extract_count(options.extract_count);
    let extract_max_characters = clamp_max_characters(
        options.extract_max_characters,
        KAGI_DEFAULT_SEARCH_EXTRACT_MAX_CHARACTERS,
    );

    let mut body = serde_json::json!({
        "query": trimmed,
        "workflow": workflow,
        "limit": limit,
    });
    if let Some(lens_id) = &options.lens_id {
        body["lens_id"] = serde_json::json!(lens_id);
    }
    let mut filters = serde_json::Map::new();
    if let Some(region) = &options.region {
        filters.insert("region".to_string(), serde_json::json!(region));
    }
    if let Some(safe) = options.safe_search {
        filters.insert("safe_search".to_string(), serde_json::json!(safe));
    }
    if !filters.is_empty() {
        body["filters"] = serde_json::Value::Object(filters);
    }
    if let Some(timeout) = options.timeout_seconds {
        body["timeout"] = serde_json::json!(timeout);
    }
    if extract_count > 0 {
        let mut extract = serde_json::json!({ "count": extract_count });
        if let Some(et) = options.extract_timeout_seconds {
            extract["timeout"] = serde_json::json!(et);
        }
        body["extract"] = extract;
    }

    // TS parity: 検索+統合抽出のクライアント timeout は 130s 上限
    let timeout_secs = (client_timeout_secs(options.timeout_seconds)
        + if extract_count > 0 {
            client_timeout_secs(options.extract_timeout_seconds)
        } else {
            0
        })
    .min(130);

    let result = client(timeout_secs)
        .post(format!("{KAGI_V1_ENDPOINT}/search"))
        .headers(v1_headers())
        .header("Authorization", v1_auth_header(api_key))
        .json(&body)
        .send()
        .await;

    let response = match result {
        Ok(r) => r,
        Err(e) => return format_kagi_error(&e, "kagiSearch"),
    };
    if !response.status().is_success() {
        return kagi_status_error(response, "search failed").await;
    }
    let data: serde_json::Value = match response.json().await {
        Ok(d) => d,
        Err(e) => return format_kagi_error(&e, "kagiSearch"),
    };
    if let Some(err) = response_error(&data, "search failed") {
        return err;
    }

    let collection_key = match workflow.as_str() {
        "images" => "image",
        "videos" => "video",
        "news" => "news",
        "podcasts" => "podcast",
        _ => "search",
    };
    let items: Vec<serde_json::Value> = data
        .get("data")
        .and_then(|d| d.get(collection_key).or_else(|| d.get("search")))
        .and_then(|c| c.as_array())
        .map_or_default(|arr| arr.iter().take(limit).cloned().collect());

    let format_items = |results: &[serde_json::Value]| -> String {
        results
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let title = item
                    .get("title")
                    .and_then(|t| t.as_str())
                    .unwrap_or("(no title)");
                let url = item
                    .get("url")
                    .and_then(|u| u.as_str())
                    .unwrap_or("(no url)");
                let time = item
                    .get("time")
                    .and_then(|t| t.as_str())
                    .map_or_default(|t| format!("\nTime: {t}"));
                let snippet = item
                    .get("snippet")
                    .and_then(|s| s.as_str())
                    .map_or_default(|s| format!("\n{}", truncate(s, 2000)));
                format!("[{}] {title}\nURL: {url}{time}{snippet}", index + 1)
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };

    let mut seen_urls: std::collections::HashSet<String> = items
        .iter()
        .filter_map(|i| {
            i.get("url")
                .and_then(|u| u.as_str())
                .map(std::string::ToString::to_string)
        })
        .collect();
    let mut unique_extras = |results: Option<&Vec<serde_json::Value>>| -> Vec<serde_json::Value> {
        let mut unique = Vec::new();
        for item in results.cloned().unwrap_or_default() {
            if let Some(url) = item.get("url").and_then(|u| u.as_str()) {
                if seen_urls.contains(url) {
                    continue;
                }
                seen_urls.insert(url.to_string());
            }
            unique.push(item);
            if unique.len() == 2 {
                break;
            }
        }
        unique
    };

    let interesting_finds = unique_extras(
        data.get("data")
            .and_then(|d| d.get("interesting_finds"))
            .and_then(|f| f.as_array()),
    );
    let interesting_news = unique_extras(
        data.get("data")
            .and_then(|d| d.get("interesting_news"))
            .and_then(|f| f.as_array()),
    );

    if items.is_empty() && interesting_finds.is_empty() && interesting_news.is_empty() {
        return "kagi search returned no results.".to_string();
    }

    let mut sections = vec![format_items(&items)];
    if !interesting_finds.is_empty() {
        sections.push(format!(
            "Interesting finds:\n{}",
            format_items(&interesting_finds)
        ));
    }
    if !interesting_news.is_empty() {
        sections.push(format!(
            "Interesting news:\n{}",
            format_items(&interesting_news)
        ));
    }
    let mut out = sections
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    // extract 統合結果の追加 (TS parity)
    if extract_count > 0 {
        if let Some(extracts) = data
            .get("data")
            .and_then(|d| d.get("extract"))
            .and_then(|e| e.as_array())
        {
            let per_extract_max = extract_max_characters / extracts.len().max(1);
            let pages: Vec<String> = extracts
                .iter()
                .map(|item| {
                    let url = item
                        .get("url")
                        .and_then(|u| u.as_str())
                        .unwrap_or("(no url)");
                    let body = item
                        .get("markdown")
                        .and_then(|m| m.as_str())
                        .unwrap_or("")
                        .trim();
                    if body.is_empty() {
                        format!("URL: {url}\nkagi extract returned no content.")
                    } else {
                        format!("URL: {url}\n{}", truncate(body, per_extract_max.max(1)))
                    }
                })
                .collect();
            if !pages.is_empty() {
                out = format!(
                    "{out}{}{}",
                    KAGI_EXTRACT_PAGE_SEPARATOR,
                    pages.join(KAGI_EXTRACT_PAGE_SEPARATOR)
                );
            }
        }
    }
    out
}

pub struct KagiExtractOptions {
    pub api_key: Option<String>,
    pub max_characters: Option<usize>,
    pub max_total_characters: Option<usize>,
    pub timeout_seconds: Option<u64>,
}

/// 本文抽出 (TS kagiExtract parity — 複数URLのページ分割)
pub async fn kagi_extract(urls: &[String], options: &KagiExtractOptions) -> String {
    let Some(api_key) = &options.api_key else {
        return "Error: kagi extract requires an apiKey (configure [llm.kagi].apiKey).".to_string();
    };
    if urls.is_empty() {
        return "Error: kagi extract requires at least one URL.".to_string();
    }
    // 1件の不正 URL でバッチ全体を失敗させず、安全な URL だけ抽出する
    let urls: Vec<&String> = urls.iter().filter(|u| is_allowed_public_url(u)).collect();
    if urls.is_empty() {
        return "Error: kagi extract only accepts public http/https URLs.".to_string();
    }
    let max_characters =
        clamp_max_characters(options.max_characters, KAGI_DEFAULT_READ_MAX_CHARACTERS);
    let max_total_characters = clamp_max_characters(
        options.max_total_characters,
        KAGI_DEFAULT_READ_TOTAL_MAX_CHARACTERS,
    );

    let mut body = serde_json::json!({
        "pages": urls.iter().map(|u| serde_json::json!({ "url": u })).collect::<Vec<_>>(),
    });
    if let Some(timeout) = options.timeout_seconds {
        body["timeout"] = serde_json::json!(timeout);
    }

    let result = client(client_timeout_secs(options.timeout_seconds))
        .post(format!("{KAGI_V1_ENDPOINT}/extract"))
        .headers(v1_headers())
        .header("Authorization", v1_auth_header(api_key))
        .json(&body)
        .send()
        .await;

    let response = match result {
        Ok(r) => r,
        Err(e) => return format_kagi_error(&e, "kagiExtract"),
    };
    if !response.status().is_success() {
        return kagi_status_error(response, "extract failed").await;
    }
    let data: serde_json::Value = match response.json().await {
        Ok(d) => d,
        Err(e) => return format_kagi_error(&e, "kagiExtract"),
    };
    if let Some(err) = response_error(&data, "extract failed") {
        return err;
    }

    let items = data
        .get("data")
        .and_then(|d| d.as_array())
        .cloned()
        .unwrap_or_default();
    if items.is_empty() {
        return "kagi extract returned no content.".to_string();
    }

    let per_page_max = if items.len() == 1 {
        max_characters
    } else {
        (max_total_characters / items.len()).clamp(1, max_characters)
    };

    let pages: Vec<String> = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let page_url = item
                .get("url")
                .and_then(|u| u.as_str())
                .or(urls.get(index).map(|u| u.as_str()))
                .unwrap_or("(no url)");
            if let Some(error) = item.get("error").and_then(|e| e.as_str()) {
                return format!("URL: {page_url}\nError: kagi extract failed for URL: {error}");
            }
            let body = item
                .get("markdown")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .trim();
            if body.is_empty() {
                return format!("URL: {page_url}\nkagi extract returned no content.");
            }
            format!("URL: {page_url}\n{}", truncate(body, per_page_max))
        })
        .collect();

    pages.join(KAGI_EXTRACT_PAGE_SEPARATOR)
}

/// legacy v0 FastGPT (TS parity — Kagi側が検索+回答生成)
pub async fn kagi_fastgpt(query: &str, api_key: &Option<String>, cache: bool) -> String {
    let Some(api_key) = api_key else {
        return "Error: kagi fastgpt requires an apiKey (configure [llm.kagi].apiKey).".to_string();
    };
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return "Error: kagi fastgpt query is empty.".to_string();
    }

    let result = client(KAGI_LLM_TIMEOUT_SECS)
        .post(format!("{KAGI_V0_ENDPOINT}/fastgpt"))
        .headers(v1_headers())
        .header("Authorization", format!("Bot {api_key}"))
        .json(&serde_json::json!({
            "query": trimmed,
            "cache": cache,
            "web_search": true,
        }))
        .send()
        .await;

    let response = match result {
        Ok(r) => r,
        Err(e) => return format_kagi_error(&e, "kagiFastGpt"),
    };
    if !response.status().is_success() {
        return kagi_status_error(response, "fastgpt failed").await;
    }
    let data: serde_json::Value = match response.json().await {
        Ok(d) => d,
        Err(e) => return format_kagi_error(&e, "kagiFastGpt"),
    };
    if let Some(err) = response_error(&data, "fastgpt failed") {
        return err;
    }

    let output = data
        .get("data")
        .and_then(|d| d.get("output"))
        .and_then(|o| o.as_str())
        .unwrap_or("")
        .trim();
    if output.is_empty() {
        return "kagi fastgpt returned no answer.".to_string();
    }
    let references: Vec<String> = data
        .get("data")
        .and_then(|d| d.get("references"))
        .and_then(|r| r.as_array())
        .map_or_default(|arr| {
            arr.iter()
                .filter_map(|r| {
                    let title = r
                        .get("title")
                        .and_then(|t| t.as_str())
                        .unwrap_or("(no title)");
                    let url = r.get("url").and_then(|u| u.as_str())?;
                    Some(format!("- {title}\n  URL: {url}"))
                })
                .collect()
        });
    let answer = truncate(output, KAGI_DEFAULT_FASTGPT_MAX_CHARACTERS);
    if references.is_empty() {
        answer
    } else {
        format!("{answer}\n\nReferences:\n{}", references.join("\n"))
    }
}

/// 要約 (TS kagiSummarize parity)
pub async fn kagi_summarize(url: &str, api_key: &Option<String>) -> String {
    let Some(api_key) = api_key else {
        return "Error: kagi summarize requires an apiKey (configure [llm.kagi].apiKey)."
            .to_string();
    };
    if !is_allowed_public_url(url) {
        return format!(
            "Error: kagi summarize only accepts public http/https URLs (rejected: {url})."
        );
    }
    let result = client(KAGI_LLM_TIMEOUT_SECS)
        .post(format!("{KAGI_V0_ENDPOINT}/summarize"))
        .headers(v1_headers())
        .header("Authorization", format!("Bot {api_key}"))
        .json(&serde_json::json!({ "url": url }))
        .send()
        .await;

    let response = match result {
        Ok(r) => r,
        Err(e) => return format_kagi_error(&e, "kagiSummarize"),
    };
    if !response.status().is_success() {
        return kagi_status_error(response, "summarize failed").await;
    }
    let data: serde_json::Value = match response.json().await {
        Ok(d) => d,
        Err(e) => return format_kagi_error(&e, "kagiSummarize"),
    };
    if let Some(err) = response_error(&data, "summarize failed") {
        return err;
    }
    let output = data
        .get("data")
        .and_then(|d| d.get("output"))
        .and_then(|o| o.as_str())
        .unwrap_or("")
        .trim();
    if output.is_empty() {
        return "kagi summarize returned no content.".to_string();
    }
    format!(
        "URL: {url}\n{}",
        truncate(output, KAGI_DEFAULT_READ_MAX_CHARACTERS)
    )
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

    #[test]
    fn v1_auth_header_uses_bearer() {
        assert_eq!(v1_auth_header("test-key"), "Bearer test-key");
    }

    #[test]
    fn response_error_handles_v1_errors_array() {
        let data = serde_json::json!({
            "errors": [{"code": "general.malformed_token", "message": "bad token"}]
        });
        let err = response_error(&data, "search failed").expect("error");
        assert!(err.contains("malformed_token"));
    }

    #[test]
    fn response_error_handles_legacy_error_array() {
        let data = serde_json::json!({
            "error": [{"code": 2, "msg": "Unauthorized"}]
        });
        let err = response_error(&data, "summarize failed").expect("error");
        assert!(err.contains("Unauthorized"));
    }

    #[test]
    fn response_error_ignores_empty_errors() {
        assert!(response_error(&serde_json::json!({"errors": []}), "search failed").is_none());
        assert!(response_error(&serde_json::json!({"errors": null}), "search failed").is_none());
    }

    #[test]
    fn client_timeout_secs_matches_ts() {
        assert_eq!(client_timeout_secs(None), 30);
        assert_eq!(client_timeout_secs(Some(4)), 30);
        assert_eq!(client_timeout_secs(Some(30)), 35);
        assert_eq!(client_timeout_secs(Some(200)), 130);
    }
}
