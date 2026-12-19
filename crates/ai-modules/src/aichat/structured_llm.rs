//! structured-llm.ts の移植。構造化 JSON を返す LLM 呼び出し。
//! thinking タグ除去・コードフェンス剥がし・JSON 修復まで TS parity。

use super::json_file_store::strip_dangerous_keys;
use super::llm_usage_guard::{acquire_llm_call_budget, LlmFailureKind, LlmUsageGuard};
use super::openai_settings::{resolve_openai_settings, OpenaiSettings};
use ai_core::ModuleContext;
use std::sync::Arc;

/// thinking/reasoning タグを除去 (TS stripThinkingTags parity)
pub fn strip_thinking_tags(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    // Rust regex は backreference 非対応のため手繰りでペア除去 (TS parity)
    let mut cleaned = raw.to_string();
    for tag in ["think", "thought", "reasoning"] {
        loop {
            let lower = cleaned.to_lowercase();
            let open = regex::Regex::new(&format!(r"(?i)<{tag}\\b[^>]*>")).unwrap();
            let Some(m) = open.find(&lower) else { break };
            let close_pat = format!("</{tag}>");
            let Some(close_idx) = lower[m.end()..].find(&close_pat) else {
                break;
            };
            let end = m.end() + close_idx + close_pat.len();
            cleaned = format!("{}{}", &cleaned[..m.start()], &cleaned[end..]);
        }
    }

    // 閉じタグだけ残っている場合は最後の閉じタグ以降を使う (TS parity)
    let re_close = regex::Regex::new(r"(?i)</(?:think|thought|reasoning)>").unwrap();
    let mut last_close_end: Option<usize> = None;
    for m in re_close.find_iter(&cleaned.clone()) {
        last_close_end = Some(m.end());
    }
    if let Some(end) = last_close_end {
        cleaned = cleaned[end..].to_string();
    }

    // 開きタグだけ残っている場合はそこで打ち切り (TS parity)
    let re_open = regex::Regex::new(r"(?i)<(?:think|thought|reasoning)\b[^>]*>").unwrap();
    if let Some(m) = re_open.find(&cleaned.clone()) {
        cleaned = cleaned[..m.start()].to_string();
    }

    cleaned.trim().to_string()
}

fn try_parse_plain_object(raw: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    let parsed: serde_json::Value = serde_json::from_str(raw).ok()?;
    let obj = parsed.as_object()?;
    let stripped = strip_dangerous_keys(serde_json::Value::Object(obj.clone()));
    stripped.as_object().cloned()
}

