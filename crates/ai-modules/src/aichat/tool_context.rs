//! tool-context.ts の移植。webツールのキャッシュ/進捗管理。
//! ソースキャッシュ・重複抑制・coverage追跡・古いtoolメッセージ圧縮まで TS parity。

use super::types::{OpenaiContent, OpenaiContentPart, OpenaiMessage, OpenaiToolCall};
use std::collections::{HashMap, HashSet};

pub const KAGI_EXTRACT_PAGE_SEPARATOR: &str = "\n\n<!-- kagi-extract-page-break -->\n\n";

/// openai.rs がツール結果の画像を添付する user メッセージに付ける注記の先頭。
pub const TOOL_IMAGE_NOTE_PREFIX: &str = "（システム通知: 直前のツール結果に添付された画像";

const WEB_TOOL_NAMES: [&str; 7] = [
    "exa_search",
    "exa_read",
    "kagi_search",
    "kagi_read",
    "kagi_fastgpt",
    "kagi_summarize",
    "web_source_read",
];

fn stable_stringify(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Array(arr) => {
            format!(
                "[{}]",
                arr.iter()
                    .map(stable_stringify)
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        serde_json::Value::Object(obj) => {
            let mut keys: Vec<&String> = obj.keys().collect();
            keys.sort();
            let inner = keys
                .iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap(),
                        stable_stringify(&obj[*k])
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("{{{inner}}}")
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

pub fn canonical_tool_call_key(call: &OpenaiToolCall) -> String {
    match serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
        Ok(parsed) => format!("{}:{}", call.function.name, stable_stringify(&parsed)),
        Err(_) => format!("{}:{}", call.function.name, call.function.arguments),
    }
}

fn urls_in(text: &str) -> Vec<String> {
    let re = regex::Regex::new(r#"https?://[^\s)\]"']+"#).unwrap();
    let mut seen = HashSet::new();
    re.find_iter(text)
        .map(|m| m.as_str().to_string())
        .filter(|u| seen.insert(u.clone()))
        .collect()
}

fn labeled_urls_in(text: &str) -> Vec<String> {
    let re = regex::Regex::new(r#"(?m)^URL:\s*(https?://[^\s)\]"']+)"#).unwrap();
    let mut seen = HashSet::new();
    re.captures_iter(text)
        .map(|c| c[1].to_string())
        .filter(|u| seen.insert(u.clone()))
        .collect()
}

fn short_hash(text: &str) -> String {
    // TS parity: 単純な31倍ハッシュをbase36で
    let mut hash: u32 = 0;
    for c in text.chars() {
        hash = hash.wrapping_mul(31).wrapping_add(c as u32);
    }
    // base36 変換
    let digits = "0123456789abcdefghijklmnopqrstuvwxyz";
    if hash == 0 {
        return "0".to_string();
    }
    let mut out = String::new();
    let mut n = hash;
    while n > 0 {
        out.insert(0, digits.chars().nth((n % 36) as usize).unwrap());
        n /= 36;
    }
    out
}

#[derive(Debug, Clone)]
pub struct CachedSource {
    pub id: String,
    pub url: Option<String>,
    pub title: String,
    pub content: String,
}

struct SourceReadSpan {
    source_id: String,
    start: usize,
    end: usize,
}

fn parse_source_read_span(text: &str) -> Option<SourceReadSpan> {
    let re = regex::Regex::new(r"(?:^|\n)sourceId:\s*(S\d+)\s*\noffset:\s*(\d+)\s+/ totalChars:\s*\d+\s+/ nextOffset:\s*(\d+)").unwrap();
    let caps = re.captures(text)?;
    let start: usize = caps[2].parse().ok()?;
    let end = start.max(caps[3].parse().ok()?);
    Some(SourceReadSpan {
        source_id: caps[1].to_string(),
        start,
        end,
    })
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("URL:"))
        .unwrap_or("")
        .to_string()
}

fn read_display_section_lengths(raw_result: &str, total_max_characters: usize) -> Vec<usize> {
    let sections: Vec<&str> = raw_result.split(KAGI_EXTRACT_PAGE_SEPARATOR).collect();
    let per_section_max = 800.max(total_max_characters.div_ceil(sections.len().max(1)));
    sections
        .iter()
        .map(|s| s.chars().count().min(per_section_max))
        .collect()
}

fn truncate_read_result_for_display(raw_result: &str, total_max_characters: usize) -> String {
    let lengths = read_display_section_lengths(raw_result, total_max_characters);
    let sections: Vec<&str> = raw_result.split(KAGI_EXTRACT_PAGE_SEPARATOR).collect();
    let mut out = Vec::new();
    for (i, section) in sections.iter().enumerate() {
        let limit = lengths.get(i).copied().unwrap_or(0);
        let mut part = section.chars().take(limit).collect::<String>();
        if section.chars().count() > limit {
            part.push_str("\n...[section truncated; use web_source_read for more]");
        }
        out.push(part);
    }
    out.join(KAGI_EXTRACT_PAGE_SEPARATOR)
}

fn requests_integrated_extraction(
    call: &OpenaiToolCall,
    default_extract_count: Option<usize>,
) -> bool {
    // kagi_search の extractCount 指定は統合抽出を含む (TS parity)。
    // 引数が無い場合は config の extractCount が使われるため、そちらも見る。
    if call.function.name != "kagi_search" {
        return false;
    }
    let arg_extract_count = serde_json::from_str::<serde_json::Value>(&call.function.arguments)
        .ok()
        .and_then(|v| v.get("extractCount").and_then(serde_json::Value::as_u64));
    match arg_extract_count {
        // 明示的な extractCount 引数 (0 を含む) は config より優先する。
        // 負数・非数値は kagi_search_options と同じく「未指定」として config に従う。
        Some(count) => count > 0,
        None => default_extract_count.is_some_and(|c| c > 0),
    }
}

pub struct WebToolContext {
    exact_results: HashMap<String, String>,
    result_hashes: HashMap<String, usize>,
    seen_urls: HashSet<String>,
    sources: HashMap<String, CachedSource>,
    source_coverage: HashMap<String, Vec<(usize, usize)>>,
    source_counter: usize,
    /// config の `kagi.search.extractCount`。ツール引数に extractCount が
    /// 無いとき kagi_search は統合抽出を行うため、重複判定でも同じ既定値を使う。
    kagi_extract_count: Option<usize>,
    pub no_progress_rounds: usize,
}

impl Default for WebToolContext {
    fn default() -> Self {
        Self::new()
    }
}

impl WebToolContext {
    pub fn new() -> Self {
        Self {
            exact_results: HashMap::new(),
            result_hashes: HashMap::new(),
            seen_urls: HashSet::new(),
            sources: HashMap::new(),
            source_coverage: HashMap::new(),
            source_counter: 0,
            kagi_extract_count: None,
            no_progress_rounds: 0,
        }
    }

    pub fn set_kagi_extract_count(&mut self, count: Option<usize>) {
        self.kagi_extract_count = count;
    }

    pub fn is_web_tool(&self, name: &str) -> bool {
        WEB_TOOL_NAMES.contains(&name)
    }

    pub fn cached_call(&self, call: &OpenaiToolCall) -> Option<String> {
        if !self.is_web_tool(&call.function.name) {
            return None;
        }
        if !self
            .exact_results
            .contains_key(&canonical_tool_call_key(call))
        {
            return None;
        }
        if call.function.name == "web_source_read" {
            return Some("同一引数のcache読込は実行済みです。会話内の前回結果を参照し、別範囲を読むか最終回答してください。".to_string());
        }
        Some("同一引数のツール呼び出しは実行済みです。外部APIは再実行していません。会話内の前回結果やsourceIdを参照し、別方針に切り替えるか最終回答してください。".to_string())
    }

    pub fn clear_source_read_exact_results(&mut self) {
        self.exact_results
            .retain(|k, _| !k.starts_with("web_source_read:"));
    }

    fn add_source_coverage(&mut self, source_id: &str, start: usize, end: usize) {
        if end <= start {
            return;
        }
        let mut intervals = self
            .source_coverage
            .get(source_id)
            .cloned()
            .unwrap_or_default();
        intervals.push((start, end));
        intervals.sort_by_key(|(s, _)| *s);
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (s, e) in intervals {
            if let Some(last) = merged.last_mut() {
                if s <= last.1 {
                    last.1 = last.1.max(e);
                    continue;
                }
            }
            merged.push((s, e));
        }
        self.source_coverage.insert(source_id.to_string(), merged);
    }

    fn uncovered_source_length(&self, source_id: &str, start: usize, end: usize) -> usize {
        if end <= start {
            return 0;
        }
        let mut covered = 0usize;
        for (s, e) in self
            .source_coverage
            .get(source_id)
            .cloned()
            .unwrap_or_default()
        {
            covered += end.min(e).saturating_sub(start.max(s));
        }
        (end - start).saturating_sub(covered)
    }

    pub fn cache_source(&mut self, content: &str) -> CachedSource {
        let url = labeled_urls_in(content)
            .first()
            .cloned()
            .or_else(|| urls_in(content).first().cloned());
        self.source_counter += 1;
        let source = CachedSource {
            id: format!("S{}", self.source_counter),
            url,
            title: first_line(content).chars().take(160).collect(),
            content: content.to_string(),
        };
        self.sources.insert(source.id.clone(), source.clone());
        source
    }

    pub fn cache_sources(
        &mut self,
        content: &str,
        split_numbered_entries: bool,
    ) -> Vec<CachedSource> {
        let parts: Vec<String> = if content.contains(KAGI_EXTRACT_PAGE_SEPARATOR) {
            content
                .split(KAGI_EXTRACT_PAGE_SEPARATOR)
                .map(std::string::ToString::to_string)
                .collect()
        } else if split_numbered_entries {
            // 番号付きエントリ境界で分割 (TS parity — \n\n(?=boundary) と同等)。
            // Rust regex は lookahead 非対応のため、空行区切りチャンクの先頭が
            // 境界パターンに合致する場所で新パートを開始する
            let boundary =
                regex::Regex::new(r"^(?:\[\d+\] |Interesting finds:|Interesting news:)").unwrap();
            let chunks: Vec<&str> = content.split("\n\n").collect();
            let mut parts: Vec<String> = Vec::new();
            let mut current = String::new();
            for chunk in &chunks {
                if boundary.is_match(chunk) && !current.is_empty() {
                    parts.push(current.clone());
                    current.clear();
                }
                if !current.is_empty() {
                    current.push_str("\n\n");
                }
                current.push_str(chunk);
            }
            if !current.is_empty() {
                parts.push(current);
            }
            if parts.is_empty() {
                vec![content.to_string()]
            } else {
                parts
            }
        } else {
            vec![content.to_string()]
        };
        parts.iter().map(|p| self.cache_source(p)).collect()
    }

    pub fn get_source(&self, id: &str) -> Option<&CachedSource> {
        self.sources
            .get(&id.trim().to_uppercase())
            .or_else(|| self.sources.get(id.trim()))
    }

    /// ツール結果の登録 (TS registerResult parity)。
    /// 重複/既出/同結果の検出でresultを書き換え、progressを返す
    pub fn register_result(&mut self, call: &OpenaiToolCall, raw_result: &str) -> (String, bool) {
        if !self.is_web_tool(&call.function.name) {
            return (raw_result.to_string(), true);
        }
        let key = canonical_tool_call_key(call);
        let hash = short_hash(raw_result);
        let repeat_count = self.result_hashes.get(&hash).copied().unwrap_or(0) + 1;
        self.result_hashes.insert(hash, repeat_count);
        let urls = labeled_urls_in(raw_result);
        let new_urls: Vec<&String> = urls
            .iter()
            .filter(|u| !self.seen_urls.contains(*u))
            .collect();

        let is_error = raw_result.starts_with("Error:");
        let is_search = call.function.name.ends_with("_search");
        let is_source_read = call.function.name == "web_source_read";
        let mut progress = !is_error && repeat_count == 1;
        let mut result = raw_result.to_string();
        let mut source_read_span: Option<SourceReadSpan> = None;
        let mut source_read_new_chars = 0usize;

        if !is_error && is_source_read {
            progress = false;
            source_read_span = parse_source_read_span(raw_result);
            if let Some(span) = &source_read_span {
                source_read_new_chars =
                    self.uncovered_source_length(&span.source_id, span.start, span.end);
                progress = source_read_new_chars > 0;
            }
        }

        if !is_error
            && is_search
            && !urls.is_empty()
            && new_urls.is_empty()
            && !requests_integrated_extraction(call, self.kagi_extract_count)
        {
            progress = false;
            result = "検索結果はすべて既出でした。同じ方針の検索を繰り返さず、既読ソースの続きを読むか、検索語/対象を変えるか、十分なら最終回答してください。".to_string();
        } else if !is_error && !is_source_read && repeat_count > 1 {
            progress = false;
            result = "このツール結果は前回と同じでした。同じ操作を繰り返さず、別方針に切り替えるか最終回答してください。".to_string();
        } else if !is_error && !is_source_read {
            let sources = self.cache_sources(raw_result, is_search);
            let mut seen_ids = HashSet::new();
            let source_id_list: Vec<String> = sources
                .iter()
                .map(|s| s.id.clone())
                .filter(|id| seen_ids.insert(id.clone()))
                .collect();
            let source_label = if source_id_list.len() == 1 {
                "sourceId"
            } else {
                "sourceIds"
            };
            let cached_chars: usize = sources.iter().map(|s| s.content.chars().count()).sum();
            let is_read = call.function.name.ends_with("_read");
            let display_result = if is_read {
                truncate_read_result_for_display(raw_result, 8000)
            } else if raw_result.chars().count() > 4000 {
                format!(
                    "{}\n...[truncated for context; full text is cached]",
                    crate::util::truncate_chars(raw_result, 4000)
                )
            } else {
                raw_result.to_string()
            };
            result = format!(
                "{display_result}\n\n[{source_label}: {} / cachedChars: {cached_chars}。続きや別箇所が必要なら sourceId を1件指定して web_source_read を使い、同じURLを再取得しないでください]",
                source_id_list.join(", ")
            );

            if is_read {
                let display_lengths = read_display_section_lengths(raw_result, 8000);
                for (index, source) in sources.iter().enumerate() {
                    self.add_source_coverage(
                        &source.id.clone(),
                        0,
                        display_lengths.get(index).copied().unwrap_or(0),
                    );
                }
            }
        } else if !is_error && is_source_read {
            if let Some(span) = &source_read_span {
                self.add_source_coverage(&span.source_id.clone(), span.start, span.end);
                let coverage_note = if source_read_new_chars == 0 {
                    "新規部分なし（既読範囲です）".to_string()
                } else {
                    format!("新規部分およそ{source_read_new_chars}文字")
                };
                result = format!("{raw_result}\n\n[cache読込: {coverage_note}。十分なら追加のcache読込をせず最終回答してください]");
            }
        }

        for url in labeled_urls_in(&result) {
            self.seen_urls.insert(url);
        }
        if !is_error {
            self.exact_results.insert(key, result.clone());
        }
        (result, progress)
    }

    pub fn finish_round(&mut self, progress: bool) -> usize {
        self.no_progress_rounds = if progress {
            0
        } else {
            self.no_progress_rounds + 1
        };
        self.no_progress_rounds
    }

    /// web_source_read の実行 (TS readSource parity — offset/query両対応)
    pub fn read_source(&self, args: &serde_json::Value) -> String {
        let Some(source_id) = args.get("sourceId").and_then(|s| s.as_str()) else {
            return "Error: web_source_read requires a \"sourceId\" string.".to_string();
        };
        let Some(source) = self.get_source(source_id) else {
            return format!(
                "Error: source \"{source_id}\" is not available in this research session."
            );
        };
        let max_characters = args
            .get("maxCharacters")
            .and_then(serde_json::Value::as_u64)
            .map_or(4000, |m| m as usize)
            .clamp(1, 8000);
        let query = args
            .get("query")
            .and_then(|q| q.as_str())
            .map_or("", str::trim);
        let total_chars = source.content.chars().count();
        if !query.is_empty() {
            let lower = source.content.to_lowercase();
            if let Some(index) = lower.find(&query.to_lowercase()) {
                // `find` はバイト位置を返すため、文字位置へ変換してから
                // chars() ベースのスライスと揃える。
                let match_char = lower[..index].chars().count();
                let start = match_char.saturating_sub(max_characters / 3);
                let end = (start + max_characters).min(total_chars);
                let slice: String = source
                    .content
                    .chars()
                    .skip(start)
                    .take(end - start)
                    .collect();
                return format!(
                    "{}\nURL: {}\nsourceId: {}\noffset: {} / totalChars: {} / nextOffset: {}\n{}",
                    source.title,
                    source.url.clone().unwrap_or_else(|| "(no url)".to_string()),
                    source.id,
                    start,
                    total_chars,
                    end,
                    slice
                );
            }
        }
        let offset = args
            .get("offset")
            .and_then(serde_json::Value::as_u64)
            .map_or(0, |o| o as usize);
        if offset >= total_chars {
            return format!(
                "sourceId {} has no more content at offset {}.",
                source.id, offset
            );
        }
        let end = (offset + max_characters).min(total_chars);
        let slice: String = source
            .content
            .chars()
            .skip(offset)
            .take(end - offset)
            .collect();
        format!(
            "{}\nURL: {}\nsourceId: {}\noffset: {} / totalChars: {} / nextOffset: {}\n{}",
            source.title,
            source.url.clone().unwrap_or_else(|| "(no url)".to_string()),
            source.id,
            offset,
            total_chars,
            end,
            slice
        )
    }
}

/// 古い tool メッセージの圧縮 (TS compactOldToolMessages parity)。
/// 直近 keep_full 件以外で長いツール結果をソース参照へ置き換える
pub fn compact_old_tool_messages(messages: &mut [OpenaiMessage], keep_full: usize) -> usize {
    let keep_images = usize::from(keep_full > 1);
    let image_compacted = compact_old_image_messages(messages, keep_images);
    let last_tool_call_index = messages
        .iter()
        .rposition(|m| {
            matches!(
                m,
                OpenaiMessage::Assistant {
                    tool_calls: Some(tc),
                    ..
                } if !tc.is_empty()
            )
        })
        .map_or(-1, |i| i as i64);
    let boundary = if last_tool_call_index == -1 {
        messages.len()
    } else {
        last_tool_call_index as usize
    };
    let indexes: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(i, m)| matches!(m, OpenaiMessage::Tool { .. }) && *i < boundary)
        .map(|(i, _)| i)
        .collect();
    let mut compacted = 0;
    let keep_from = indexes.len().saturating_sub(keep_full);
    let re_source_ids = regex::Regex::new(r"\[sourceIds?: ([^\]/]+) / cachedChars:").unwrap();
    for &index in indexes.iter().take(keep_from) {
        let OpenaiMessage::Tool {
            content: tm_content,
            ..
        } = &messages[index]
        else {
            continue;
        };
        let content = tm_content.clone();
        if content.len() <= 900 || content.starts_with("[compacted tool result]") {
            continue;
        }
        let source_ids = re_source_ids
            .captures(&content)
            .map(|c| c[1].to_string())
            .or_else(|| parse_source_read_span(&content).map(|s| s.source_id));
        let Some(source_ids) = source_ids else {
            continue;
        };
        if let OpenaiMessage::Tool {
            content: tm_content,
            ..
        } = &mut messages[index]
        {
            *tm_content = format!(
                "[compacted tool result — 内容は {source_ids} としてキャッシュ済み。web_source_read で再取得可能]"
            );
            compacted += 1;
        }
    }
    compacted + image_compacted
}

/// 古い画像メッセージの画像 part をテキストに置き換える。
/// 直近 keep_images 件以外の画像を落とし、リクエストサイズの増加を防ぐ。
fn compact_old_image_messages(messages: &mut [OpenaiMessage], keep_images: usize) -> usize {
    let indexes: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            matches!(
                m,
                OpenaiMessage::User {
                    content: OpenaiContent::Parts(parts),
                } if parts
                    .iter()
                    .any(|p| matches!(p, OpenaiContentPart::ImageUrl { .. }))
                    && parts.iter().any(|p| matches!(
                        p,
                        OpenaiContentPart::Text { text, .. }
                            if text.starts_with(TOOL_IMAGE_NOTE_PREFIX)
                    ))
            )
        })
        .map(|(i, _)| i)
        .collect();
    let keep_from = indexes.len().saturating_sub(keep_images);
    let mut compacted = 0;
    for &index in indexes.iter().take(keep_from) {
        let OpenaiMessage::User {
            content: OpenaiContent::Parts(parts),
        } = &mut messages[index]
        else {
            continue;
        };
        let mut replaced = false;
        for part in parts.iter_mut() {
            if matches!(part, OpenaiContentPart::ImageUrl { .. }) {
                *part = OpenaiContentPart::Text {
                    r#type: "text".to_string(),
                    text: "[image omitted: 以前の画像は圧縮されました]".to_string(),
                };
                replaced = true;
            }
        }
        if replaced {
            compacted += 1;
        }
    }
    compacted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aichat::types::OpenaiImageUrl;

    fn image_message(url: &str, text: &str) -> OpenaiMessage {
        OpenaiMessage::User {
            content: OpenaiContent::Parts(vec![
                OpenaiContentPart::Text {
                    r#type: "text".to_string(),
                    text: text.to_string(),
                },
                OpenaiContentPart::ImageUrl {
                    r#type: "image_url".to_string(),
                    image_url: OpenaiImageUrl {
                        url: url.to_string(),
                    },
                },
            ]),
        }
    }

    fn has_image(message: &OpenaiMessage) -> bool {
        matches!(
            message,
            OpenaiMessage::User {
                content: OpenaiContent::Parts(parts),
            } if parts
                .iter()
                .any(|p| matches!(p, OpenaiContentPart::ImageUrl { .. }))
        )
    }

    fn kagi_search_call(arguments: &str) -> OpenaiToolCall {
        OpenaiToolCall {
            id: "call-1".to_string(),
            r#type: "function".to_string(),
            function: super::super::types::OpenaiToolCallFunction {
                name: "kagi_search".to_string(),
                arguments: arguments.to_string(),
            },
        }
    }

    #[test]
    fn integrated_extraction_uses_config_default_when_arg_missing() {
        let no_arg = kagi_search_call(r#"{"query":"rust"}"#);
        assert!(requests_integrated_extraction(&no_arg, Some(3)));
        assert!(!requests_integrated_extraction(&no_arg, None));

        // 明示的な extractCount: 0 は config の既定値より優先して抽出を無効化する
        let zero = kagi_search_call(r#"{"query":"rust","extractCount":0}"#);
        assert!(!requests_integrated_extraction(&zero, Some(3)));

        let five = kagi_search_call(r#"{"query":"rust","extractCount":5}"#);
        assert!(requests_integrated_extraction(&five, Some(3)));

        // 負数は kagi_search_options と同じく未指定扱いで config の既定値に従う
        let negative = kagi_search_call(r#"{"query":"rust","extractCount":-1}"#);
        assert!(requests_integrated_extraction(&negative, Some(3)));
        assert!(!requests_integrated_extraction(&negative, None));
    }

    #[test]
    fn old_image_messages_are_compacted() {
        let mut messages = vec![
            image_message("data:image/png;base64,USER", "user question"),
            image_message(
                "data:image/png;base64,AAA",
                &format!("{TOOL_IMAGE_NOTE_PREFIX} 1 件。"),
            ),
            image_message(
                "data:image/png;base64,BBB",
                &format!("{TOOL_IMAGE_NOTE_PREFIX} 1 件。"),
            ),
        ];
        let compacted = compact_old_tool_messages(&mut messages, 2);
        assert_eq!(compacted, 1);
        assert!(has_image(&messages[0]));
        assert!(!has_image(&messages[1]));
        assert!(has_image(&messages[2]));

        let mut messages = vec![
            image_message("data:image/png;base64,USER", "user question"),
            image_message(
                "data:image/png;base64,AAA",
                &format!("{TOOL_IMAGE_NOTE_PREFIX} 1 件。"),
            ),
        ];
        let compacted = compact_old_tool_messages(&mut messages, 1);
        assert_eq!(compacted, 1);
        assert!(has_image(&messages[0]));
        assert!(!has_image(&messages[1]));
    }
}
