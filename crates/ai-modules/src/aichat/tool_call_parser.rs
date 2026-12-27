//! tool-call-parser.ts の移植。LLM 出力からツール呼び出しを抽出する。
//! 3形式を順に処理: 完全JSON / 埋め込みJSON+XML / レガシー `functions.name:0{...}`。
//! コードフェンスの空ブロック除去や ID 一意化まで TS parity。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedToolCall {
    pub id: String,
    pub r#type: String,
    pub function: ParsedToolCallFunction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedToolCallFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Default)]
pub struct ParseToolCallsResult {
    pub tool_calls: Vec<ParsedToolCall>,
    pub cleaned_content: String,
}

pub fn ensure_unique_tool_call_ids(mut calls: Vec<ParsedToolCall>) -> Vec<ParsedToolCall> {
    let mut used = std::collections::HashSet::new();
    for (index, call) in calls.iter_mut().enumerate() {
        let base_id = if call.id.is_empty() {
            format!("call_{index}")
        } else {
            call.id.clone()
        };
        let mut id = base_id.clone();
        let mut suffix = 1;
        while used.contains(&id) {
            id = format!("{base_id}_{suffix}");
            suffix += 1;
        }
        used.insert(id.clone());
        call.id = id;
    }
    calls
}

/// 対応する `}` の位置 (char index ベースのスキャン、byte 位置を返す)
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

fn opening_fence_length(line: &str) -> Option<usize> {
    let re = regex::Regex::new(r"^[ \t]{0,3}(`{3,})[^\r\n`]*\r?$").unwrap();
    re.captures(line)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().len())
}

fn closing_fence_length(line: &str) -> Option<usize> {
    let re = regex::Regex::new(r"^[ \t]{0,3}(`{3,})[ \t]*\r?$").unwrap();
    re.captures(line)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().len())
}

struct RawMatch {
    start: usize,
    end: usize,
    name: String,
    #[allow(dead_code)]
    index: String,
    raw_json: String,
}

/// レガシー形式 `functions.name:0{json}` の収集 (TS parity)
fn collect_matches(content: &str) -> Vec<RawMatch> {
    let re = regex::Regex::new(r"functions\.([a-zA-Z_][a-zA-Z0-9_]*):(\d+)(\s*)\{").unwrap();
    let prefix_re = regex::Regex::new(r"^functions\.[a-zA-Z_][a-zA-Z0-9_]*:\d+\s*\{").unwrap();
    let mut matches = Vec::new();
    for cap in re.captures_iter(content) {
        let full = cap.get(0).unwrap();
        if !prefix_re.is_match(full.as_str()) {
            continue;
        }
        let json_start = full.end() - 1;
        let Some(json_end) = find_matching_brace(content, json_start) else {
            continue;
        };
        matches.push(RawMatch {
            start: full.start(),
            end: json_end,
            name: cap[1].to_string(),
            index: cap[2].to_string(),
            raw_json: content[json_start..=json_end].to_string(),
        });
    }
    matches
}

fn normalize_tool_arguments(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(v) => serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string()),
        None => "{}".to_string(),
    }
}

fn tool_call_from_json(value: &serde_json::Value, fallback_id: &str) -> Option<ParsedToolCall> {
    let obj = value.as_object()?;
    let func = obj.get("function").and_then(|f| f.as_object());
    let name = func
        .and_then(|f| f.get("name"))
        .and_then(|n| n.as_str())
        .or_else(|| obj.get("name").and_then(|n| n.as_str()))?;
    let args = if func.is_some() {
        func.and_then(|f| f.get("arguments"))
    } else {
        obj.get("arguments")
    };
    let id = obj
        .get("id")
        .and_then(|i| i.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_id)
        .to_string();
    Some(ParsedToolCall {
        id,
        r#type: "function".to_string(),
        function: ParsedToolCallFunction {
            name: name.to_string(),
            arguments: normalize_tool_arguments(args),
        },
    })
}

fn parse_full_json_tool_calls(content: &str) -> Option<ParseToolCallsResult> {
    let trimmed = content.trim();
    if !trimmed.starts_with('{') || !trimmed.contains("tool_calls") {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let tool_calls_value = parsed.get("tool_calls")?.as_array()?;
    let tool_calls: Vec<ParsedToolCall> = tool_calls_value
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| tool_call_from_json(entry, &format!("call_{index}")))
        .collect();
    let cleaned = parsed
        .get("content")
        .and_then(|c| c.as_str())
        .map_or_default(|s| s.trim().to_string());
    Some(ParseToolCallsResult {
        tool_calls,
        cleaned_content: cleaned,
    })
}

