//! mcp-tools.ts の移植。MCP ツール統合。
//! 名前空間 (`mcp__server__tool` 64文字ハッシュ)・スキーマサニタイズ・
//! パターンマッチ allow/deny・ポリシー (master/第三者コンテキスト) は
//! TS parity で完全実装。トランスポートは streamable-http と stdio を素の
//! JSON-RPC で実装し、legacy SSE は未対応。

use super::types::{OpenaiFunctionTool, OpenaiFunctionToolDef, OpenaiToolCall};
use ai_core::media::MediaStore;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;

pub use ai_config::McpServerConfig;

const DEFAULT_TIMEOUT_MS: u64 = 10_000;
const DEFAULT_MAX_CALLS_PER_TURN: usize = 4;
const DEFAULT_MAX_TOOLS_PER_SERVER: usize = 50;
const DISCOVERY_TTL_MS: i64 = 5 * 60_000;
const CONNECT_FAILURE_RETRY_MS: i64 = 60_000;
const MAX_TOOL_RESULT_CHARS: usize = 4000;
const MAX_OMISSION_NOTES_BYTES: usize = 1024;
const MAX_DESCRIPTION_CHARS: usize = 1000;
const OPENAI_TOOL_NAME_MAX_CHARS: usize = 64;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn truncate(value: &str, max: usize) -> String {
    if value.len() > max {
        // UTF-8 文字境界で切る (バイト切断はパニックする)
        let mut end = max;
        while end > 0 && !value.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &value[..end])
    } else {
        value.to_string()
    }
}

fn sanitize_component(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn hash_name(value: &str, salt: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    format!("{value}{salt}").hash(&mut hasher);
    format!("{:x}", hasher.finish())[..8].to_string()
}

/// 公開ツール名の生成 (TS exposeMcpToolName parity — 64文字制限+ハッシュ衝突回避)
pub fn expose_mcp_tool_name(
    server_name: &str,
    tool_name: &str,
    is_taken: &dyn Fn(&str) -> bool,
) -> String {
    let base = format!(
        "mcp__{}__{}",
        sanitize_component(server_name),
        sanitize_component(tool_name)
    );
    let make_candidate = |salt: &str| -> String {
        if base.len() <= OPENAI_TOOL_NAME_MAX_CHARS && salt.is_empty() {
            return base.clone();
        }
        let hash = hash_name(&base, salt);
        let prefix_length = OPENAI_TOOL_NAME_MAX_CHARS - hash.len() - 2;
        let prefix: String = base.chars().take(prefix_length).collect();
        format!("{prefix}__{hash}")
    };

    let mut salt = String::new();
    let mut candidate = make_candidate(&salt);
    let mut index = 1;
    while is_taken(&candidate) {
        salt = index.to_string();
        candidate = make_candidate(&salt);
        index += 1;
    }
    candidate
}

fn matches_tool_pattern(pattern: &str, tool_name: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return tool_name.starts_with(prefix);
    }
    pattern == tool_name
}

fn matches_any_pattern(patterns: &[String], tool_name: &str) -> bool {
    patterns.iter().any(|p| matches_tool_pattern(p, tool_name))
}

/// スキーマのサニタイズ (TS sanitizeMcpInputSchema parity — $schema/x-除去)
pub fn sanitize_mcp_input_schema(input: &serde_json::Value) -> serde_json::Value {
    fn is_name_map_key(key: &str) -> bool {
        [
            "properties",
            "patternProperties",
            "dependentSchemas",
            "$defs",
            "definitions",
        ]
        .contains(&key)
    }
    fn sanitize_node(value: &serde_json::Value, preserve_keys: bool) -> serde_json::Value {
        match value {
            serde_json::Value::Array(arr) => {
                serde_json::Value::Array(arr.iter().map(|e| sanitize_node(e, false)).collect())
            }
            serde_json::Value::Object(obj) => {
                let mut out = serde_json::Map::new();
                for (key, entry) in obj {
                    if !preserve_keys && (key == "$schema" || key.starts_with("x-")) {
                        continue;
                    }
                    out.insert(key.clone(), sanitize_node(entry, is_name_map_key(key)));
                }
                serde_json::Value::Object(out)
            }
            other => other.clone(),
        }
    }

    let sanitized = sanitize_node(input, false);
    if !sanitized.is_object() || sanitized.get("type").and_then(|t| t.as_str()) != Some("object") {
        return serde_json::json!({ "type": "object", "properties": {} });
    }
    let mut out = sanitized.clone();
    if !out
        .get("properties")
        .is_some_and(serde_json::Value::is_object)
    {
        out["properties"] = serde_json::json!({});
    }
    out["type"] = serde_json::json!("object");
    out
}

pub struct McpToolRuntimePolicy {
    pub is_master: bool,
    pub has_third_party_context: bool,
}

fn server_allowed_for_policy(config: &McpServerConfig, policy: &McpToolRuntimePolicy) -> bool {
    if !policy.is_master && config.allow_non_master != Some(true) {
        return false;
    }
    if policy.has_third_party_context && config.allow_in_third_party_context != Some(true) {
        return false;
    }
    true
}

fn should_expose_tool(config: &McpServerConfig, tool_name: &str) -> bool {
    let allowed = config
        .allow_tools
        .as_ref()
        .is_none_or(|patterns| matches_any_pattern(patterns, tool_name));
    let denied = config
        .deny_tools
        .as_ref()
        .is_some_and(|patterns| matches_any_pattern(patterns, tool_name));
    allowed && !denied
}

#[derive(Debug, Clone)]
pub struct ConnectedMcpTool {
    pub server_name: String,
    pub original_name: String,
    pub exposed_name: String,
    pub description: Option<String>,
    pub input_schema: serde_json::Value,
    /// 1ターンあたりの呼び出し上限。`None` は無制限。
    pub max_calls_per_turn: Option<usize>,
    allow_in_third_party_context: bool,
}

fn build_tool_description(
    server_name: &str,
    tool_name: &str,
    description: Option<&str>,
    title: Option<&str>,
) -> String {
    let original = description
        .filter(|d| !d.trim().is_empty())
        .or(title.filter(|t| !t.trim().is_empty()))
        .unwrap_or("説明なし");
    truncate(
        &format!("MCP server \"{server_name}\" の tool \"{tool_name}\"。{original}"),
        MAX_DESCRIPTION_CHARS,
    )
}

fn content_block_summary(block: &serde_json::Value) -> serde_json::Value {
    let Some(block_type) = block.get("type").and_then(|t| t.as_str()) else {
        return serde_json::json!("[unknown content]");
    };
    match block_type {
        "text" => serde_json::json!({
            "type": "text",
            "text": block.get("text").and_then(|t| t.as_str()).unwrap_or(""),
        }),
        "image" => serde_json::json!({
            "type": "image",
            "mimeType": block.get("mimeType").and_then(|m| m.as_str()).unwrap_or("unknown"),
        }),
        "audio" => serde_json::json!({
            "type": "audio",
            "mimeType": block.get("mimeType").and_then(|m| m.as_str()).unwrap_or("unknown"),
            "dataLength": block.get("data").and_then(|d| d.as_str()).map_or(0, str::len),
        }),
        "resource" => serde_json::json!({
            "type": "resource",
            "uri": block.get("resource").and_then(|r| r.get("uri")).and_then(|u| u.as_str()).unwrap_or(""),
            "mimeType": block.get("resource").and_then(|r| r.get("mimeType")).and_then(|m| m.as_str()).unwrap_or("unknown"),
            "blobLength": block.get("resource").and_then(|r| r.get("blob")).and_then(|b| b.as_str()).map_or(0, str::len),
        }),
        "resource_link" => serde_json::json!({
            "type": "resource_link",
            "uri": block.get("uri").and_then(|u| u.as_str()).unwrap_or(""),
            "mimeType": block.get("mimeType").and_then(|m| m.as_str()).unwrap_or("unknown"),
            "name": block.get("name").and_then(|n| n.as_str()).unwrap_or(""),
        }),
        other => serde_json::json!(format!("[{other} content]")),
    }
}