/// JSON 文字列の修復 (TS repairJsonString parity)。
/// 文字列内の生改行をエスケープし、trailing comma を除去する
pub fn repair_json_string(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::new();
    let mut in_string = false;
    let mut escape_next = false;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if escape_next {
            out.push(ch);
            escape_next = false;
            i += 1;
            continue;
        }
        if in_string {
            if ch == '\\' {
                out.push(ch);
                escape_next = true;
            } else if ch == '"' {
                out.push(ch);
                in_string = false;
            } else if ch == '\n' {
                out.push_str("\\n");
            } else if ch == '\r' {
                out.push_str("\\r");
            } else {
                out.push(ch);
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            out.push(ch);
            in_string = true;
            i += 1;
            continue;
        }
        if ch == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && (chars[j] == '}' || chars[j] == ']') {
                i += 1;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn unwrap_code_fence(text: &str) -> Option<String> {
    let start = text.find("```")?;
    let first_newline = text[start + 3..].find('\n').map(|i| i + start + 3)?;
    let end = text.rfind("```")?;
    if end <= first_newline {
        return None;
    }
    Some(text[first_newline + 1..end].trim().to_string())
}

/// 対応する `}` の byte 位置を探す (TS findMatchingBrace parity)。
/// `json_start` は `{` の byte 位置
pub fn find_matching_brace(content: &str, json_start: usize) -> Option<usize> {
    let mut depth = 1i32;
    let mut in_string = false;
    let mut escape_next = false;

    for (byte_idx, ch) in content.char_indices().skip_while(|(i, _)| *i <= json_start) {
        if escape_next {
            escape_next = false;
            continue;
        }
        if in_string {
            if ch == '\\' {
                escape_next = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
        } else if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
            if depth == 0 {
                return Some(byte_idx);
            }
        }
    }
    None
}

/// LLM 出力から JSON オブジェクトを抽出 (TS extractJsonObject parity)
pub fn extract_json_object(raw: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    let cleaned = strip_thinking_tags(raw);
    if cleaned.is_empty() {
        return None;
    }

    if let Some(direct) = try_parse_plain_object(&cleaned) {
        return Some(direct);
    }

    let fenced = unwrap_code_fence(&cleaned);
    if let Some(fence_content) = &fenced {
        if let Some(from_fence) = try_parse_plain_object(fence_content) {
            return Some(from_fence);
        }
    }

    let scan_target = fenced.unwrap_or(cleaned);
    let brace_positions: Vec<usize> = scan_target
        .char_indices()
        .filter(|(_, ch)| *ch == '{')
        .map(|(i, _)| i)
        .collect();
    for start in brace_positions {
        if let Some(end) = find_matching_brace(&scan_target, start) {
            let slice = &scan_target[start..=end];
            if let Some(parsed) = try_parse_plain_object(slice)
                .or_else(|| try_parse_plain_object(&repair_json_string(slice)))
            {
                return Some(parsed);
            }
        }
    }

    try_parse_plain_object(&repair_json_string(&scan_target))
}

pub fn extract_openai_content_text(content: &serde_json::Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    let Some(arr) = content.as_array() else {
        return String::new();
    };
    arr.iter()
        .map(|part| {
            if let Some(s) = part.as_str() {
                return s.to_string();
            }
            part.get("text")
                .and_then(|t| t.as_str())
                .or_else(|| part.get("content").and_then(|t| t.as_str()))
                .unwrap_or("")
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("")
}

pub struct StructuredCallOptions {
    pub system: String,
    pub user: String,
    /// 画像等を含む user content。省略時は user 文字列のみ
    pub user_content: Option<Vec<serde_json::Value>>,
    pub max_tokens: u32,
    pub timeout_ms: Option<u64>,
    pub temperature: Option<f64>,
    /// config.llm.openai.jsonMode (json_object 指定時 response_format を送る)
    pub json_mode: Option<String>,
}

/// 構造化 JSON 呼び出し (TS callStructuredJson parity)。
/// 生の JSON オブジェクトを返す — 型付きパースは呼び出し側で行う
pub async fn call_structured_json(
    ctx: &ModuleContext,
    guard: &Arc<LlmUsageGuard>,
    options: &StructuredCallOptions,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let temperature = options.temperature.unwrap_or(0.2);

    let recorder = acquire_llm_call_budget(guard, LlmFailureKind::Structured)
        .await
        .ok()?;

    let settings: OpenaiSettings = resolve_openai_settings(ctx);
    let timeout = options.timeout_ms.unwrap_or(settings.timeout_ms);

    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(timeout))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            recorder.record(false, Some(LlmFailureKind::General)).await;
            tracing::warn!(error = %e, "structured llm client build failed");
            return None;
        }
    };

    let build_body = |user_content: Option<&Vec<serde_json::Value>>| {
        let user_value = match user_content {
            Some(parts) => serde_json::Value::Array(parts.clone()),
            None => serde_json::Value::String(options.user.clone()),
        };
        let mut body = serde_json::json!({
            "model": settings.model,
            "messages": [
                {"role": "system", "content": options.system},
                {"role": "user", "content": user_value},
            ],
            "temperature": temperature,
            "max_tokens": options.max_tokens,
        });
        if options.json_mode.as_deref() == Some("json_object") {
            body["response_format"] = serde_json::json!({"type": "json_object"});
        }
        body
    };

    async fn send(
        client: &reqwest::Client,
        url: &str,
        key: &Option<String>,
        body: serde_json::Value,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let mut req = client.post(url).json(&body);
        if let Some(key) = key {
            req = req.bearer_auth(key);
        }
        req.send().await
    }

    let first = send(
        &client,
        &settings.api_url,
        &settings.api_key,
        build_body(options.user_content.as_ref()),
    )
    .await;
    let response = match first {
        Ok(res) => Some(res),
        Err(e) => {
            if options.user_content.is_none() {
                recorder.record(false, Some(LlmFailureKind::General)).await;
                tracing::warn!(error = %e, "structured llm call failed");
                return None;
            }
            // 画像付きが失敗したらテキストのみで再試行 (TS parity)
            tracing::warn!(error = %e, "structured llm with image failed, retrying text-only");
            if acquire_llm_call_budget(guard, LlmFailureKind::Structured)
                .await
                .is_err()
            {
                recorder.record(false, Some(LlmFailureKind::General)).await;
                return None;
            }
            match send(
                &client,
                &settings.api_url,
                &settings.api_key,
                build_body(None),
            )
            .await
            {
                Ok(res) => Some(res),
                Err(e2) => {
                    recorder.record(false, Some(LlmFailureKind::General)).await;
                    tracing::warn!(error = %e2, "structured llm retry failed");
                    None
                }
            }
        }
    };

    let Some(response) = response else {
        return None;
    };

    let raw_text = match response.json::<serde_json::Value>().await {
        Ok(json) => json
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .map(extract_openai_content_text)
            .unwrap_or_default(),
        Err(e) => {
            recorder.record(false, Some(LlmFailureKind::General)).await;
            tracing::warn!(error = %e, "structured llm response parse failed");
            return None;
        }
    };

    let Some(parsed_obj) = extract_json_object(&raw_text) else {
        recorder.record(false, None).await;
        tracing::warn!("structured llm: json extraction failed");
        return None;
    };

    recorder.record(true, None).await;
    Some(parsed_obj)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_tags_stripped() {
        assert_eq!(strip_thinking_tags("<think>aaa</think>hello"), "hello");
        assert_eq!(strip_thinking_tags("no tags"), "no tags");
    }

    #[test]
    fn json_extraction() {
        let obj = extract_json_object("{\"a\": 1}").unwrap();
        assert_eq!(obj["a"], 1);
        let fenced = extract_json_object("```json\n{\"b\": 2}\n```").unwrap();
        assert_eq!(fenced["b"], 2);
        let embedded = extract_json_object("text {\"c\": 3} tail").unwrap();
        assert_eq!(embedded["c"], 3);
        let repaired = extract_json_object("{\"d\": 4,}").unwrap();
        assert_eq!(repaired["d"], 4);
        let newline = extract_json_object("{\"e\": \"line1\nline2\"}").unwrap();
        assert!(newline["e"].as_str().unwrap().contains("line1"));
    }

    #[test]
    fn dangerous_keys_stripped() {
        let obj = extract_json_object("{\"__proto__\": {\"x\":1}, \"safe\": 2}").unwrap();
        assert!(!obj.contains_key("__proto__"));
        assert_eq!(obj["safe"], 2);
    }
}
