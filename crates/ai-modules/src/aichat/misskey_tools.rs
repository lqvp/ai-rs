//! misskey-tools.ts の移植。Misskey API ツール。
//! 限定公開ノートの漏えい防止 redact まで TS parity。

use crate::aichat::types::{OpenaiFunctionTool, OpenaiFunctionToolDef};

pub const MISSKEY_TOOL_SEARCH_NOTES: &str = "misskey_search_notes";
pub const MISSKEY_TOOL_SHOW_NOTE: &str = "misskey_show_note";
pub const MISSKEY_TOOL_SEARCH_USERS: &str = "misskey_search_users";
pub const MISSKEY_TOOL_USER_NOTES: &str = "misskey_user_notes";
pub const MISSKEY_TOOL_CREATE_REACTION: &str = "misskey_create_reaction";

const MAX_RESULT_CHARS: usize = 8000;

fn is_restricted_note(note: &serde_json::Value) -> bool {
    let local_only = note
        .get("localOnly")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let visibility = note.get("visibility").and_then(|v| v.as_str());
    local_only || matches!(visibility, Some("specified" | "followers"))
}

fn redact_note(note: &serde_json::Value) -> serde_json::Value {
    if !note.is_object() {
        return note.clone();
    }
    if is_restricted_note(note) {
        return serde_json::Value::Null;
    }
    let mut copy = note.clone();
    for key in ["reply", "renote"] {
        if let Some(child) = copy.get(key).cloned() {
            copy[key] = redact_note(&child);
        }
    }
    copy
}

fn redact_notes(value: &serde_json::Value) -> serde_json::Value {
    let Some(arr) = value.as_array() else {
        return value.clone();
    };
    serde_json::Value::Array(
        arr.iter()
            .filter(|n| !is_restricted_note(n))
            .map(redact_note)
            .collect(),
    )
}

fn object_tool(
    name: &str,
    description: &str,
    properties: serde_json::Value,
    required: Vec<&str>,
) -> OpenaiFunctionTool {
    OpenaiFunctionTool {
        r#type: "function".to_string(),
        function: OpenaiFunctionToolDef {
            name: name.to_string(),
            description: Some(description.to_string()),
            parameters: serde_json::json!({
                "type": "object",
                "properties": properties,
                "required": required,
            }),
        },
    }
}

/// Misskey ツール仕様 (TS parity — description まで同一)
pub fn build_misskey_tool_specs(allow_reaction: bool) -> Vec<OpenaiFunctionTool> {
    let mut tools = vec![
        object_tool(
            MISSKEY_TOOL_SEARCH_NOTES,
            "Misskeyのサーバー内ノートを全文検索します。過去の会話や話題を調べたいときに使ってください。",
            serde_json::json!({
                "query": { "type": "string", "description": "検索クエリ" },
                "limit": { "type": "number", "description": "取得件数（最大20）" },
            }),
            vec!["query"],
        ),
        object_tool(
            MISSKEY_TOOL_SHOW_NOTE,
            "指定したIDのノートを詳細表示します。会話チェーンの確認に使ってください。",
            serde_json::json!({
                "noteId": { "type": "string", "description": "ノートID" },
            }),
            vec!["noteId"],
        ),
        object_tool(
            MISSKEY_TOOL_SEARCH_USERS,
            "Misskeyのユーザーを検索します。ユーザーについての情報を調べたいときに使ってください。",
            serde_json::json!({
                "query": { "type": "string", "description": "検索クエリ" },
                "limit": { "type": "number", "description": "取得件数（最大10）" },
            }),
            vec!["query"],
        ),
        object_tool(
            MISSKEY_TOOL_USER_NOTES,
            "指定したユーザーの投稿一覧を取得します。発言の文脈を知りたいときに使ってください。",
            serde_json::json!({
                "userId": { "type": "string", "description": "ユーザーID" },
                "limit": { "type": "number", "description": "取得件数（最大20）" },
            }),
            vec!["userId"],
        ),
    ];

    if allow_reaction {
        tools.push(object_tool(
            MISSKEY_TOOL_CREATE_REACTION,
            "指定したノートに絵文字リアクションを付けます。ユーザーとの雑談を盛り上げるために使ってください。",
            serde_json::json!({
                "noteId": { "type": "string", "description": "ノートID" },
                "emoji": {
                    "type": "string",
                    "description": "リアクションに使う絵文字（例: 👍, ❗）。カスタム絵文字は :emoji_name: 形式。",
                },
            }),
            vec!["noteId", "emoji"],
        ));
    }
    tools
}