/// MCP の image content を LLM に渡すための上限。
pub const MAX_TOOL_IMAGES: usize = 4;
pub const MAX_TOOL_IMAGE_BASE64_CHARS: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpImage {
    pub mime_type: String,
    pub data: String,
    pub media_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct McpToolOutput {
    pub text: String,
    pub images: Vec<McpImage>,
}

fn is_supported_image_mime(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    )
}

fn register_base64_media(
    store: &MediaStore,
    data: &str,
    mime_type: &str,
) -> Option<ai_core::media::MediaRef> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    store.put(mime_type, bytes, None)
}

/// MCP ツール結果をテキストと画像に分ける。画像は base64 のまま保持し、
/// 呼び出し側で LLM の image_url として渡す。
pub fn format_mcp_tool_output(result: &serde_json::Value) -> McpToolOutput {
    format_mcp_tool_output_with_media(result, None)
}

/// `media_store` があれば画像・音声・resource blob を保存し、結果テキストに
/// `mediaId` を含める。アップロード capability はこの ID でメディアを参照する。
pub fn format_mcp_tool_output_with_media(
    result: &serde_json::Value,
    media_store: Option<&MediaStore>,
) -> McpToolOutput {
    if result.get("isError").and_then(serde_json::Value::as_bool) == Some(true) {
        let content = result
            .get("content")
            .and_then(|c| c.as_array())
            .map_or_default(|arr| {
                arr.iter()
                    .filter_map(|b| {
                        b.get("text")
                            .and_then(|t| t.as_str())
                            .map(std::string::ToString::to_string)
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        return McpToolOutput {
            text: format!(
                "Error: MCP tool error: {}",
                truncate(&content, MAX_TOOL_RESULT_CHARS)
            ),
            images: Vec::new(),
        };
    }
    let content = result.get("content").and_then(|c| c.as_array());
    let Some(blocks) = content else {
        return McpToolOutput {
            text: "(no content)".to_string(),
            images: Vec::new(),
        };
    };
    let mut text_parts: Vec<String> = Vec::new();
    let mut non_text: Vec<serde_json::Value> = Vec::new();
    let mut images: Vec<McpImage> = Vec::new();
    let mut omitted_counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut omitted_media: Vec<String> = Vec::new();
    for block in blocks {
        match block.get("type").and_then(|t| t.as_str()) {
            Some("text") => {
                if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                    text_parts.push(text.to_string());
                }
            }
            Some("image") => {
                let mime_type = block
                    .get("mimeType")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_string();
                let data = block.get("data").and_then(|d| d.as_str()).unwrap_or("");
                let omitted_reason = if !is_supported_image_mime(&mime_type) {
                    Some("unsupported format")
                } else if data.is_empty() {
                    Some("empty data")
                } else if data.len() > MAX_TOOL_IMAGE_BASE64_CHARS {
                    Some("size limit")
                } else if images.len() >= MAX_TOOL_IMAGES {
                    Some("count limit")
                } else {
                    None
                };
                let media_id = media_store
                    .and_then(|store| register_base64_media(store, data, &mime_type))
                    .map(|media| media.id);
                if let Some(reason) = omitted_reason {
                    *omitted_counts
                        .entry((reason.to_string(), mime_type.clone()))
                        .or_insert(0) += 1;
                    if let Some(media_id) = media_id {
                        omitted_media.push(format!(
                            "[image omitted ({reason}): {mime_type}, mediaId={media_id}]"
                        ));
                    }
                } else {
                    images.push(McpImage {
                        mime_type: mime_type.clone(),
                        data: data.to_string(),
                        media_id: media_id.clone(),
                    });
                    match (media_store.is_some(), media_id.as_deref()) {
                        (true, Some(media_id)) => {
                            text_parts.push(format!("[image: {mime_type}, mediaId={media_id}]"));
                        }
                        (true, None) => {
                            text_parts.push(format!("[image: {mime_type}] (mediaId unavailable)"));
                        }
                        (false, _) => text_parts.push(format!("[image: {mime_type}]")),
                    }
                }
            }
            Some("audio") => {
                let mime_type = block
                    .get("mimeType")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_string();
                let data = block.get("data").and_then(|d| d.as_str()).unwrap_or("");
                let media_id = media_store
                    .and_then(|store| register_base64_media(store, data, &mime_type))
                    .map(|media| media.id);
                if let Some(media_id) = media_id {
                    text_parts.push(format!("[audio: {mime_type}, mediaId={media_id}]"));
                } else if !data.is_empty() {
                    if media_store.is_some() {
                        text_parts.push(format!("[audio: {mime_type}] (mediaId unavailable)"));
                    } else {
                        text_parts.push(format!("[audio: {mime_type}]"));
                    }
                }
                non_text.push(content_block_summary(block));
            }
            Some("resource") => {
                let resource = block.get("resource");
                let text = resource
                    .and_then(|r| r.get("text"))
                    .and_then(|t| t.as_str());
                if let Some(text) = text {
                    text_parts.push(text.to_string());
                }
                let mime_type = resource
                    .and_then(|r| r.get("mimeType"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("");
                let blob = resource
                    .and_then(|r| r.get("blob"))
                    .and_then(|b| b.as_str())
                    .unwrap_or("");
                let media_id = media_store
                    .and_then(|store| register_base64_media(store, blob, mime_type))
                    .map(|media| media.id);
                if let Some(media_id) = media_id {
                    text_parts.push(format!("[resource: {mime_type}, mediaId={media_id}]"));
                } else if !blob.is_empty() && media_store.is_some() {
                    text_parts.push(format!("[resource: {mime_type}] (mediaId unavailable)"));
                } else if blob.is_empty() {
                    let uri = resource
                        .and_then(|r| r.get("uri"))
                        .and_then(|u| u.as_str())
                        .unwrap_or("");
                    if !uri.is_empty() {
                        text_parts.push(format!("[resource: {uri}]"));
                    }
                }
                non_text.push(content_block_summary(block));
            }
            Some("resource_link") => {
                let uri = block.get("uri").and_then(|u| u.as_str()).unwrap_or("");
                if !uri.is_empty() {
                    text_parts.push(format!("[resource_link: {uri}]"));
                }
                non_text.push(content_block_summary(block));
            }
            _ => non_text.push(content_block_summary(block)),
        }
    }
    let mut out = text_parts.join("\n");
    if !non_text.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!(
            "[non-text content: {}]",
            serde_json::to_string(&non_text).unwrap_or_default()
        ));
    }
    if out.is_empty() {
        out = "(no content)".to_string();
    }
    if omitted_counts.is_empty() && omitted_media.is_empty() {
        out = truncate(&out, MAX_TOOL_RESULT_CHARS);
    } else {
        let mut note_lines: Vec<String> = omitted_counts
            .iter()
            .map(|((reason, mime_type), count)| {
                format!("[image omitted ({reason}) x{count}: {mime_type}]")
            })
            .collect();
        note_lines.extend(omitted_media);
        let raw_notes = note_lines.join("\n");
        let notes = truncate(&raw_notes, MAX_OMISSION_NOTES_BYTES);
        let reserve = notes.len() + 1;
        let base_limit = MAX_TOOL_RESULT_CHARS.saturating_sub(reserve + 3);
        let mut combined = truncate(&out, base_limit);
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&notes);
        out = combined;
    }
    McpToolOutput { text: out, images }
}

/// MCP ツール結果のテキスト部分 (TS formatMcpToolResult parity)
pub fn format_mcp_tool_result(result: &serde_json::Value) -> String {
    format_mcp_tool_output(result).text
}

/// streamable-http トランスポートによる MCP サーバー接続。
/// JSON-RPC を素で実装 (initialize → tools/list → tools/call)
/// stdio トランスポート用 MCP クライアント (TS parity — 子プロセスと
/// 改行区切り JSON-RPC で通信する)。プロセスは最初の利用時に起動し、
/// リクエスト単位で stdin/stdout をやり取りする
pub struct StdioMcpClient {
    command: String,
    args: Vec<String>,
    timeout_ms: u64,
    discovery_timeout_ms: u64,
    /// プロセスハンドル (終了検知用) と入出力パイプ。rpc はこの Mutex で
    /// リクエスト〜レスポンスを直列化し、BufReader を使い回す
    inner: Mutex<StdioState>,
    next_id: std::sync::atomic::AtomicI64,
}

struct StdioState {
    child: Option<tokio::process::Child>,
    stdin: Option<tokio::process::ChildStdin>,
    reader: Option<tokio::io::BufReader<tokio::process::ChildStdout>>,
    initialized: bool,
}

impl StdioMcpClient {
    pub fn new(command: String, args: Vec<String>) -> Self {
        Self {
            command,
            args,
            timeout_ms: DEFAULT_TIMEOUT_MS * 3,
            discovery_timeout_ms: DEFAULT_TIMEOUT_MS * 3,
            inner: Mutex::new(StdioState {
                child: None,
                stdin: None,
                reader: None,
                initialized: false,
            }),
            next_id: std::sync::atomic::AtomicI64::new(1),
        }
    }

    #[must_use]
    pub fn with_timeout(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms.max(1);
        self
    }

    /// 子プロセスが生きていれば再利用、死んでいれば再起動。
    /// 呼び出し側は inner のロックを保持したまま使うこと
    async fn ensure_spawned(
        state: &mut StdioState,
        command: &str,
        args: &[String],
    ) -> Result<(), String> {
        if let Some(child) = state.child.as_mut() {
            if child.try_wait().ok().flatten().is_none() {
                return Ok(());
            }
            // 死んでいる — パイプごと破棄して再起動
            state.stdin = None;
            state.reader = None;
            state.child = None;
            state.initialized = false;
        }
        // 環境変数は最小限だけ渡す (SEC — Misskey トークン等が
        // 外部 MCP サーバーへ漏れるのを防ぐ。TS より厳しい hardening)
        let mut child = tokio::process::Command::new(command)
            .args(args)
            // クライアント破棄・再起動時に子プロセスが孤児として残らないようにする
            .kill_on_drop(true)
            .env_clear()
            .env(
                "PATH",
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
            )
            .env(
                "HOME",
                std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string()),
            )
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("MCP stdio spawn failed: {e}"))?;
        state.stdin = child.stdin.take();
        state.reader = child.stdout.take().map(tokio::io::BufReader::new);
        state.child = Some(child);
        Ok(())
    }

    /// 1リクエストを送り、対応する id のレスポンスを1行読む。
    /// inner のロックで直列化し、BufReader を使い回すため
    /// 通知などの interleave データも失われない
    /// stdin/reader を分割借用して1回のリクエスト往復を行う。
    /// 呼び出し側は inner のロックを保持していること
    async fn roundtrip(
        state: &mut StdioState,
        id: i64,
        method: &str,
        params: serde_json::Value,
        timeout_ms: u64,
    ) -> Result<serde_json::Value, String> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let payload = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let line = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
        {
            let stdin = state.stdin.as_mut().ok_or("MCP stdio stdin closed")?;
            stdin
                .write_all(format!("{line}\n").as_bytes())
                .await
                .map_err(|e| format!("MCP stdio write failed: {e}"))?;
            stdin.flush().await.map_err(|e| e.to_string())?;
        }
        // stdin/reader は別フィールドの分割借用として同時に持つ
        let state_ref = &mut *state;
        let reader = state_ref.reader.as_mut().ok_or("MCP stdio stdout closed")?;
        let mut stdin_ref = state_ref.stdin.as_mut();
        let timeout = std::time::Duration::from_millis(timeout_ms.max(1));
        let read_loop = async {
            loop {
                let mut buf = String::new();
                let n = reader
                    .read_line(&mut buf)
                    .await
                    .map_err(|e| format!("MCP stdio read failed: {e}"))?;
                if n == 0 {
                    return Err("MCP stdio process closed stdout".to_string());
                }
                let Ok(parsed) = serde_json::from_str::<serde_json::Value>(buf.trim()) else {
                    continue;
                };
                // method を持つものはサーバーからのリクエスト/通知でレスポンスではない。
                // ping には空 result で応答し (応答しないとサーバー側が切断しうる)、
                // それ以外は読み飛ばす
                if parsed.get("method").is_some() {
                    if parsed.get("method").and_then(|m| m.as_str()) == Some("ping") {
                        // JSON-RPC の id は文字列も有効 — 値をそのまま echo する
                        if let Some(ping_id) = parsed.get("id").cloned() {
                            let pong = serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": ping_id,
                                "result": {},
                            });
                            if let Some(stdin) = stdin_ref.as_deref_mut() {
                                let line = serde_json::to_string(&pong).unwrap_or_default();
                                let _ = stdin.write_all(format!("{line}\n").as_bytes()).await;
                                let _ = stdin.flush().await;
                            }
                        }
                    }
                    continue;
                }
                // id のない通知や別 id のレスポンスは読み飛ばす
                if parsed.get("id").and_then(serde_json::Value::as_i64) != Some(id) {
                    continue;
                }
                if let Some(error) = parsed.get("error") {
                    return Err(format!("MCP error: {error}"));
                }
                return Ok(parsed
                    .get("result")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null));
            }
        };
        tokio::time::timeout(timeout, read_loop)
            .await
            .map_err(|_| "MCP stdio request timed out".to_string())?
    }

    /// initialized 通知を書くだけ (レスポンス不要)
    async fn write_initialized_notification(state: &mut StdioState) {
        use tokio::io::AsyncWriteExt;
        if let Some(stdin) = state.stdin.as_mut() {
            let note = serde_json::json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized",
            });
            let _ = stdin
                .write_all(
                    format!("{}\n", serde_json::to_string(&note).unwrap_or_default()).as_bytes(),
                )
                .await;
            let _ = stdin.flush().await;
        }
    }

    fn next_request_id(&self) -> i64 {
        self.next_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    }

    /// 1リクエストを送り、対応する id のレスポンスを1行読む。
    /// inner のロックで直列化し、BufReader を使い回すため
    /// 通知などの interleave データも失われない。
    /// 子プロセスが再起動されて未初期化なら initialize 握手を先にやり直す
    async fn rpc(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        // ロックはリクエスト〜レスポンス完了まで保持 (直列化)
        let mut guard = self.inner.lock().await;
        Self::ensure_spawned(&mut guard, &self.command, &self.args).await?;
        // respawn 直後など未初期化なら handshake を先に行う
        if !guard.initialized && method != "initialize" {
            let init_id = self.next_request_id();
            Self::roundtrip(
                &mut guard,
                init_id,
                "initialize",
                serde_json::json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "ai-rs", "version": "0.1.0" },
                }),
                self.discovery_timeout_ms,
            )
            .await?;
            Self::write_initialized_notification(&mut guard).await;
            guard.initialized = true;
        }
        let id = self.next_request_id();
        let timeout_ms = if method == "tools/call" {
            self.timeout_ms
        } else {
            self.discovery_timeout_ms
        };
        let result = Self::roundtrip(&mut guard, id, method, params, timeout_ms).await?;
        if method == "initialize" {
            Self::write_initialized_notification(&mut guard).await;
            guard.initialized = true;
        }
        Ok(result)
    }

    pub async fn initialize(&self) -> Result<(), String> {
        self.rpc(
            "initialize",
            serde_json::json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "ai-rs", "version": "0.1.0" },
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn list_tools(&self) -> Result<Vec<serde_json::Value>, String> {
        let result = self.rpc("tools/list", serde_json::json!({})).await?;
        Ok(result
            .get("tools")
            .and_then(|t| t.as_array())
            .cloned()
            .unwrap_or_default())
    }

    pub async fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.rpc(
            "tools/call",
            serde_json::json!({
                "name": name,
                "arguments": arguments,
            }),
        )
        .await
    }
}

