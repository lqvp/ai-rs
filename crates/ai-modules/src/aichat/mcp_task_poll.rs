//! 長時間かかる MCP タスク (動画・Deep Research) の完了を自動確認する。
//!
//! `create_video_task` / `start_deep_research` の結果からタスク ID を抽出し、
//! 永続タイマーで status ツールをポーリングする。完了時は元メッセージへ
//! 返信し、動画は MP4 をアップロードして添付する。

use ai_core::capability::CapabilityRuntime;
use ai_core::{CapabilityExecutionContext, ModuleContext, Runtime};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

use super::mcp_tools::{
    format_mcp_tool_output, format_mcp_tool_output_with_media, mcp_error_invalidates_server,
    McpClientManager,
};
use super::module::AichatState;

const MODULE_NAME: &str = "aichat";
const MAX_POLL_ATTEMPTS: u32 = 16;
const MAX_TASK_AGE_MS: i64 = 60 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingMcpTask {
    pub server: String,
    pub status_tool: String,
    pub task_id: String,
    /// `video` または `deep_research`
    pub kind: String,
    pub user_id: String,
    pub is_chat: bool,
    pub msg_id: String,
    pub visibility: Option<String>,
    pub visible_user_ids: Vec<String>,
    pub attempt: u32,
    pub created_at: i64,
    pub deadline_at: i64,
}

#[derive(Clone)]
pub struct McpTaskScheduler {
    runtime: Arc<Runtime>,
    user_id: String,
    is_chat: bool,
    msg_id: String,
    visibility: Option<String>,
    visible_user_ids: Vec<String>,
}

impl McpTaskScheduler {
    pub fn new(
        runtime: Arc<Runtime>,
        user_id: String,
        is_chat: bool,
        msg_id: String,
        visibility: Option<String>,
        visible_user_ids: Vec<String>,
    ) -> Self {
        Self {
            runtime,
            user_id,
            is_chat,
            msg_id,
            visibility,
            visible_user_ids,
        }
    }

    /// MCP ツールの成功結果が長時間タスクの作成なら、完了確認タイマーを登録する。
    pub async fn schedule_tool_result(
        &self,
        server_name: &str,
        original_name: &str,
        result: &Value,
    ) {
        let Some((kind, status_tool)) = poll_target(original_name) else {
            return;
        };
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let text = result_search_text(result);
        let Some(task_id) = extract_task_id(&text) else {
            tracing::warn!(
                server = %server_name,
                tool = %original_name,
                text = %truncate_chars(&text, 500),
                "could not extract MCP task id"
            );
            return;
        };
        let now = now_ms();
        let task = PendingMcpTask {
            server: server_name.to_string(),
            status_tool: status_tool.to_string(),
            task_id,
            kind: kind.to_string(),
            user_id: self.user_id.clone(),
            is_chat: self.is_chat,
            msg_id: self.msg_id.clone(),
            visibility: self.visibility.clone(),
            visible_user_ids: self.visible_user_ids.clone(),
            attempt: 0,
            created_at: now,
            deadline_at: now + MAX_TASK_AGE_MS,
        };
        let delay = initial_delay_secs(&task.kind);
        let data = serde_json::to_value(&task).ok();
        if self
            .runtime
            .set_timeout_with_persistence(MODULE_NAME, Duration::from_secs(delay), data)
            .await
        {
            tracing::info!(
                server = %task.server,
                tool = %task.status_tool,
                task_id = %task.task_id,
                kind = %task.kind,
                delay_secs = delay,
                "scheduled MCP task poll"
            );
        } else {
            tracing::warn!(task_id = %task.task_id, "failed to persist MCP task poll");
        }
    }
}

/// status 確認が必要な作成ツールなら (kind, status_tool) を返す。
fn poll_target(original_name: &str) -> Option<(&'static str, &'static str)> {
    match original_name {
        "create_video_task" => Some(("video", "get_video_status")),
        "start_deep_research" => Some(("deep_research", "get_deep_research")),
        _ => None,
    }
}

fn initial_delay_secs(kind: &str) -> u64 {
    if kind == "deep_research" {
        120
    } else {
        60
    }
}