/// 先頭が JSON らしいか (TS isJsonLikePrefix parity)
#[allow(dead_code)] // パース判定の補助 (将来の厳密化用)
fn is_json_like_prefix(text: &str) -> bool {
    let mut in_string = false;
    let mut escape_next = false;
    let mut token = String::new();

    let flush_token = |token: &mut String| -> bool {
        if token.is_empty() {
            return true;
        }
        let valid = matches!(token.as_str(), "true" | "false" | "null")
            || regex::Regex::new(r"^-?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$")
                .unwrap()
                .is_match(token);
        token.clear();
        valid
    };

    for ch in text.chars() {
        if in_string {
            if escape_next {
                escape_next = false;
            } else if ch == '\\' {
                escape_next = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '"' {
            if !flush_token(&mut token) {
                return false;
            }
            in_string = true;
            escape_next = false;
        } else if ch.is_whitespace() || matches!(ch, '{' | '}' | '[' | ']' | ',' | ':') {
            if !flush_token(&mut token) {
                return false;
            }
        } else if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '+' | '-' | '.') {
            token.push(ch);
        } else {
            return false;
        }
    }
    flush_token(&mut token)
}

/// トップレベルに tool_calls キーがあるか (TS parity — 切断JSONの検出用)
fn has_top_level_tool_calls_key(json_fragment: &str) -> bool {
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escape_next = false;
    let mut string_start = 0usize;
    let chars: Vec<(usize, char)> = json_fragment.char_indices().collect();

    for (byte_idx, ch) in &chars {
        let byte_idx = *byte_idx;
        let ch = *ch;
        if in_string {
            if escape_next {
                escape_next = false;
            } else if ch == '\\' {
                escape_next = true;
            } else if ch == '"' {
                in_string = false;
                if depth == 1 {
                    let content = &json_fragment[string_start..byte_idx];
                    if content == "tool_calls" {
                        return true;
                    }
                }
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                escape_next = false;
                string_start = byte_idx + 1;
            }
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            _ => {}
        }
    }
    false
}

fn is_opening_fence_line_at(content: &str, line_start: usize) -> bool {
    let before = &content[..line_start];
    let mut open_fence_length: Option<usize> = None;
    for line in before.split('\n') {
        if open_fence_length.is_none() {
            open_fence_length = opening_fence_length(line);
        } else if let Some(close_length) = closing_fence_length(line) {
            if close_length >= open_fence_length.unwrap() {
                open_fence_length = None;
            }
        }
    }
    open_fence_length.is_none()
}

fn parse_embedded_json_tool_calls(content: &str) -> ParseToolCallsResult {
    struct Entry {
        start: usize,
        end: usize,
        calls: Vec<ParsedToolCall>,
    }
    let mut matches: Vec<Entry> = Vec::new();
    let mut fallback_index = 0usize;
    let mut scan_index = 0usize;
    let fence_open = regex::Regex::new(r"^[ \t]{0,3}`{3,}[^\r\n`]*\r?$").unwrap();

    while scan_index < content.len() {
        let Some(json_start) = content[scan_index..].find('{').map(|i| i + scan_index) else {
            break;
        };
        let Some(json_end) = find_matching_brace(content, json_start) else {
            let raw_fragment = &content[json_start..];
            if has_top_level_tool_calls_key(raw_fragment) {
                let mut start = json_start;
                let prefix = &content[..json_start];
                let line_start = prefix
                    .strip_suffix('\n')
                    .unwrap_or(prefix)
                    .rfind('\n')
                    .map_or(0, |i| i + 1);
                let preceding_line = content[line_start..json_start].trim_end_matches(['\r', '\n']);
                if fence_open.is_match(preceding_line)
                    && is_opening_fence_line_at(content, line_start)
                {
                    start = line_start;
                }
                matches.push(Entry {
                    start,
                    end: content.len() - 1,
                    calls: Vec::new(),
                });
                break;
            }
            scan_index = json_start + 1;
            continue;
        };

        let raw_json = &content[json_start..=json_end];
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw_json) {
            if parsed
                .as_object()
                .is_some_and(|o| o.contains_key("tool_calls"))
            {
                let calls = parsed
                    .get("tool_calls")
                    .and_then(|t| t.as_array())
                    .map_or_default(|arr| {
                        arr.iter()
                            .filter_map(|entry| {
                                let id = format!("call_json_{fallback_index}");
                                fallback_index += 1;
                                tool_call_from_json(entry, &id)
                            })
                            .collect::<Vec<_>>()
                    });
                matches.push(Entry {
                    start: json_start,
                    end: json_end,
                    calls,
                });
            }
            scan_index = json_end + 1;
        } else {
            if has_top_level_tool_calls_key(raw_json) {
                matches.push(Entry {
                    start: json_start,
                    end: json_end,
                    calls: Vec::new(),
                });
            }
            scan_index = json_end + 1;
        }
    }

    if matches.is_empty() {
        return ParseToolCallsResult {
            tool_calls: Vec::new(),
            cleaned_content: content.to_string(),
        };
    }

    let mut cleaned = content.to_string();
    let mut tool_calls = Vec::new();
    for entry in matches.iter().rev() {
        for call in entry.calls.iter().rev() {
            tool_calls.insert(0, call.clone());
        }
        cleaned = format!("{}{}", &cleaned[..entry.start], &cleaned[entry.end + 1..]);
    }
    ParseToolCallsResult {
        tool_calls,
        cleaned_content: cleaned.trim().to_string(),
    }
}