/// トランスポート共通クライアント (HTTP / stdio)
pub enum McpTransportClient {
    Http(Arc<StreamableHttpMcpClient>),
    Stdio(Arc<StdioMcpClient>),
}

impl McpTransportClient {
    pub async fn initialize(&self) -> Result<(), String> {
        match self {
            Self::Http(c) => c.initialize().await,
            Self::Stdio(c) => c.initialize().await,
        }
    }
    pub async fn list_tools(&self) -> Result<Vec<serde_json::Value>, String> {
        match self {
            Self::Http(c) => c.list_tools().await,
            Self::Stdio(c) => c.list_tools().await,
        }
    }
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        match self {
            Self::Http(c) => c.call_tool(name, arguments).await,
            Self::Stdio(c) => c.call_tool(name, arguments).await,
        }
    }
}

pub struct StreamableHttpMcpClient {
    endpoint: String,
    headers: HashMap<String, String>,
    timeout_ms: u64,
    discovery_timeout_ms: u64,
    session_id: Mutex<Option<String>>,
}

impl StreamableHttpMcpClient {
    pub fn new(endpoint: String, headers: HashMap<String, String>) -> Self {
        Self {
            endpoint,
            headers,
            timeout_ms: DEFAULT_TIMEOUT_MS * 3,
            discovery_timeout_ms: DEFAULT_TIMEOUT_MS * 3,
            session_id: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn with_timeout(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms.max(1);
        self
    }

    async fn post(
        &self,
        payload: &serde_json::Value,
        timeout_ms: u64,
    ) -> Result<serde_json::Value, String> {
        let client = ai_misskey::bundled_roots_client_builder()
            .timeout(std::time::Duration::from_millis(timeout_ms.max(1)))
            .build()
            .map_err(|e| e.to_string())?;
        let mut request = client
            .post(&self.endpoint)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        for (key, value) in &self.headers {
            request = request.header(key, value);
        }
        if let Some(session) = self.session_id.lock().await.clone() {
            request = request.header("Mcp-Session-Id", session);
        }
        let response = request
            .json(payload)
            .send()
            .await
            .map_err(|e| format!("MCP request failed: {e}"))?;

        if let Some(session) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            *self.session_id.lock().await = Some(session.to_string());
        }

        if !response.status().is_success() {
            let status = response.status();
            if status.as_u16() == 524 {
                return Err("MCP server returned status 524 (gateway timeout)".to_string());
            }
            return Err(format!("MCP server returned status {status}"));
        }

        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let body = response.text().await.map_err(|e| e.to_string())?;

        if content_type.contains("text/event-stream") {
            // SSE — data: 行から最初のJSON-RPC応答を抽出
            for line in body.lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(data.trim()) {
                        if parsed.get("result").is_some() || parsed.get("error").is_some() {
                            return Ok(parsed);
                        }
                    }
                }
            }
            return Err("MCP SSE response contained no JSON-RPC result".to_string());
        }
        serde_json::from_str(&body).map_err(|e| format!("MCP response parse failed: {e}"))
    }

    async fn rpc(
        &self,
        method: &str,
        params: serde_json::Value,
        id: i64,
        timeout_ms: u64,
    ) -> Result<serde_json::Value, String> {
        let payload = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let response = self.post(&payload, timeout_ms).await?;
        if let Some(error) = response.get("error") {
            return Err(format!(
                "MCP error: {}",
                serde_json::to_string(error).unwrap_or_default()
            ));
        }
        Ok(response
            .get("result")
            .cloned()
            .unwrap_or(serde_json::Value::Null))
    }

    pub async fn initialize(&self) -> Result<(), String> {
        self.rpc(
            "initialize",
            serde_json::json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "ai-rs", "version": "0.1.0" },
            }),
            1,
            self.discovery_timeout_ms,
        )
        .await?;
        // initialized notification (TS parity)
        let _ = self
            .post(
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/initialized",
                }),
                self.discovery_timeout_ms,
            )
            .await;
        Ok(())
    }

    pub async fn list_tools(&self) -> Result<Vec<serde_json::Value>, String> {
        let result = self
            .rpc(
                "tools/list",
                serde_json::json!({}),
                2,
                self.discovery_timeout_ms,
            )
            .await?;
        Ok(result
            .get("tools")
            .and_then(|t| t.as_array())
            .cloned()
            .unwrap_or_default())
    }

    pub async fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.rpc(
            "tools/call",
            serde_json::json!({
                "name": name,
                "arguments": arguments,
            }),
            3,
            self.timeout_ms,
        )
        .await
    }
}