fn poll_delay_secs(attempt: u32) -> u64 {
    match attempt {
        0 | 1 => 120,
        2 => 180,
        _ => 300,
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn truncate_chars(value: &str, max: usize) -> String {
    let mut out: String = value.chars().take(max).collect();
    if value.chars().count() > max {
        out.push('…');
    }
    out
}

fn result_search_text(result: &Value) -> String {
    let mut text = format_mcp_tool_output(result).text;
    if let Some(structured) = result.get("structuredContent") {
        if !structured.is_null() {
            text.push('\n');
            text.push_str(&structured.to_string());
        }
    }
    text
}

fn is_valid_task_id(value: &str) -> bool {
    (6..=128).contains(&value.len())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn looks_like_task_id(value: &str) -> bool {
    let has_alpha = value.chars().any(|c| c.is_ascii_alphabetic());
    let has_digit = value.chars().any(|c| c.is_ascii_digit());
    has_alpha && (has_digit || value.len() >= 20)
}

fn extract_task_id(text: &str) -> Option<String> {
    let patterns = [
        r#"(?i)"(?:taskId|task_id|videoId|video_id|researchId|research_id|jobId|job_id)"\s*:\s*"([^"]+)""#,
        r#"(?i)(?:task[\s_-]*id|video[\s_-]*id|research[\s_-]*id|job[\s_-]*id)\s*[:=]\s*["']?([A-Za-z0-9][A-Za-z0-9_-]{5,})"#,
        r#"(?i)"id"\s*:\s*"([^"]+)""#,
        r#"(?i)\bid\s*[:=]\s*["']?([A-Za-z0-9][A-Za-z0-9_-]{5,})"#,
        r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b",
        r"\b(?:task|video|veo|research|dr|job)[_-][A-Za-z0-9_-]{6,}\b",
        r"\b[0-9a-fA-F]{24,}\b",
    ];
    for pattern in patterns {
        let Ok(re) = regex::Regex::new(pattern) else {
            continue;
        };
        if let Some(captures) = re.captures(text) {
            let candidate = captures
                .get(1)
                .or_else(|| captures.get(0))
                .map(|m| m.as_str().trim().to_string());
            if let Some(candidate) = candidate {
                if is_valid_task_id(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    let tokens: Vec<&str> = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .filter(|token| is_valid_task_id(token) && looks_like_task_id(token))
        .collect();
    if tokens.len() == 1 {
        return Some(tokens[0].to_string());
    }
    let numeric_tokens: Vec<&str> = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .filter(|token| token.len() >= 8 && token.chars().all(|c| c.is_ascii_digit()))
        .collect();
    if numeric_tokens.len() == 1 {
        return Some(numeric_tokens[0].to_string());
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskState {
    Pending,
    Completed,
    Failed,
}

#[derive(Default)]
struct StatusHints {
    status: Option<String>,
    progress: Option<f64>,
    done: Option<bool>,
    error: Option<String>,
    error_code: Option<String>,
    error_message: Option<String>,
}

fn collect_status_hints(value: &Value, hints: &mut StatusHints) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                match key.to_ascii_lowercase().as_str() {
                    "status" | "state" => {
                        if let Some(s) = value.as_str() {
                            hints.status = Some(s.to_string());
                        }
                    }
                    "progress" => {
                        if let Some(n) = value.as_f64() {
                            hints.progress = Some(n);
                        } else if let Some(s) = value.as_str() {
                            let s = s.trim().trim_end_matches('%');
                            if let Ok(n) = s.parse::<f64>() {
                                hints.progress = Some(n);
                            }
                        }
                    }
                    "done" | "completed" => {
                        if let Some(b) = value.as_bool() {
                            hints.done = Some(b);
                        }
                    }
                    "error" => match value {
                        Value::String(s) if !s.trim().is_empty() => {
                            hints.error = Some(s.clone());
                            hints.error_message = Some(s.clone());
                        }
                        Value::Bool(true) => hints.error = Some("error".to_string()),
                        Value::Object(map) => {
                            if let Some(code) = map.get("code").and_then(Value::as_str) {
                                hints.error_code = Some(code.to_string());
                                hints.error = Some(code.to_string());
                            }
                            if let Some(message) = map.get("message").and_then(Value::as_str) {
                                hints.error_message = Some(message.to_string());
                                if hints.error.is_none() {
                                    hints.error = Some(message.to_string());
                                }
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
                collect_status_hints(value, hints);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_status_hints(item, hints);
            }
        }
        _ => {}
    }
}

fn status_hints(result: &Value) -> StatusHints {
    let mut hints = StatusHints::default();
    if let Some(structured) = result.get("structuredContent") {
        collect_status_hints(structured, &mut hints);
    }
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        for block in content {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                if let Ok(value) = serde_json::from_str::<Value>(text) {
                    collect_status_hints(&value, &mut hints);
                }
            }
        }
    }
    hints
}

fn classify_task_result(kind: &str, result: &Value, text: &str) -> TaskState {
    let hints = status_hints(result);
    if hints.error.is_some() {
        return TaskState::Failed;
    }
    if hints.done == Some(true) {
        return TaskState::Completed;
    }
    if let Some(status) = &hints.status {
        let status = status.to_ascii_lowercase();
        if matches!(
            status.as_str(),
            "failed" | "error" | "cancelled" | "canceled" | "rejected"
        ) {
            return TaskState::Failed;
        }
        if matches!(
            status.as_str(),
            "completed" | "complete" | "succeeded" | "success" | "done" | "finished" | "ready"
        ) {
            return TaskState::Completed;
        }
        if matches!(
            status.as_str(),
            "pending"
                | "processing"
                | "running"
                | "queued"
                | "in_progress"
                | "in-progress"
                | "starting"
                | "generating"
        ) {
            return TaskState::Pending;
        }
    }
    if let Some(progress) = hints.progress {
        return if progress >= 100.0 {
            TaskState::Completed
        } else {
            TaskState::Pending
        };
    }

    let lower = text.to_ascii_lowercase();
    if text.chars().count() < 300
        && (lower.contains("not completed")
            || lower.contains("not finished")
            || lower.contains("not done")
            || lower.contains("incomplete")
            || lower.contains("not ready")
            || lower.contains("still running")
            || lower.contains("still processing"))
    {
        return TaskState::Pending;
    }
    if kind == "video" {
        if lower.contains("[resource: video/") || lower.contains("\"mimetype\":\"video/") {
            return TaskState::Completed;
        }
        if lower.contains("completed")
            || lower.contains("finished")
            || lower.contains("done")
            || lower.contains("success")
        {
            return TaskState::Completed;
        }
        if lower.contains("100%") {
            return TaskState::Completed;
        }
        if (lower.contains("failed") || lower.contains("error")) && text.chars().count() < 500 {
            return TaskState::Failed;
        }
        if lower.contains("pending")
            || lower.contains("processing")
            || lower.contains("running")
            || lower.contains("queued")
            || lower.contains("in progress")
            || lower.contains("generating")
            || lower.contains('%')
        {
            return TaskState::Pending;
        }
        // 完了した動画にはサムネイルが含まれる。
        if lower.contains("[image:") {
            return TaskState::Completed;
        }
        return TaskState::Pending;
    }

    if lower.contains("completed") || lower.contains("finished") || lower.contains("done") {
        return TaskState::Completed;
    }
    if (lower.contains("failed") || lower.contains("error")) && text.chars().count() < 500 {
        return TaskState::Failed;
    }
    if text.chars().count() >= 400 {
        return TaskState::Completed;
    }
    if lower.contains("pending")
        || lower.contains("processing")
        || lower.contains("running")
        || lower.contains("queued")
        || lower.contains("in progress")
        || lower.contains("not ready")
        || lower.contains("still")
        || lower.contains("researching")
        || lower.contains("wait")
        || lower.contains("not yet")
        || lower.contains("try again")
        || lower.contains("まだ")
    {
        return TaskState::Pending;
    }
    if text.trim().is_empty() || text.trim() == "(no content)" {
        return TaskState::Pending;
    }
    TaskState::Completed
}

fn failure_reason(result: &Value) -> Option<String> {
    let hints = status_hints(result);
    if hints.error_code.as_deref() == Some("rate_limit_exceeded") {
        return Some(
            "Gemini の動画生成枠が上限に達しているか、混雑しています（rate_limit_exceeded）。少し待ってから再試行してください。"
                .to_string(),
        );
    }
    match (hints.error_code.as_deref(), hints.error_message.as_deref()) {
        (Some(code), Some(message)) => Some(format!("{code}: {}", truncate_chars(message, 160))),
        (Some(code), None) => Some(code.to_string()),
        (None, Some(message)) => Some(truncate_chars(message, 200)),
        (None, None) => None,
    }
}

fn media_id_for_mime(text: &str, mime_prefix: &str) -> Option<String> {
    for part in text.split('[') {
        if part.starts_with("resource: ") && part.contains(mime_prefix) {
            if let Some(pos) = part.find("mediaId=") {
                let rest = &part[pos + "mediaId=".len()..];
                let id: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                    .collect();
                if !id.is_empty() {
                    return Some(id);
                }
            }
        }
    }
    None
}

fn extract_video_url(text: &str) -> Option<String> {
    for token in text.split(|c: char| {
        c.is_whitespace() || matches!(c, '[' | ']' | '(' | ')' | '<' | '>' | '"' | '\'')
    }) {
        let token = token.trim_end_matches([',', '.', ';']);
        if (token.starts_with("http://") || token.starts_with("https://"))
            && (token.contains(".mp4") || token.to_ascii_lowercase().contains("video"))
        {
            return Some(token.to_string());
        }
    }
    None
}

fn status_args(task: &PendingMcpTask) -> Value {
    if task.kind == "video" {
        json!({"id": task.task_id, "include_video": true})
    } else {
        json!({"id": task.task_id})
    }
}

async fn call_status(
    manager: &Arc<McpClientManager>,
    task: &PendingMcpTask,
    config: &ai_config::McpServerConfig,
    args: Value,
) -> Result<Value, String> {
    manager.discover(&task.server, config).await?;
    match manager
        .call_tool(&task.server, &task.status_tool, args.clone())
        .await
    {
        Ok(result) => Ok(result),
        Err(error) if mcp_error_invalidates_server(&error) => {
            manager.invalidate_server(&task.server).await;
            manager.discover(&task.server, config).await?;
            manager
                .call_tool(&task.server, &task.status_tool, args)
                .await
        }
        Err(error) => Err(error),
    }
}

pub async fn handle_timeout(
    state: &Arc<Mutex<Option<AichatState>>>,
    ctx: &ModuleContext,
    task: PendingMcpTask,
) {
    let manager = {
        let guard = state.lock().await;
        guard.as_ref().map(|st| st.mcp_manager.clone())
    };
    let Some(manager) = manager else {
        tracing::warn!(task_id = %task.task_id, "aichat state is not ready for MCP task poll");
        return;
    };
    let Some(config) = ctx
        .runtime
        .config
        .aichat_tools()
        .and_then(|tools| tools.mcp_servers.as_ref())
        .and_then(|servers| servers.get(&task.server))
        .cloned()
    else {
        tracing::warn!(server = %task.server, "MCP server config is missing for task poll");
        return;
    };

    let args = status_args(&task);
    let result = match call_status(&manager, &task, &config, args).await {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(
                task_id = %task.task_id,
                kind = %task.kind,
                error = %error,
                "MCP task status check failed"
            );
            reschedule_or_timeout(ctx, task).await;
            return;
        }
    };
    let text = format_mcp_tool_output(&result).text;
    match classify_task_result(&task.kind, &result, &text) {
        TaskState::Pending => {
            tracing::info!(
                task_id = %task.task_id,
                kind = %task.kind,
                attempt = task.attempt,
                text = %truncate_chars(&text, 300),
                "MCP task still pending"
            );
            reschedule_or_timeout(ctx, task).await;
        }
        TaskState::Failed => {
            tracing::warn!(
                task_id = %task.task_id,
                kind = %task.kind,
                reason = ?failure_reason(&result),
                "MCP task failed"
            );
            notify_failure(ctx, &task, &result).await;
        }
        TaskState::Completed => {
            tracing::info!(task_id = %task.task_id, kind = %task.kind, "MCP task completed");
            notify_success(ctx, &task, &result).await;
        }
    }
}

async fn reschedule_or_timeout(ctx: &ModuleContext, mut task: PendingMcpTask) {
    let now = now_ms();
    if task.attempt + 1 >= MAX_POLL_ATTEMPTS || now >= task.deadline_at {
        tracing::info!(task_id = %task.task_id, kind = %task.kind, "MCP task poll timed out");
        notify_timeout(ctx, &task).await;
        return;
    }
    task.attempt += 1;
    let delay = poll_delay_secs(task.attempt);
    let data = serde_json::to_value(&task).ok();
    if !ctx
        .runtime
        .set_timeout_with_persistence(MODULE_NAME, Duration::from_secs(delay), data)
        .await
    {
        tracing::warn!(task_id = %task.task_id, "failed to reschedule MCP task poll");
    }
}

fn reply_text_for_failure(kind: &str) -> &'static str {
    if kind == "video" {
        "動画の生成に失敗したみたいです…"
    } else {
        "Deep Research の調査に失敗したみたいです…"
    }
}

fn reply_text_for_timeout(kind: &str) -> &'static str {
    if kind == "video" {
        "動画の生成がまだ完了していません。もう少し時間がかかっているようです。"
    } else {
        "Deep Research の調査がまだ完了していません。もう少し時間がかかっているようです。"
    }
}

async fn notify_failure(ctx: &ModuleContext, task: &PendingMcpTask, result: &Value) {
    let mut text = reply_text_for_failure(&task.kind).to_string();
    if let Some(reason) = failure_reason(result) {
        text.push_str(&format!("\n理由: {reason}"));
    }
    post_reply(ctx, task, text, None).await;
}

async fn notify_timeout(ctx: &ModuleContext, task: &PendingMcpTask) {
    post_reply(
        ctx,
        task,
        reply_text_for_timeout(&task.kind).to_string(),
        None,
    )
    .await;
}

async fn notify_success(ctx: &ModuleContext, task: &PendingMcpTask, result: &Value) {
    let output = format_mcp_tool_output_with_media(result, Some(&ctx.runtime.media_store));
    if task.kind == "video" {
        let media_id = media_id_for_mime(&output.text, "video/");
        let url = extract_video_url(&output.text);
        let file_id = if let Some(media_id) = media_id {
            upload_media(ctx, task, json!({"mediaId": media_id})).await
        } else if let Some(url) = &url {
            upload_media(ctx, task, json!({"url": url})).await
        } else {
            None
        };
        let mut text = "動画ができました！".to_string();
        if file_id.is_none() {
            if let Some(url) = url {
                text.push_str(&format!("\n{url}"));
            } else {
                text.push_str("\n（動画ファイルの添付に失敗しました…）");
            }
        }
        post_reply(ctx, task, text, file_id).await;
        return;
    }

    let report = truncate_chars(output.text.trim(), 3000);
    let text = if report.is_empty() {
        "調査が完了しました。".to_string()
    } else {
        format!("調査が完了しました。\n\n{report}")
    };
    post_reply(ctx, task, text, None).await;
}

async fn upload_media(ctx: &ModuleContext, task: &PendingMcpTask, args: Value) -> Option<String> {
    let mut base = CapabilityExecutionContext::for_user(task.user_id.clone());
    base.is_master = true;
    base.is_verified_master_user_id = true;
    base.is_chat = task.is_chat;
    base.msg_id = task.msg_id.clone();
    base.visibility = task.visibility.clone();
    base.visible_user_ids = task.visible_user_ids.clone();
    base.is_confirmed_write_action = true;
    base.media_store = ctx.runtime.media_store.clone();
    let runtime = CapabilityRuntime::new(ctx.runtime.capabilities.clone(), base, Some(0), None);
    let raw = runtime
        .execute("misskey_upload_file", &args.to_string())
        .await;
    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(task_id = %task.task_id, error = %error, "failed to parse upload result");
            return None;
        }
    };
    if parsed.get("status").and_then(Value::as_str) != Some("ok") {
        tracing::warn!(
            task_id = %task.task_id,
            result = %truncate_chars(&raw, 500),
            "MCP task media upload failed"
        );
        return None;
    }
    parsed
        .get("data")
        .and_then(|data| data.get("fileId"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

async fn post_reply(
    ctx: &ModuleContext,
    task: &PendingMcpTask,
    text: String,
    file_id: Option<String>,
) {
    if task.is_chat {
        if let Err(error) = ctx
            .runtime
            .api
            .create_chat_message(&task.user_id, &text)
            .await
        {
            tracing::warn!(task_id = %task.task_id, error = %error, "failed to send MCP task chat reply");
        }
        return;
    }
    let mut extra = serde_json::Map::new();
    if !task.visible_user_ids.is_empty() {
        extra.insert(
            "visibleUserIds".to_string(),
            json!(task.visible_user_ids.clone()),
        );
    }
    let note = ai_misskey::CreateNote {
        text: Some(text),
        reply_id: Some(task.msg_id.clone()),
        visibility: task.visibility.clone(),
        file_ids: file_id.map(|id| vec![id]),
        extra,
        ..Default::default()
    };
    match ctx.runtime.api.create_note(note).await {
        Ok(created) => tracing::info!(
            task_id = %task.task_id,
            note_id = %created.id,
            "posted MCP task completion"
        ),
        Err(error) => tracing::warn!(
            task_id = %task.task_id,
            error = %error,
            "failed to post MCP task completion"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_result(text: &str) -> Value {
        json!({"content": [{"type": "text", "text": text}]})
    }

    #[test]
    fn extracts_task_id_from_labeled_text() {
        assert_eq!(
            extract_task_id("Video task started. Task ID: abc123def456"),
            Some("abc123def456".to_string())
        );
        assert_eq!(
            extract_task_id("Deep Research id=dr_1234567890"),
            Some("dr_1234567890".to_string())
        );
        assert_eq!(
            extract_task_id("Video task created: abc123def456"),
            Some("abc123def456".to_string())
        );
    }

    #[test]
    fn extracts_task_id_from_structured_content() {
        let result = json!({
            "content": [{"type": "text", "text": "started"}],
            "structuredContent": {"taskId": "vid_1234567890"},
        });
        assert_eq!(
            extract_task_id(&result_search_text(&result)),
            Some("vid_1234567890".to_string())
        );
    }

    #[test]
    fn classifies_video_progress() {
        let pending = text_result("Progress: 10%");
        assert_eq!(
            classify_task_result("video", &pending, &format_mcp_tool_output(&pending).text),
            TaskState::Pending
        );
        let completed = json!({
            "content": [
                {"type": "text", "text": "Video ready"},
                {"type": "resource", "resource": {"mimeType": "video/mp4", "blob": "QUJD"}},
            ]
        });
        assert_eq!(
            classify_task_result(
                "video",
                &completed,
                &format_mcp_tool_output(&completed).text
            ),
            TaskState::Completed
        );
        let failed = text_result("Generation failed");
        assert_eq!(
            classify_task_result("video", &failed, &format_mcp_tool_output(&failed).text),
            TaskState::Failed
        );
        let not_completed = text_result("Video is not completed yet.");
        assert_eq!(
            classify_task_result(
                "video",
                &not_completed,
                &format_mcp_tool_output(&not_completed).text
            ),
            TaskState::Pending
        );
        let structured_pending = json!({
            "content": [{"type": "text", "text": "waiting"}],
            "structuredContent": {"status": "processing", "progress": 10},
        });
        assert_eq!(
            classify_task_result(
                "video",
                &structured_pending,
                &format_mcp_tool_output(&structured_pending).text
            ),
            TaskState::Pending
        );
        let structured_completed = json!({
            "content": [{"type": "text", "text": "done"}],
            "structuredContent": {"status": "completed"},
        });
        assert_eq!(
            classify_task_result(
                "video",
                &structured_completed,
                &format_mcp_tool_output(&structured_completed).text
            ),
            TaskState::Completed
        );
    }

    #[test]
    fn classifies_deep_research() {
        let pending = text_result("Deep research is still running.");
        assert_eq!(
            classify_task_result(
                "deep_research",
                &pending,
                &format_mcp_tool_output(&pending).text
            ),
            TaskState::Pending
        );
        let report = text_result(&"研究結果 ".repeat(100));
        assert_eq!(
            classify_task_result(
                "deep_research",
                &report,
                &format_mcp_tool_output(&report).text
            ),
            TaskState::Completed
        );
        let short_report = text_result("The answer is 42.");
        assert_eq!(
            classify_task_result(
                "deep_research",
                &short_report,
                &format_mcp_tool_output(&short_report).text
            ),
            TaskState::Completed
        );
    }

    #[test]
    fn extracts_video_media_id() {
        assert_eq!(
            media_id_for_mime("[resource: video/mp4, mediaId=media_7]", "video/"),
            Some("media_7".to_string())
        );
        assert_eq!(
            media_id_for_mime("[image: image/png, mediaId=media_1]", "video/"),
            None
        );
    }

    #[test]
    fn extracts_rate_limit_failure_reason() {
        let result = json!({
            "content": [{
                "type": "text",
                "text": "{\"status\":\"failed\",\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"full capacity\"}}"
            }]
        });
        let reason = failure_reason(&result).expect("reason");
        assert!(reason.contains("rate_limit_exceeded"));
        assert!(reason.contains("動画生成枠"));
    }

    #[test]
    fn poll_delay_backs_off() {
        assert_eq!(poll_delay_secs(0), 120);
        assert_eq!(poll_delay_secs(2), 180);
        assert_eq!(poll_delay_secs(3), 300);
    }
}