/// 空のコードフェンスを除去 (TS stripEmptyCodeFences parity)
fn strip_empty_code_fences(content: &str) -> String {
    let lines: Vec<&str> = content.split('\n').collect();
    let mut output: Vec<String> = Vec::new();
    let mut pending_block: Vec<String> = Vec::new();
    let mut open_fence_length: Option<usize> = None;
    let mut has_block_content = false;

    for line in lines {
        if open_fence_length.is_none() {
            if let Some(open_length) = opening_fence_length(line) {
                open_fence_length = Some(open_length);
                has_block_content = false;
                pending_block = vec![line.to_string()];
            } else {
                output.push(line.to_string());
            }
            continue;
        }

        pending_block.push(line.to_string());
        if let Some(close_length) = closing_fence_length(line) {
            if close_length >= open_fence_length.unwrap() {
                if has_block_content {
                    output.extend(pending_block.clone());
                }
                pending_block.clear();
                open_fence_length = None;
                continue;
            }
        }
        if !line.trim().is_empty() {
            // closeでない行で内容があれば保持対象
            let is_close =
                closing_fence_length(line).is_some_and(|c| c >= open_fence_length.unwrap());
            if !is_close {
                has_block_content = true;
            }
        }
    }

    if !pending_block.is_empty() {
        output.extend(pending_block);
    }
    output.join("\n").trim().to_string()
}

fn parse_xml_tool_calls(content: &str) -> ParseToolCallsResult {
    let re = regex::Regex::new(r"(?i)<tool_call>\s*([\s\S]*?)\s*</tool_call>").unwrap();
    struct Entry {
        start: usize,
        end: usize,
        call: Option<ParsedToolCall>,
    }
    let mut matches = Vec::new();
    for (index, cap) in re.captures_iter(content).enumerate() {
        let full = cap.get(0).unwrap();
        let call = serde_json::from_str::<serde_json::Value>(cap[1].trim())
            .ok()
            .and_then(|v| tool_call_from_json(&v, &format!("call_xml_{index}")));
        matches.push(Entry {
            start: full.start(),
            end: full.end() - 1,
            call,
        });
    }

    if matches.is_empty() {
        return ParseToolCallsResult {
            tool_calls: Vec::new(),
            cleaned_content: content.to_string(),
        };
    }

    let mut cleaned = content.to_string();
    let mut tool_calls = Vec::new();
    for entry in matches.iter().rev() {
        if let Some(call) = &entry.call {
            tool_calls.insert(0, call.clone());
        }
        cleaned = format!("{}{}", &cleaned[..entry.start], &cleaned[entry.end + 1..]);
    }
    ParseToolCallsResult {
        tool_calls,
        cleaned_content: cleaned.trim().to_string(),
    }
}