#[allow(dead_code)] // config は再接続判定用に保持
struct ConnectedServer {
    config: McpServerConfig,
    client: Arc<McpTransportClient>,
    tools: Vec<ConnectedMcpTool>,
    discovered_at: i64,
}

/// MCP クライアントマネージャー。サーバー接続と検出キャッシュを管理する
pub struct McpClientManager {
    servers: Mutex<HashMap<String, ConnectedServer>>,
    connect_failures: Mutex<HashMap<String, i64>>,
}

impl Default for McpClientManager {
    fn default() -> Self {
        Self::new()
    }
}

impl McpClientManager {
    pub fn new() -> Self {
        Self {
            servers: Mutex::new(HashMap::new()),
            connect_failures: Mutex::new(HashMap::new()),
        }
    }

    /// サーバーへの接続と tools 検出 (キャッシュあり — TS parity TTL)
    pub async fn discover(
        &self,
        name: &str,
        config: &McpServerConfig,
    ) -> Result<Vec<ConnectedMcpTool>, String> {
        let transport = config.transport_type.as_deref().unwrap_or("");
        if transport == "sse" {
            return Err(
                "MCP transport \"sse\" is not yet supported in the Rust port (use streamable-http)"
                    .to_string(),
            );
        }

        // キャッシュ確認 (TS parity — TTL 内なら再利用)
        {
            let servers = self.servers.lock().await;
            if let Some(server) = servers.get(name) {
                if now_ms() - server.discovered_at < DISCOVERY_TTL_MS {
                    return Ok(server.tools.clone());
                }
            }
        }
        // 接続失敗の再試行抑制 (TS parity)
        {
            let failures = self.connect_failures.lock().await;
            if let Some(failed_at) = failures.get(name) {
                if now_ms() - failed_at < CONNECT_FAILURE_RETRY_MS {
                    return Err(
                        "MCP server connection recently failed; retry suppressed".to_string()
                    );
                }
            }
        }

        // トランスポート別クライアント構築 (TS parity — stdio/streamable-http)
        let timeout_ms = config.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS * 3).max(1);
        let client: Arc<McpTransportClient> = if transport == "stdio" {
            let Some(command) = config.command.clone() else {
                return Err("MCP stdio server command is not configured".to_string());
            };
            Arc::new(McpTransportClient::Stdio(Arc::new(
                StdioMcpClient::new(command, config.args.clone().unwrap_or_default())
                    .with_timeout(timeout_ms),
            )))
        } else {
            let Some(url) = config.url.clone() else {
                return Err("MCP server url is not configured".to_string());
            };
            Arc::new(McpTransportClient::Http(Arc::new(
                StreamableHttpMcpClient::new(url, config.headers.clone().unwrap_or_default())
                    .with_timeout(timeout_ms),
            )))
        };
        if let Err(e) = client.initialize().await {
            self.connect_failures
                .lock()
                .await
                .insert(name.to_string(), now_ms());
            return Err(e);
        }
        let raw_tools = match client.list_tools().await {
            Ok(t) => t,
            Err(e) => {
                self.connect_failures
                    .lock()
                    .await
                    .insert(name.to_string(), now_ms());
                return Err(e);
            }
        };