fn stringify_result(value: &serde_json::Value) -> String {
    let text = serde_json::to_string(value).unwrap_or_default();
    if text.is_empty() || text == "null" {
        return "API call succeeded (no response body).".to_string();
    }
    text.chars().take(MAX_RESULT_CHARS).collect()
}

fn clamp_limit(value: Option<i64>, max: i64, fallback: i64) -> i64 {
    match value {
        Some(v) if v >= 1 => v.min(max),
        _ => fallback,
    }
}

/// Misskey ツール実行。api は endpoint+params で JSON を返す非同期関数として注入する
pub async fn execute_misskey_tool_call<F, Fut>(
    name: &str,
    arguments: &str,
    allow_reaction: bool,
    api: F,
) -> String
where
    F: Fn(String, serde_json::Value) -> Fut,
    Fut: std::future::Future<Output = Result<serde_json::Value, String>>,
{
    let args: serde_json::Value = match serde_json::from_str::<serde_json::Value>(arguments) {
        Ok(v) if v.is_object() => v,
        Ok(_) => return format!("Error: {name} arguments must be a JSON object."),
        Err(e) => return format!("Error: {name} arguments JSON parse failed: {e}"),
    };

    let require_string = |key: &str| -> Result<String, String> {
        args.get(key)
            .and_then(|v| v.as_str())
            .map(std::string::ToString::to_string)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("Error: {name} requires a non-empty \"{key}\" string."))
    };

    macro_rules! call {
        ($endpoint:expr, $params:expr, $transform:expr) => {
            match api($endpoint.to_string(), $params).await {
                Ok(result) => stringify_result(&$transform(&result)),
                Err(e) => format!("Error: {} failed: {}", $endpoint, e),
            }
        };
    }

    match name {
        MISSKEY_TOOL_SEARCH_NOTES => {
            let query = match require_string("query") {
                Ok(q) => q,
                Err(e) => return e,
            };
            call!(
                "notes/search",
                serde_json::json!({
                    "query": query,
                    "limit": clamp_limit(args.get("limit").and_then(serde_json::Value::as_i64), 20, 10),
                }),
                redact_notes
            )
        }
        MISSKEY_TOOL_SHOW_NOTE => {
            let note_id = match require_string("noteId") {
                Ok(q) => q,
                Err(e) => return e,
            };
            call!(
                "notes/show",
                serde_json::json!({ "noteId": note_id }),
                redact_note
            )
        }
        MISSKEY_TOOL_SEARCH_USERS => {
            let query = match require_string("query") {
                Ok(q) => q,
                Err(e) => return e,
            };
            call!(
                "users/search",
                serde_json::json!({
                    "query": query,
                    "limit": clamp_limit(args.get("limit").and_then(serde_json::Value::as_i64), 10, 5),
                }),
                |v: &serde_json::Value| v.clone()
            )
        }
        MISSKEY_TOOL_USER_NOTES => {
            let user_id = match require_string("userId") {
                Ok(q) => q,
                Err(e) => return e,
            };
            call!(
                "users/notes",
                serde_json::json!({
                    "userId": user_id,
                    "limit": clamp_limit(args.get("limit").and_then(serde_json::Value::as_i64), 20, 10),
                }),
                redact_notes
            )
        }
        MISSKEY_TOOL_CREATE_REACTION => {
            if !allow_reaction {
                return format!("Error: {name} is not allowed in this context.");
            }
            let note_id = match require_string("noteId") {
                Ok(q) => q,
                Err(e) => return e,
            };
            let emoji = match require_string("emoji") {
                Ok(q) => q,
                Err(e) => return e,
            };
            // capability 版 (MAX_EMOJI_CHARS=100) と同じ上限だけは適用する。
            // 無制限だと巨大文字列で API エラーを誘発でき、エラー本文が
            // LLM コンテキストへ流れる
            if emoji.chars().count() > 100 {
                return "Error: emoji is too long (max 100 characters).".to_string();
            }
            // TS parity — 絵文字は正規化せずそのまま渡す
            call!(
                "notes/reactions/create",
                serde_json::json!({ "noteId": note_id, "reaction": emoji }),
                |v: &serde_json::Value| v.clone()
            )
        }
        _ => format!("Error: unknown misskey tool \"{name}\"."),
    }
}