/// メインエントリ (TS parseToolCallsFromContent parity)
pub fn parse_tool_calls_from_content(content: &str) -> ParseToolCallsResult {
    if content.is_empty() {
        return ParseToolCallsResult {
            tool_calls: Vec::new(),
            cleaned_content: String::new(),
        };
    }

    if let Some(full_json) = parse_full_json_tool_calls(content) {
        return ParseToolCallsResult {
            tool_calls: ensure_unique_tool_call_ids(full_json.tool_calls),
            cleaned_content: strip_empty_code_fences(&full_json.cleaned_content),
        };
    }

    let embedded = parse_embedded_json_tool_calls(content);
    let xml = parse_xml_tool_calls(&embedded.cleaned_content);
    let removed_structured_markup =
        embedded.cleaned_content != content || xml.cleaned_content != embedded.cleaned_content;
    let content_without_xml = if removed_structured_markup {
        strip_empty_code_fences(&xml.cleaned_content)
    } else {
        xml.cleaned_content.clone()
    };
    let matches = collect_matches(&content_without_xml);
    let mut tool_calls: Vec<ParsedToolCall> = embedded
        .tool_calls
        .into_iter()
        .chain(xml.tool_calls)
        .collect();

    if matches.is_empty() {
        return ParseToolCallsResult {
            tool_calls: ensure_unique_tool_call_ids(tool_calls),
            cleaned_content: content_without_xml,
        };
    }

    let mut cleaned = content_without_xml;
    for entry in matches.iter().rev() {
        // レガシー形式: arguments は JSON parse して正規化 (TS parity)
        let arguments = serde_json::from_str::<serde_json::Value>(&entry.raw_json).map_or_else(
            |_| entry.raw_json.clone(),
            |v| normalize_tool_arguments(Some(&v)),
        );
        tool_calls.push(ParsedToolCall {
            id: format!("call_legacy_{}_{}", entry.name, entry.index),
            r#type: "function".to_string(),
            function: ParsedToolCallFunction {
                name: entry.name.clone(),
                arguments,
            },
        });
        cleaned = format!("{}{}", &cleaned[..entry.start], &cleaned[entry.end + 1..]);
    }

    ParseToolCallsResult {
        tool_calls: ensure_unique_tool_call_ids(tool_calls),
        cleaned_content: strip_empty_code_fences(&cleaned).trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_json_parse() {
        let input = r#"{"content": "hello", "tool_calls": [{"id": "x", "function": {"name": "test", "arguments": "{}"}}]}"#;
        let result = parse_tool_calls_from_content(input);
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.tool_calls[0].function.name, "test");
        assert_eq!(result.cleaned_content, "hello");
    }

    #[test]
    fn xml_parse() {
        let input =
            r#"テキスト<tool_call>{"name": "search", "arguments": {"q": "x"}}</tool_call>後続"#;
        let result = parse_tool_calls_from_content(input);
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.tool_calls[0].function.name, "search");
        assert!(!result.cleaned_content.contains("tool_call"));
    }

    #[test]
    fn legacy_format() {
        let input = "返答です\nfunctions.kagi_search:0 {\"q\": \"test\"}";
        let result = parse_tool_calls_from_content(input);
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.tool_calls[0].function.name, "kagi_search");
    }

    #[test]
    fn embedded_json() {
        let input =
            r#"前テキスト {"tool_calls": [{"name": "exa_read", "arguments": {}}]} 後テキスト"#;
        let result = parse_tool_calls_from_content(input);
        assert_eq!(result.tool_calls.len(), 1);
        assert!(!result.cleaned_content.contains("tool_calls"));
    }

    #[test]
    fn incomplete_embedded_json_preserves_unicode_text() {
        let result = parse_tool_calls_from_content("返答です{\"tool_calls\": [");
        assert!(result.tool_calls.is_empty());
        assert_eq!(result.cleaned_content, "返答です");
    }

    #[test]
    fn incomplete_embedded_json_removes_its_opening_fence() {
        for newline in ["\n", "\r\n"] {
            let input = format!("返答です{newline}```json{newline}{{\"tool_calls\": [");
            let result = parse_tool_calls_from_content(&input);
            assert!(result.tool_calls.is_empty());
            assert_eq!(result.cleaned_content, "返答です");
        }
    }

    #[test]
    fn unique_ids() {
        let calls = vec![
            ParsedToolCall {
                id: "a".into(),
                r#type: "function".into(),
                function: ParsedToolCallFunction {
                    name: "x".into(),
                    arguments: "{}".into(),
                },
            },
            ParsedToolCall {
                id: "a".into(),
                r#type: "function".into(),
                function: ParsedToolCallFunction {
                    name: "y".into(),
                    arguments: "{}".into(),
                },
            },
        ];
        let unique = ensure_unique_tool_call_ids(calls);
        assert_ne!(unique[0].id, unique[1].id);
    }
}