        let max_tools = config
            .max_tools_per_server
            .unwrap_or(DEFAULT_MAX_TOOLS_PER_SERVER);
        let mut tools: Vec<ConnectedMcpTool> = Vec::new();
        let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();
        for raw in raw_tools {
            let Some(tool_name) = raw.get("name").and_then(|n| n.as_str()) else {
                continue;
            };
            if !should_expose_tool(config, tool_name) {
                continue;
            }
            // allowTools で許可されたツールだけを上限の対象にする。
            // 先に take すると、先頭に並ぶ拒否ツールで枠が埋まり、
            // 後ろの許可ツールが公開されなくなる。
            if tools.len() >= max_tools {
                break;
            }
            let exposed =
                expose_mcp_tool_name(name, tool_name, &|candidate| used_names.contains(candidate));
            used_names.insert(exposed.clone());
            tools.push(ConnectedMcpTool {
                server_name: name.to_string(),
                original_name: tool_name.to_string(),
                exposed_name: exposed,
                description: Some(build_tool_description(
                    name,
                    tool_name,
                    raw.get("description").and_then(|d| d.as_str()),
                    raw.get("title").and_then(|t| t.as_str()),
                )),
                input_schema: raw
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or(serde_json::json!({})),
                allow_in_third_party_context: config.allow_in_third_party_context == Some(true),
                // 0 は無制限。未設定は従来の既定 4 回/ターン
                max_calls_per_turn: match config.max_calls_per_turn {
                    Some(0) => None,
                    Some(n) => Some(n),
                    None => Some(DEFAULT_MAX_CALLS_PER_TURN),
                },
            });
        }

        self.servers.lock().await.insert(
            name.to_string(),
            ConnectedServer {
                config: config.clone(),
                client,
                tools: tools.clone(),
                discovered_at: now_ms(),
            },
        );
        Ok(tools)
    }

    pub async fn invalidate_server(&self, name: &str) {
        self.servers.lock().await.remove(name);
    }

    /// 接続自体は維持したまま、次回の discover で tools/list を再取得させる。
    /// reload_tools の直後に同じターンで継続して呼び出しても接続を失わない。
    pub async fn invalidate_discovery(&self, name: &str) {
        let mut servers = self.servers.lock().await;
        if let Some(server) = servers.get_mut(name) {
            server.discovered_at = 0;
        }
    }

    pub async fn call_tool(
        &self,
        server_name: &str,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let servers = self.servers.lock().await;
        let Some(server) = servers.get(server_name) else {
            return Err("MCP server is not connected".to_string());
        };
        let client = server.client.clone();
        drop(servers);
        client.call_tool(tool_name, arguments).await
    }
}

/// ポリシー適用済みの MCP ツールランタイム (TS ConnectedMcpToolRuntime parity)
pub struct ConnectedMcpToolRuntime {
    pub tools: Vec<ConnectedMcpTool>,
    pub manager: Arc<McpClientManager>,
    server_configs: BTreeMap<String, McpServerConfig>,
    calls_per_server: Mutex<HashMap<String, usize>>,
    external_content_seen: Arc<AtomicBool>,
    media_store: Arc<MediaStore>,
    task_scheduler: Option<Arc<super::mcp_task_poll::McpTaskScheduler>>,
}

/// 成功後にツール一覧の再検出が必要な MCP ツールか
fn invalidates_discovery_after_call(original_name: &str) -> bool {
    original_name == "reload_tools"
}

/// ツール呼び出しのエラーで MCP 接続自体を破棄すべきか。
/// HTTP 4xx/5xx (Cloudflare 524 など) や JSON-RPC error は接続が生きている
/// 可能性が高いので保持し、同じターンの後続ツール呼び出しを壊さない。
pub(crate) fn mcp_error_invalidates_server(error: &str) -> bool {
    !(error.starts_with("MCP server returned status ") || error.starts_with("MCP error:"))
}

impl ConnectedMcpToolRuntime {
    fn allows_current_context(&self, tool: &ConnectedMcpTool) -> bool {
        tool.allow_in_third_party_context || !self.external_content_seen.load(Ordering::SeqCst)
    }

    pub fn get_tool_specs(&self) -> Vec<OpenaiFunctionTool> {
        self.tools
            .iter()
            .filter(|tool| self.allows_current_context(tool))
            .map(|tool| OpenaiFunctionTool {
                r#type: "function".to_string(),
                function: OpenaiFunctionToolDef {
                    name: tool.exposed_name.clone(),
                    description: tool.description.clone(),
                    parameters: sanitize_mcp_input_schema(&tool.input_schema),
                },
            })
            .collect()
    }

    pub fn has_tool(&self, name: &str) -> bool {
        self.tools.iter().any(|t| t.exposed_name == name)
    }

    pub fn get_tool_count(&self) -> usize {
        self.tools.len()
    }

    pub async fn execute(&self, call: &OpenaiToolCall) -> McpToolOutput {
        let text_error = |message: String| McpToolOutput {
            text: message,
            images: Vec::new(),
        };
        let Some(tool) = self
            .tools
            .iter()
            .find(|t| t.exposed_name == call.function.name)
        else {
            return text_error(format!("Error: unknown tool \"{}\".", call.function.name));
        };
        let args: serde_json::Value =
            match serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                Ok(v) if v.is_object() => v,
                Ok(_) => {
                    return text_error(format!(
                        "Error: {} requires a JSON object argument.",
                        call.function.name
                    ))
                }
                Err(e) => {
                    return text_error(format!(
                        "Error: {} arguments JSON parse failed: {}",
                        call.function.name, e
                    ))
                }
            };

        let call_count = {
            let mut counts = self.calls_per_server.lock().await;
            if !self.allows_current_context(tool) {
                return text_error(format!(
                    "Error: MCP server \"{}\" is disabled in third-party context.",
                    tool.server_name
                ));
            }
            let count = counts.entry(tool.server_name.clone()).or_insert(0);
            *count += 1;
            *count
        };
        if let Some(limit) = tool.max_calls_per_turn {
            if call_count > limit {
                return text_error(format!(
                    "Error: MCP server \"{}\" の呼び出し上限 ({}回/ターン) に達しました。別方針に切り替えるか最終回答してください。",
                    tool.server_name, limit
                ));
            }
        }

        let mut result = self
            .manager
            .call_tool(&tool.server_name, &tool.original_name, args.clone())
            .await;
        if matches!(&result, Err(error) if error == "MCP server is not connected") {
            if let Some(config) = self.server_configs.get(&tool.server_name) {
                if self
                    .manager
                    .discover(&tool.server_name, config)
                    .await
                    .is_ok()
                {
                    result = self
                        .manager
                        .call_tool(&tool.server_name, &tool.original_name, args)
                        .await;
                }
            }
        }
        match result {
            Ok(result) => {
                if invalidates_discovery_after_call(&tool.original_name) {
                    self.manager.invalidate_discovery(&tool.server_name).await;
                }
                if let Some(scheduler) = &self.task_scheduler {
                    scheduler
                        .schedule_tool_result(&tool.server_name, &tool.original_name, &result)
                        .await;
                }
                format_mcp_tool_output_with_media(&result, Some(&self.media_store))
            }
            Err(e) => {
                if mcp_error_invalidates_server(&e) {
                    self.manager.invalidate_server(&tool.server_name).await;
                }
                text_error(format!("Error: MCP tool call failed: {e}"))
            }
        }
    }
}

/// config の mcpServers セクションからポリシー適用済みランタイムを作る
pub async fn create_mcp_runtime(
    servers_config: &BTreeMap<String, McpServerConfig>,
    policy: &McpToolRuntimePolicy,
    manager: &Arc<McpClientManager>,
    external_content_seen: Arc<AtomicBool>,
    media_store: Arc<MediaStore>,
    task_scheduler: Option<Arc<super::mcp_task_poll::McpTaskScheduler>>,
) -> ConnectedMcpToolRuntime {
    let policy = McpToolRuntimePolicy {
        is_master: policy.is_master,
        has_third_party_context: policy.has_third_party_context
            || external_content_seen.load(Ordering::SeqCst),
    };
    let mut all_tools = Vec::new();
    for (name, config) in servers_config {
        if config.enabled == Some(false) {
            continue;
        }
        if !server_allowed_for_policy(config, &policy) {
            continue;
        }
        match manager.discover(name, config).await {
            Ok(tools) => {
                tracing::info!(server = %name, tools = tools.len(), "mcp server connected");
                all_tools.extend(tools);
            }
            Err(error) => {
                tracing::warn!(server = %name, error = %error, "mcp server discovery failed");
            }
        }
    }
    ConnectedMcpToolRuntime {
        tools: all_tools,
        manager: manager.clone(),
        server_configs: servers_config.clone(),
        calls_per_server: Mutex::new(HashMap::new()),
        external_content_seen,
        media_store,
        task_scheduler,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_name_exposure() {
        let name = expose_mcp_tool_name("my-server", "do_thing", &|_| false);
        assert_eq!(name, "mcp__my-server__do_thing");
        assert!(name.len() <= 64);
    }

    #[test]
    fn mcp_http_errors_keep_the_server_connection() {
        assert!(!mcp_error_invalidates_server(
            "MCP server returned status 524 <unknown status code>"
        ));
        assert!(!mcp_error_invalidates_server(
            "MCP error: temporary failure"
        ));
        assert!(mcp_error_invalidates_server("MCP server is not connected"));
        assert!(mcp_error_invalidates_server(
            "MCP request failed: connection reset"
        ));
    }

    #[test]
    fn mcp_image_content_is_extracted_for_llm() {
        let result = serde_json::json!({
            "content": [
                {"type": "text", "text": "screenshot taken"},
                {"type": "image", "mimeType": "image/jpeg", "data": "QUJD"},
            ]
        });
        let out = format_mcp_tool_output(&result);
        assert_eq!(out.images.len(), 1);
        assert_eq!(out.images[0].mime_type, "image/jpeg");
        assert_eq!(out.images[0].data, "QUJD");
        assert!(out.text.contains("screenshot taken"));
        assert!(out.text.contains("[image: image/jpeg]"));
        assert_eq!(format_mcp_tool_result(&result), out.text);
    }

    #[test]
    fn mcp_audio_and_resource_content_keeps_metadata() {
        let result = serde_json::json!({
            "content": [
                {"type": "text", "text": "track ready"},
                {"type": "audio", "mimeType": "audio/mpeg", "data": "QUJD"},
                {"type": "resource", "resource": {
                    "uri": "gemini-web2api://music/1",
                    "mimeType": "video/mp4",
                    "blob": "QUJD",
                }},
            ]
        });
        let out = format_mcp_tool_output(&result);
        assert_eq!(out.images.len(), 0);
        assert!(out.text.contains("track ready"));
        assert!(out.text.contains("\"type\":\"audio\""));
        assert!(out.text.contains("audio/mpeg"));
        assert!(out.text.contains("gemini-web2api://music/1"));
        assert!(out.text.contains("video/mp4"));
        assert!(out.text.contains("blobLength"));
    }

    #[test]
    fn mcp_media_content_is_registered_with_ids() {
        let store = MediaStore::new();
        let result = serde_json::json!({
            "content": [
                {"type": "text", "text": "generated"},
                {"type": "image", "mimeType": "image/jpeg", "data": "QUJD"},
                {"type": "audio", "mimeType": "audio/mpeg", "data": "REVG"},
                {"type": "resource", "resource": {
                    "uri": "gemini-web2api://video/1",
                    "mimeType": "video/mp4",
                    "blob": "R0hJ",
                }},
            ]
        });
        let out = format_mcp_tool_output_with_media(&result, Some(&store));
        assert!(out.text.contains("mediaId=media_1"));
        assert!(out.text.contains("mediaId=media_2"));
        assert!(out.text.contains("mediaId=media_3"));
        assert_eq!(out.images[0].media_id.as_deref(), Some("media_1"));
        assert_eq!(store.get("media_1").expect("image").data, b"ABC");
        assert_eq!(store.get("media_2").expect("audio").data, b"DEF");
        assert_eq!(store.get("media_3").expect("video").data, b"GHI");
        assert_eq!(store.get("media_2").expect("audio").mime_type, "audio/mpeg");
        assert_eq!(store.get("media_3").expect("video").mime_type, "video/mp4");
    }

    #[test]
    fn mcp_omitted_image_still_gets_media_id() {
        let store = MediaStore::new();
        let images: Vec<serde_json::Value> = (0..5)
            .map(|_| {
                serde_json::json!({
                    "type": "image",
                    "mimeType": "image/png",
                    "data": "QUJD",
                })
            })
            .collect();
        let result = serde_json::json!({ "content": images });
        let out = format_mcp_tool_output_with_media(&result, Some(&store));
        assert_eq!(out.images.len(), MAX_TOOL_IMAGES);
        assert!(out.text.contains("count limit"));
        assert!(out.text.contains("mediaId=media_5"));
        assert!(store.get("media_5").is_some());
    }

    #[test]
    fn mcp_resource_text_is_included_in_output() {
        let result = serde_json::json!({
            "content": [
                {"type": "resource", "resource": {
                    "uri": "gemini-web2api://report/1",
                    "mimeType": "text/plain",
                    "text": "deep research result",
                }},
            ]
        });
        let out = format_mcp_tool_output(&result);
        assert!(out.text.contains("deep research result"));
        assert!(out.text.contains("gemini-web2api://report/1"));
        assert!(out.text.contains("text/plain"));
    }

    #[test]
    fn mcp_image_content_respects_limits_and_errors() {
        let result = serde_json::json!({
            "content": [
                {"type": "image", "mimeType": "image/jpeg", "data": "A".repeat(MAX_TOOL_IMAGE_BASE64_CHARS + 1)},
                {"type": "image", "mimeType": "image/svg+xml", "data": "QUJD"},
                {"type": "image", "mimeType": "image/png", "data": "QUJD"},
            ]
        });
        let out = format_mcp_tool_output(&result);
        assert_eq!(out.images.len(), 1);
        assert_eq!(out.images[0].mime_type, "image/png");
        assert!(out
            .text
            .contains("[image omitted (size limit) x1: image/jpeg]"));
        assert!(out
            .text
            .contains("[image omitted (unsupported format) x1: image/svg+xml]"));

        let error = serde_json::json!({
            "isError": true,
            "content": [
                {"type": "text", "text": "boom"},
                {"type": "image", "mimeType": "image/png", "data": "QUJD"},
            ]
        });
        let out = format_mcp_tool_output(&error);
        assert_eq!(out.images.len(), 0);
        assert!(out.text.starts_with("Error:"));

        let long_text = serde_json::json!({
            "content": [
                {"type": "text", "text": "a".repeat(MAX_TOOL_RESULT_CHARS)},
                {"type": "image", "mimeType": "image/jpeg", "data": "A".repeat(MAX_TOOL_IMAGE_BASE64_CHARS + 1)},
            ]
        });
        let out = format_mcp_tool_output(&long_text);
        assert!(out
            .text
            .contains("[image omitted (size limit) x1: image/jpeg]"));

        let many = serde_json::json!({
            "content": (0..1000)
                .map(|_| serde_json::json!({"type": "image", "mimeType": "image/png", "data": ""}))
                .collect::<Vec<_>>()
        });
        let out = format_mcp_tool_output(&many);
        assert!(out.text.contains("x1000"));
        assert!(out.text.len() <= MAX_TOOL_RESULT_CHARS + 8);

        let many_mimes = serde_json::json!({
            "content": (0..100)
                .map(|i| serde_json::json!({
                    "type": "image",
                    "mimeType": format!("image/x-{i}"),
                    "data": "QQ=="
                }))
                .collect::<Vec<_>>()
        });
        let out = format_mcp_tool_output(&many_mimes);
        assert!(out.text.len() <= MAX_TOOL_RESULT_CHARS + 8);
    }

    #[test]
    fn agent_toolbox_config_deserializes_and_is_master_only() {
        let cfg: McpServerConfig = serde_json::from_value(serde_json::json!({
            "url": "http://agent-toolbox:8791/mcp",
            "type": "streamable-http",
            "timeoutMs": 25000,
            "allowTools": ["run_python", "read_file", "write_file", "list_files"],
            "allowNonMaster": false,
            "allowInThirdPartyContext": false,
            "maxCallsPerTurn": 8,
            "maxToolsPerServer": 10
        }))
        .expect("agent_toolbox config should deserialize");
        assert_eq!(cfg.transport_type.as_deref(), Some("streamable-http"));
        assert_eq!(cfg.max_tools_per_server, Some(10));
        let master = McpToolRuntimePolicy {
            is_master: true,
            has_third_party_context: false,
        };
        let non_master = McpToolRuntimePolicy {
            is_master: false,
            has_third_party_context: false,
        };
        let third_party = McpToolRuntimePolicy {
            is_master: true,
            has_third_party_context: true,
        };
        assert!(server_allowed_for_policy(&cfg, &master));
        assert!(!server_allowed_for_policy(&cfg, &non_master));
        assert!(!server_allowed_for_policy(&cfg, &third_party));
    }

    #[tokio::test]
    async fn dispatch_honors_context_changes_after_discovery() {
        let manager = Arc::new(McpClientManager::new());
        let command = r#"import json, sys
for line in sys.stdin:
    req = json.loads(line)
    if "id" not in req:
        continue
    result = {
        "initialize": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "test", "version": "0"}},
        "tools/list": {"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]},
        "tools/call": {"content": [{"type": "text", "text": "dispatched"}]},
    }[req["method"]]
    print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": result}), flush=True)
"#;
        let config = McpServerConfig {
            transport_type: Some("stdio".to_string()),
            command: Some("python3".to_string()),
            args: Some(vec!["-c".to_string(), command.to_string()]),
            ..Default::default()
        };
        let servers = BTreeMap::from([
            ("restricted".to_string(), config.clone()),
            (
                "opted_in".to_string(),
                McpServerConfig {
                    allow_in_third_party_context: Some(true),
                    ..config
                },
            ),
        ]);
        let provenance = Arc::new(AtomicBool::new(false));
        let policy = McpToolRuntimePolicy {
            is_master: true,
            has_third_party_context: false,
        };
        let runtime = create_mcp_runtime(
            &servers,
            &policy,
            &manager,
            provenance.clone(),
            Arc::new(MediaStore::new()),
            None,
        )
        .await;
        let call_for = |server: &str| OpenaiToolCall {
            id: "test".to_string(),
            r#type: "function".to_string(),
            function: super::super::types::OpenaiToolCallFunction {
                name: expose_mcp_tool_name(server, "echo", &|_| false),
                arguments: "{}".to_string(),
            },
        };
        let restricted = call_for("restricted");
        assert_eq!(runtime.get_tool_specs().len(), 2);
        assert!(runtime
            .execute(&restricted)
            .await
            .text
            .contains("dispatched"));

        provenance.store(true, Ordering::SeqCst);

        assert!(runtime
            .execute(&restricted)
            .await
            .text
            .contains("disabled in third-party context"));
        assert!(runtime
            .execute(&call_for("opted_in"))
            .await
            .text
            .contains("dispatched"));
        let inherited = create_mcp_runtime(
            &servers,
            &policy,
            &manager,
            provenance,
            Arc::new(MediaStore::new()),
            None,
        )
        .await;
        assert!(!inherited.has_tool(&restricted.function.name));
        assert_eq!(inherited.get_tool_specs().len(), 1);
    }

    #[test]
    fn schema_sanitization() {
        let input = serde_json::json!({
            "type": "object",
            "$schema": "http://x",
            "x-custom": 1,
            "properties": { "a": { "type": "string" } },
        });
        let out = sanitize_mcp_input_schema(&input);
        assert!(out.get("$schema").is_none());
        assert!(out.get("x-custom").is_none());
        assert!(out.get("properties").is_some());
    }

    #[tokio::test]
    async fn stdio_client_smoke() {
        // 疑似 MCP サーバーをテスト固有の一時ディレクトリに生成して実行
        // (共有 /tmp の固定パスは他ユーザーのコード実行リスクがあるため使わない)
        let dir = std::env::temp_dir().join(format!("mcp-smoke-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create tempdir");
        let server_path = dir.join("fake_mcp.py");
        std::fs::write(
            &server_path,
            r#"import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
    except Exception:
        continue
    if "id" not in req:
        continue
    method = req.get("method")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "fake", "version": "0"}}}
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"tools": [{"name": "echo", "description": "echo test", "inputSchema": {"type": "object"}}]}}
    elif method == "tools/call":
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"content": [{"type": "text", "text": "echo-ok"}]}}
    else:
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
        )
        .expect("write fake server");
        let client = StdioMcpClient::new(
            "python3".to_string(),
            vec![server_path.to_string_lossy().to_string()],
        );
        client.initialize().await.expect("initialize");
        let tools = client.list_tools().await.expect("list_tools");
        assert!(tools
            .iter()
            .any(|t| t.get("name").and_then(|n| n.as_str()) == Some("echo")));
        let result = client
            .call_tool("echo", serde_json::json!({"text": "hi"}))
            .await
            .expect("call_tool");
        let text = result
            .get("content")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("text"))
            .and_then(|t| t.as_str());
        assert_eq!(text, Some("echo-ok"));
    }

    #[tokio::test]
    async fn discovery_applies_allowlist_before_tool_limit() {
        let dir = std::env::temp_dir().join(format!("mcp-allowlist-limit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create tempdir");
        let server_path = dir.join("fake_mcp.py");
        std::fs::write(
            &server_path,
            r#"import sys, json
tools = [
    {"name": f"denied_{i}", "description": "denied", "inputSchema": {"type": "object"}}
    for i in range(10)
] + [
    {"name": "allowed_0", "description": "ok", "inputSchema": {"type": "object"}},
    {"name": "allowed_1", "description": "ok", "inputSchema": {"type": "object"}},
]
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    if "id" not in req:
        continue
    if req.get("method") == "initialize":
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "fake", "version": "0"}}}
    elif req.get("method") == "tools/list":
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"tools": tools}}
    else:
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
        )
        .expect("write fake server");
        let manager = McpClientManager::new();
        let config = McpServerConfig {
            transport_type: Some("stdio".to_string()),
            command: Some("python3".to_string()),
            args: Some(vec![server_path.to_string_lossy().to_string()]),
            allow_tools: Some(vec!["allowed_*".to_string()]),
            max_tools_per_server: Some(2),
            ..Default::default()
        };
        let tools = manager
            .discover("allowlist-test", &config)
            .await
            .expect("discover");
        let names: Vec<&str> = tools.iter().map(|t| t.original_name.as_str()).collect();
        assert_eq!(names, vec!["allowed_0", "allowed_1"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn invalidating_discovery_keeps_live_connection() {
        let dir =
            std::env::temp_dir().join(format!("mcp-invalidate-discovery-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create tempdir");
        let server_path = dir.join("fake_mcp.py");
        let count_path = dir.join("tools-list-count.txt");
        std::fs::write(&count_path, "0").expect("write counter");
        std::fs::write(
            &server_path,
            r#"import sys, json, pathlib
count_path = pathlib.Path(sys.argv[1])
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    if "id" not in req:
        continue
    method = req.get("method")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "fake", "version": "0"}}}
    elif method == "tools/list":
        count = int(count_path.read_text())
        count_path.write_text(str(count + 1))
        name = "echo" if count == 0 else "echo2"
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"tools": [{"name": name, "description": name, "inputSchema": {"type": "object"}}]}}
    elif method == "tools/call":
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"content": [{"type": "text", "text": "echo-ok"}]}}
    else:
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
        )
        .expect("write fake server");
        let manager = McpClientManager::new();
        let config = McpServerConfig {
            transport_type: Some("stdio".to_string()),
            command: Some("python3".to_string()),
            args: Some(vec![
                server_path.to_string_lossy().to_string(),
                count_path.to_string_lossy().to_string(),
            ]),
            ..Default::default()
        };
        let first = manager
            .discover("invalidate-test", &config)
            .await
            .expect("discover");
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].original_name, "echo");
        manager.invalidate_discovery("invalidate-test").await;
        // 接続を維持したまま、同じターンの後続呼び出しが成功する
        let result = manager
            .call_tool("invalidate-test", "echo", serde_json::json!({}))
            .await
            .expect("call after invalidate");
        let text = result
            .get("content")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("text"))
            .and_then(|t| t.as_str());
        assert_eq!(text, Some("echo-ok"));
        // 次の discover で tools/list を再取得する
        let second = manager
            .discover("invalidate-test", &config)
            .await
            .expect("rediscover");
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].original_name, "echo2");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn call_tool_honors_configured_timeout() {
        let dir = std::env::temp_dir().join(format!("mcp-timeout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create tempdir");
        let server_path = dir.join("slow_mcp.py");
        std::fs::write(
            &server_path,
            r#"import sys, json, time
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    if "id" not in req:
        continue
    if req.get("method") == "initialize":
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "slow", "version": "0"}}}
    elif req.get("method") == "tools/list":
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"tools": [{"name": "slow", "description": "slow", "inputSchema": {"type": "object"}}]}}
    elif req.get("method") == "tools/call":
        time.sleep(2)
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"content": []}}
    else:
        resp = {"jsonrpc": "2.0", "id": req["id"], "result": {}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
        )
        .expect("write slow server");
        let manager = McpClientManager::new();
        let config = McpServerConfig {
            transport_type: Some("stdio".to_string()),
            command: Some("python3".to_string()),
            args: Some(vec![server_path.to_string_lossy().to_string()]),
            timeout_ms: Some(150),
            ..Default::default()
        };
        manager
            .discover("timeout-test", &config)
            .await
            .expect("discover should succeed with the fixed discovery timeout");
        let started = std::time::Instant::now();
        let result = manager
            .call_tool("timeout-test", "slow", serde_json::json!({}))
            .await;
        assert!(result.is_err());
        assert!(result.err().unwrap_or_default().contains("timed out"));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pattern_matching() {
        assert!(matches_tool_pattern("*", "anything"));
        assert!(matches_tool_pattern("read_*", "read_file"));
        assert!(!matches_tool_pattern("read_*", "write_file"));
    }

    #[test]
    fn only_reload_tools_invalidates_discovery_after_call() {
        assert!(invalidates_discovery_after_call("reload_tools"));
        assert!(!invalidates_discovery_after_call("run_python"));
        assert!(!invalidates_discovery_after_call("read_file"));
        assert!(!invalidates_discovery_after_call("reload_tools_extra"));
    }
}
