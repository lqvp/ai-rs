//! misskey-tools.ts の移植。Misskey API ツール。
//! 既定の読み取り結果は public のみに redact し、DTO に射影して返す。

use crate::aichat::note_context::visibility_allows_source_for_target;
use crate::aichat::types::{OpenaiFunctionTool, OpenaiFunctionToolDef};
use crate::misskey_action_capabilities::{normalize_user_target, UserTarget};
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicBool, Ordering};

pub struct LegacyReactionPolicy<'a> {
    pub external_content_seen: &'a AtomicBool,
    pub direct_user_text: &'a str,
}

pub const MISSKEY_TOOL_SEARCH_NOTES: &str = "misskey_search_notes";
pub const MISSKEY_TOOL_SHOW_NOTE: &str = "misskey_show_note";
pub const MISSKEY_TOOL_SEARCH_USERS: &str = "misskey_search_users";
pub const MISSKEY_TOOL_USER_NOTES: &str = "misskey_user_notes";
pub const MISSKEY_TOOL_CREATE_REACTION: &str = "misskey_create_reaction";

const MAX_RESULT_CHARS: usize = 8000;
const MAX_NOTE_TEXT_CHARS: usize = 500;
const MAX_USER_SEARCH_LIMIT: i64 = 10;

fn is_restricted_note(note: &Value) -> bool {
    let local_only = note
        .get("localOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let visibility = note.get("visibility").and_then(Value::as_str);
    local_only || !visibility.is_some_and(|v| visibility_allows_source_for_target(v, "public"))
}

fn redact_note(note: &Value) -> Value {
    if !note.is_object() {
        return Value::Null;
    }
    if is_restricted_note(note) {
        return Value::Null;
    }
    let mut copy = note.clone();
    for key in ["reply", "renote"] {
        if let Some(child) = copy.get(key).cloned() {
            copy[key] = redact_note(&child);
        }
    }
    copy
}

fn redact_notes(value: &Value) -> Value {
    let Some(arr) = value.as_array() else {
        return Value::Null;
    };
    Value::Array(
        arr.iter()
            .filter(|n| !is_restricted_note(n))
            .map(redact_note)
            .collect(),
    )
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn note_url(note: &Value, id: &str, server_host: &str) -> Option<String> {
    if let Some(url) = note
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(url.to_string());
    }
    let host = server_host.trim().trim_end_matches('/');
    if host.is_empty() {
        return None;
    }
    if host.starts_with("http://") || host.starts_with("https://") {
        Some(format!("{host}/notes/{id}"))
    } else {
        Some(format!("https://{host}/notes/{id}"))
    }
}

/// 公開ノートを最小 DTO に射影する。非公開・非オブジェクトは None。
fn project_note(note: &Value, server_host: &str) -> Option<Value> {
    if !note.is_object() || is_restricted_note(note) {
        return None;
    }
    let id = note.get("id").and_then(Value::as_str)?;
    let text = note
        .get("text")
        .and_then(Value::as_str)
        .map(|t| truncate_chars(t, MAX_NOTE_TEXT_CHARS));
    let cw = note.get("cw").and_then(Value::as_str).map(str::to_string);
    let visibility = note
        .get("visibility")
        .and_then(Value::as_str)
        .map(str::to_string);
    let reply_id = note
        .get("replyId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let renote_id = note
        .get("renoteId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut dto = Map::new();
    dto.insert("id".to_string(), json!(id));
    if let Some(url) = note_url(note, id, server_host) {
        dto.insert("url".to_string(), json!(url));
    }
    dto.insert(
        "createdAt".to_string(),
        json!(note.get("createdAt").and_then(Value::as_str)),
    );
    dto.insert("text".to_string(), json!(text));
    dto.insert("cw".to_string(), json!(cw));
    dto.insert("visibility".to_string(), json!(visibility));
    dto.insert("isReply".to_string(), json!(reply_id.is_some()));
    dto.insert("isRenote".to_string(), json!(renote_id.is_some()));
    dto.insert("replyId".to_string(), json!(reply_id));
    dto.insert("renoteId".to_string(), json!(renote_id));
    Some(Value::Object(dto))
}

/// 配列を DTO 配列に射影する。返却数が元配列より少なければ truncated。
fn project_note_list(value: &Value, server_host: &str, limit: usize) -> (Vec<Value>, bool) {
    let raw = value.as_array().map_or(&[][..], Vec::as_slice);
    let mut items = Vec::new();
    for note in raw {
        if let Some(dto) = project_note(note, server_host) {
            if items.len() < limit {
                items.push(dto);
            }
        }
    }
    let truncated = raw.len() > items.len();
    (items, truncated)
}

fn project_user(user: &Value) -> Option<Value> {
    let id = user.get("id").and_then(Value::as_str)?;
    let username = user.get("username").and_then(Value::as_str)?;
    Some(json!({
        "id": id,
        "username": username,
        "host": user.get("host").and_then(Value::as_str),
        "name": user.get("name").and_then(Value::as_str),
    }))
}

fn project_users(value: &Value) -> Value {
    let Some(arr) = value.as_array() else {
        return Value::Null;
    };
    Value::Array(arr.iter().filter_map(project_user).collect())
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
            parameters: json!({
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
            json!({
                "query": { "type": "string", "description": "検索クエリ" },
                "limit": { "type": "number", "description": "取得件数（最大20）" },
            }),
            vec!["query"],
        ),
        object_tool(
            MISSKEY_TOOL_SHOW_NOTE,
            "指定したIDのノートを詳細表示します。会話チェーンの確認に使ってください。",
            json!({
                "noteId": { "type": "string", "description": "ノートID" },
            }),
            vec!["noteId"],
        ),
        object_tool(
            MISSKEY_TOOL_SEARCH_USERS,
            "Misskeyのユーザーを検索します。ユーザーについての情報を調べたいときに使ってください。",
            json!({
                "query": { "type": "string", "description": "検索クエリ" },
                "limit": { "type": "number", "description": "取得件数（最大10）" },
            }),
            vec!["query"],
        ),
        object_tool(
            MISSKEY_TOOL_USER_NOTES,
            "指定したユーザーの公開ノート一覧を取得します。userId のほか acct（@user@host / user@host / @user）または username+host で指定でき、リモートユーザーの発言要約や文脈確認に使えます。",
            json!({
                "userId": { "type": "string", "description": "ユーザーID。分かっている場合はこれを使います。" },
                "acct": { "type": "string", "description": "対象ユーザーのacct（@user@host / user@host / @user）。userIdが不明な場合に使います。" },
                "username": { "type": "string", "description": "対象ユーザー名。host と組み合わせて指定できます。" },
                "host": { "type": "string", "description": "リモートユーザーのホスト。acct/username に含まれる場合は省略できます。" },
                "limit": { "type": "number", "description": "取得件数（最大20）" },
                "withReplies": { "type": "boolean", "description": "返信を含めるか（省略時 false）" },
                "withRenotes": { "type": "boolean", "description": "リノートを含めるか（省略時 false）" },
            }),
            vec![],
        ),
    ];

    if allow_reaction {
        tools.push(object_tool(
            MISSKEY_TOOL_CREATE_REACTION,
            "指定したノートに絵文字リアクションを付けます。ユーザーとの雑談を盛り上げるために使ってください。",
            json!({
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

fn char_len(text: &str) -> usize {
    text.chars().count()
}

fn truncate_array_result(arr: &[Value]) -> String {
    let prefix = "{\"truncated\":true,\"items\":[";
    let suffix = "]}";
    let budget = MAX_RESULT_CHARS.saturating_sub(char_len(prefix) + char_len(suffix));
    let mut used = 0usize;
    let mut rendered: Vec<String> = Vec::new();
    for item in arr {
        let rendered_item = serde_json::to_string(item).unwrap_or_else(|_| "null".to_string());
        let item_len = char_len(&rendered_item);
        let extra = if rendered.is_empty() {
            item_len
        } else {
            item_len + 1
        };
        if used + extra > budget {
            break;
        }
        used += extra;
        rendered.push(rendered_item);
    }
    format!("{prefix}{}{suffix}", rendered.join(","))
}

/// `notes` / `items` 配列を持つオブジェクトは配列を先頭から詰めて構造を保つ。
fn truncate_object_array(value: &Value) -> Option<String> {
    let obj = value.as_object()?;
    let key = ["notes", "items"]
        .into_iter()
        .find(|k| obj.get(*k).is_some_and(Value::is_array))?;
    let arr = obj.get(key)?.as_array()?;
    for keep in (0..=arr.len()).rev() {
        let mut candidate = obj.clone();
        candidate.insert(key.to_string(), Value::Array(arr[..keep].to_vec()));
        candidate.insert("truncated".to_string(), Value::Bool(true));
        let serialized = serde_json::to_string(&Value::Object(candidate)).ok()?;
        if char_len(&serialized) <= MAX_RESULT_CHARS {
            return Some(serialized);
        }
    }
    None
}

fn preview_result(text: &str) -> String {
    let mut preview: Vec<char> = text.chars().collect();
    loop {
        let preview_str: String = preview.iter().collect();
        let wrapped = json!({"truncated": true, "preview": preview_str});
        let serialized = serde_json::to_string(&wrapped)
            .unwrap_or_else(|_| "{\"truncated\":true,\"preview\":\"\"}".to_string());
        let len = char_len(&serialized);
        if len <= MAX_RESULT_CHARS || preview.is_empty() {
            return serialized;
        }
        let excess = len - MAX_RESULT_CHARS;
        let new_len = preview.len().saturating_sub(excess.max(1));
        preview.truncate(new_len);
    }
}

/// 常に valid JSON を返す。8000 字超は配列なら先頭要素、オブジェクトなら
/// 配列の切り詰めまたは preview ラップで 8000 字以内に収める。
fn stringify_result(value: &Value) -> String {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
    if char_len(&text) <= MAX_RESULT_CHARS {
        return text;
    }
    match value {
        Value::Array(arr) => truncate_array_result(arr),
        Value::Object(_) => truncate_object_array(value).unwrap_or_else(|| preview_result(&text)),
        _ => preview_result(&text),
    }
}

fn clamp_limit(value: Option<i64>, max: i64, fallback: i64) -> i64 {
    match value {
        Some(v) if v >= 1 => v.min(max),
        _ => fallback,
    }
}

fn tool_user_target_args(args: &Value) -> Value {
    let mut map = Map::new();
    if let Some(user_id) = args
        .get("userId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert("userId".to_string(), Value::String(user_id.to_string()));
    }
    let username = args
        .get("acct")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            args.get("username")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if let Some(username) = username {
        map.insert("username".to_string(), Value::String(username.to_string()));
    }
    if let Some(host) = args
        .get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert("host".to_string(), Value::String(host.to_string()));
    }
    Value::Object(map)
}

fn normalize_tool_user_target(args: &Value) -> Result<UserTarget, String> {
    normalize_user_target(&tool_user_target_args(args))
}

fn format_acct(username: &str, host: Option<&str>) -> String {
    match host {
        Some(host) => format!("@{username}@{host}"),
        None => format!("@{username}"),
    }
}

fn user_matches(username: &str, host: Option<&str>, user: &Value) -> bool {
    let user_username = user.get("username").and_then(Value::as_str);
    let user_host = user
        .get("host")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    user_username == Some(username) && user_host == host
}

/// Misskey ツール実行。api は endpoint+params で JSON を返す非同期関数として注入する
pub async fn execute_misskey_tool_call<F, Fut>(
    name: &str,
    arguments: &str,
    reaction_policy: Option<LegacyReactionPolicy<'_>>,
    server_host: Option<&str>,
    api: F,
) -> String
where
    F: Fn(String, serde_json::Value) -> Fut,
    Fut: std::future::Future<Output = Result<serde_json::Value, String>>,
{
    let server_host = server_host.unwrap_or("");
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
            let limit = clamp_limit(args.get("limit").and_then(Value::as_i64), 20, 10);
            match api(
                "notes/search".to_string(),
                json!({
                    "query": query,
                    "limit": limit,
                }),
            )
            .await
            {
                Ok(result) => {
                    let raw_count = result.as_array().map_or(0, Vec::len);
                    let redacted = redact_notes(&result);
                    let (items, truncated) =
                        project_note_list(&redacted, server_host, limit as usize);
                    let truncated = truncated || raw_count > items.len();
                    stringify_result(&json!({"truncated": truncated, "items": items}))
                }
                Err(e) => format!("Error: notes/search failed: {e}"),
            }
        }
        MISSKEY_TOOL_SHOW_NOTE => {
            let note_id = match require_string("noteId") {
                Ok(q) => q,
                Err(e) => return e,
            };
            match api("notes/show".to_string(), json!({ "noteId": note_id })).await {
                Ok(result) => {
                    let redacted = redact_note(&result);
                    let dto = if redacted.is_null() {
                        Value::Null
                    } else {
                        project_note(&redacted, server_host).unwrap_or(Value::Null)
                    };
                    stringify_result(&dto)
                }
                Err(e) => format!("Error: notes/show failed: {e}"),
            }
        }
        MISSKEY_TOOL_SEARCH_USERS => {
            let query = match require_string("query") {
                Ok(q) => q,
                Err(e) => return e,
            };
            call!(
                "users/search",
                json!({
                    "query": query,
                    "limit": clamp_limit(args.get("limit").and_then(Value::as_i64), 10, 5),
                }),
                project_users
            )
        }
        MISSKEY_TOOL_USER_NOTES => {
            let target = match normalize_tool_user_target(&args) {
                Ok(t) => t,
                Err(e) => return format!("Error: {name}: {e}"),
            };
            let (user_id, resolved) = match target {
                UserTarget::Id(id) => (id.clone(), json!({"userId": id, "acct": Value::Null})),
                UserTarget::Acct { username, host } => {
                    let acct = format_acct(&username, host.as_deref());
                    let mut show_params = json!({ "username": &username });
                    if let Some(h) = &host {
                        show_params["host"] = json!(h);
                    }
                    let show_result = api("users/show".to_string(), show_params).await;
                    let resolved_user = match &show_result {
                        Ok(user)
                            if user.get("id").and_then(Value::as_str).is_some()
                                && user_matches(&username, host.as_deref(), user) =>
                        {
                            Some(user.clone())
                        }
                        _ => None,
                    };
                    if let Some(user) = resolved_user {
                        let id = user
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        (id.clone(), json!({"userId": id, "acct": acct}))
                    } else {
                        let query = acct.clone();
                        match api(
                            "users/search".to_string(),
                            json!({ "query": query, "limit": MAX_USER_SEARCH_LIMIT }),
                        )
                        .await
                        {
                            Ok(result) => {
                                let candidates = result.as_array().cloned().unwrap_or_default();
                                let exact: Vec<&Value> = candidates
                                    .iter()
                                    .filter(|c| user_matches(&username, host.as_deref(), c))
                                    .collect();
                                if exact.len() == 1 {
                                    match exact[0].get("id").and_then(Value::as_str) {
                                        Some(id) => (
                                            id.to_string(),
                                            json!({"userId": id, "acct": acct}),
                                        ),
                                        None => {
                                            return format!(
                                                "Error: {name}: ユーザー {acct} のIDを取得できませんでした。"
                                            )
                                        }
                                    }
                                } else if exact.len() > 1 {
                                    return format!(
                                        "Error: {name}: ユーザー {acct} の候補が複数あり曖昧です。"
                                    );
                                } else if candidates.iter().any(|c| {
                                    c.get("username").and_then(Value::as_str)
                                        == Some(username.as_str())
                                }) {
                                    return format!(
                                        "Error: {name}: ユーザー {acct} が見つかりません（host不一致）。"
                                    );
                                } else {
                                    return format!(
                                        "Error: {name}: ユーザー {acct} が見つかりません。"
                                    );
                                }
                            }
                            Err(e) => {
                                return format!(
                                    "Error: {name}: ユーザー {acct} の検索に失敗しました: {e}"
                                )
                            }
                        }
                    }
                }
            };
            let limit = clamp_limit(args.get("limit").and_then(Value::as_i64), 20, 10);
            let with_replies = args
                .get("withReplies")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let with_renotes = args
                .get("withRenotes")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match api(
                "users/notes".to_string(),
                json!({
                    "userId": user_id,
                    "limit": limit,
                    "withReplies": with_replies,
                    "withRenotes": with_renotes,
                }),
            )
            .await
            {
                Ok(result) => {
                    let raw_count = result.as_array().map_or(0, Vec::len);
                    let redacted = redact_notes(&result);
                    let (notes, truncated) =
                        project_note_list(&redacted, server_host, limit as usize);
                    let truncated = truncated || raw_count > notes.len();
                    stringify_result(&json!({
                        "resolved": resolved,
                        "notes": notes,
                        "truncated": truncated,
                    }))
                }
                Err(e) => format!("Error: users/notes failed: {e}"),
            }
        }
        MISSKEY_TOOL_CREATE_REACTION => {
            let Some(policy) = reaction_policy else {
                return format!("Error: {name} is not allowed in this context.");
            };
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
            if policy.external_content_seen.load(Ordering::SeqCst)
                && (!note_id.bytes().all(|b| b.is_ascii_alphanumeric())
                    || !crate::misskey_action_capabilities::reaction_is_t1_grounded(
                        policy.direct_user_text,
                        &note_id,
                        &emoji,
                        server_host,
                    ))
            {
                return "Error: External content was used. Ask the master to explicitly specify the note and emoji before reacting.".to_string();
            }
            // TS parity — 絵文字は正規化せずそのまま渡す
            call!(
                "notes/reactions/create",
                json!({ "noteId": note_id, "reaction": emoji }),
                |v: &Value| v.clone()
            )
        }
        _ => format!("Error: unknown misskey tool \"{name}\"."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    fn note(id: &str, visibility: &str) -> Value {
        json!({
            "id": id,
            "userId": "u1",
            "text": format!("text {id}"),
            "cw": null,
            "visibility": visibility,
            "createdAt": "2026-01-01T00:00:00.000Z",
            "localOnly": false,
            "user": {"id": "u1", "username": "alice"},
            "reactions": {"👍": 1},
            "files": [],
            "poll": null,
            "emojis": {},
        })
    }

    #[test]
    fn redact_note_excludes_non_public_and_non_objects() {
        assert!(redact_note(&note("ok", "public")).is_object());
        for visibility in ["home", "followers", "specified", "localOnly", "unknown"] {
            assert_eq!(
                redact_note(&note("bad", visibility)),
                Value::Null,
                "visibility={visibility}"
            );
        }
        let mut missing = note("missing", "public");
        missing
            .as_object_mut()
            .expect("object")
            .remove("visibility");
        assert_eq!(redact_note(&missing), Value::Null);

        let mut local_only = note("local", "public");
        local_only["localOnly"] = json!(true);
        assert_eq!(redact_note(&local_only), Value::Null);

        assert_eq!(redact_note(&json!("plain")), Value::Null);
        assert_eq!(redact_note(&json!([1, 2])), Value::Null);
        assert_eq!(redact_note(&Value::Null), Value::Null);
    }

    #[test]
    fn redact_note_redacts_nested_reply() {
        let mut parent = note("p", "public");
        parent["reply"] = note("r", "home");
        let redacted = redact_note(&parent);
        assert!(redacted["reply"].is_null());
        assert_eq!(redacted["id"], json!("p"));
    }

    #[test]
    fn redact_notes_filters_restricted_and_non_array_is_null() {
        let arr = json!([
            note("a", "public"),
            note("b", "home"),
            note("c", "followers"),
            note("d", "specified"),
            note("e", "public"),
        ]);
        let redacted = redact_notes(&arr);
        let ids: Vec<&str> = redacted
            .as_array()
            .expect("array")
            .iter()
            .map(|n| n["id"].as_str().expect("id"))
            .collect();
        assert_eq!(ids, vec!["a", "e"]);

        let missing_visibility = json!([{"id": "m", "localOnly": false}]);
        assert_eq!(redact_notes(&missing_visibility), json!([]));

        let mixed = json!([1, note("a", "public")]);
        assert_eq!(redact_notes(&mixed).as_array().expect("array").len(), 1);

        assert_eq!(redact_notes(&json!({"id": "x"})), Value::Null);
        assert_eq!(redact_notes(&json!("x")), Value::Null);
        assert_eq!(redact_notes(&Value::Null), Value::Null);
    }

    #[test]
    fn normalize_tool_user_target_parses_acct_forms() {
        let cases = [
            (
                json!({"acct": "@alice@remote.example"}),
                "alice",
                Some("remote.example"),
            ),
            (
                json!({"acct": "alice@remote.example"}),
                "alice",
                Some("remote.example"),
            ),
            (json!({"acct": "@alice"}), "alice", None),
            (
                json!({"username": "alice", "host": "remote.example"}),
                "alice",
                Some("remote.example"),
            ),
        ];
        for (args, expected_username, expected_host) in cases {
            let Ok(UserTarget::Acct { username, host }) = normalize_tool_user_target(&args) else {
                panic!("expected acct target: args={args}");
            };
            assert_eq!(username, expected_username);
            assert_eq!(host.as_deref(), expected_host);
        }

        let Ok(UserTarget::Id(id)) =
            normalize_tool_user_target(&json!({"userId": "u1", "acct": "@alice@remote.example"}))
        else {
            panic!("expected id target");
        };
        assert_eq!(id, "u1");
    }

    #[test]
    fn normalize_tool_user_target_rejects_invalid_and_mismatched() {
        let invalid = [
            json!({"acct": "alice@remote.example", "host": "other.example"}),
            json!({"acct": "a@b@c"}),
            json!({"acct": "alice bad"}),
            json!({"username": "alice", "host": "bad host"}),
            json!({}),
        ];
        for args in invalid {
            assert!(normalize_tool_user_target(&args).is_err(), "args={args}");
        }
    }

    #[test]
    fn stringify_result_keeps_small_values_as_is() {
        assert_eq!(stringify_result(&json!({"a": 1})), "{\"a\":1}");
        assert_eq!(stringify_result(&Value::Null), "null");
    }

    #[test]
    fn stringify_result_truncates_large_array_to_valid_json() {
        let items: Vec<Value> = (0..200)
            .map(|i| json!({"id": i, "text": "あ".repeat(100)}))
            .collect();
        let out = stringify_result(&Value::Array(items));
        assert!(out.chars().count() <= MAX_RESULT_CHARS);
        let parsed: Value = serde_json::from_str(&out).expect("valid json");
        assert_eq!(parsed["truncated"], json!(true));
        let kept = parsed["items"].as_array().expect("items");
        assert_ne!(kept.len(), 0);
    }

    #[test]
    fn stringify_result_wraps_large_object_in_preview() {
        let out = stringify_result(&json!({"blob": "x".repeat(10000)}));
        assert!(out.chars().count() <= MAX_RESULT_CHARS);
        let parsed: Value = serde_json::from_str(&out).expect("valid json");
        assert_eq!(parsed["truncated"], json!(true));
        assert!(parsed["preview"].is_string());
    }

    #[test]
    fn stringify_result_truncates_object_notes_array_preserving_fields() {
        let notes: Vec<Value> = (0..30)
            .map(|i| json!({"id": i, "text": "あ".repeat(400)}))
            .collect();
        let value = json!({"resolved": {"userId": "u1"}, "notes": notes, "truncated": false});
        let out = stringify_result(&value);
        assert!(out.chars().count() <= MAX_RESULT_CHARS);
        let parsed: Value = serde_json::from_str(&out).expect("valid json");
        assert_eq!(parsed["truncated"], json!(true));
        assert_eq!(parsed["resolved"]["userId"], json!("u1"));
        let kept = parsed["notes"].as_array().expect("notes");
        assert_ne!(kept.len(), 0);
        assert!(kept.len() < 30);
    }

    #[test]
    fn stringify_result_truncates_large_scalar_to_valid_json() {
        let out = stringify_result(&Value::String("x".repeat(10000)));
        assert!(out.chars().count() <= MAX_RESULT_CHARS);
        let parsed: Value = serde_json::from_str(&out).expect("valid json");
        assert_eq!(parsed["truncated"], json!(true));
    }

    #[test]
    fn project_note_projects_dto_and_generates_url() {
        let dto = project_note(&note("n1", "public"), "https://example.com").expect("dto");
        let obj = dto.as_object().expect("object");
        for key in ["user", "reactions", "files", "poll", "emojis"] {
            assert!(!obj.contains_key(key), "unexpected key {key}");
        }
        assert_eq!(dto["url"], json!("https://example.com/notes/n1"));
        assert_eq!(dto["id"], json!("n1"));
        assert_eq!(dto["visibility"], json!("public"));
        assert_eq!(dto["isReply"], json!(false));
        assert_eq!(dto["isRenote"], json!(false));

        let mut with_url = note("n2", "public");
        with_url["url"] = json!("https://remote.example/notes/n2");
        assert_eq!(
            project_note(&with_url, "https://example.com").expect("dto")["url"],
            json!("https://remote.example/notes/n2")
        );
        assert_eq!(
            project_note(&note("n3", "public"), "example.com").expect("dto")["url"],
            json!("https://example.com/notes/n3")
        );
        let no_host = project_note(&note("n4", "public"), "").expect("dto");
        assert!(!no_host.as_object().expect("object").contains_key("url"));

        assert!(project_note(&note("n5", "home"), "https://example.com").is_none());

        let mut long = note("n6", "public");
        long["text"] = json!("あ".repeat(600));
        let dto = project_note(&long, "https://example.com").expect("dto");
        assert_eq!(
            dto["text"].as_str().expect("text").chars().count(),
            MAX_NOTE_TEXT_CHARS
        );
    }

    #[tokio::test]
    async fn user_notes_resolves_acct_via_users_show() {
        let calls = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let calls_clone = calls.clone();
        let api = move |endpoint: String, params: Value| {
            let calls = calls_clone.clone();
            async move {
                calls
                    .lock()
                    .expect("lock")
                    .push((endpoint.clone(), params.clone()));
                match endpoint.as_str() {
                    "users/show" => {
                        Ok(json!({"id": "u1", "username": "alice", "host": "remote.example"}))
                    }
                    "users/notes" => Ok(json!([note("n1", "public"), note("n2", "home")])),
                    _ => Err("unexpected".to_string()),
                }
            }
        };
        let out = execute_misskey_tool_call(
            MISSKEY_TOOL_USER_NOTES,
            &json!({"acct": "@alice@remote.example", "limit": 5}).to_string(),
            None,
            Some("https://example.com"),
            api,
        )
        .await;
        let parsed: Value = serde_json::from_str(&out).expect("valid json");
        assert_eq!(parsed["resolved"]["userId"], json!("u1"));
        assert_eq!(parsed["resolved"]["acct"], json!("@alice@remote.example"));
        assert_eq!(parsed["notes"].as_array().expect("notes").len(), 1);
        assert_eq!(parsed["notes"][0]["id"], json!("n1"));
        assert_eq!(parsed["truncated"], json!(true));

        let recorded = calls.lock().expect("lock");
        assert_eq!(recorded[0].0, "users/show");
        assert_eq!(recorded[0].1["username"], json!("alice"));
        assert_eq!(recorded[0].1["host"], json!("remote.example"));
        let notes_call = recorded
            .iter()
            .find(|(endpoint, _)| endpoint == "users/notes")
            .expect("users/notes call");
        assert_eq!(notes_call.1["userId"], json!("u1"));
        assert_eq!(notes_call.1["limit"], json!(5));
        assert_eq!(notes_call.1["withReplies"], json!(false));
        assert_eq!(notes_call.1["withRenotes"], json!(false));
        assert!(recorded
            .iter()
            .all(|(endpoint, _)| endpoint != "users/search"));
    }

    #[tokio::test]
    async fn user_notes_falls_back_to_exact_user_search() {
        let calls = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let calls_clone = calls.clone();
        let api = move |endpoint: String, params: Value| {
            let calls = calls_clone.clone();
            async move {
                calls
                    .lock()
                    .expect("lock")
                    .push((endpoint.clone(), params.clone()));
                match endpoint.as_str() {
                    "users/show" => Err("API error (status 404)".to_string()),
                    "users/search" => Ok(json!([
                        {"id": "wrong-host", "username": "alice", "host": "other.example"},
                        {"id": "right", "username": "alice", "host": "remote.example"},
                    ])),
                    "users/notes" => Ok(json!([note("n1", "public")])),
                    _ => Err("unexpected".to_string()),
                }
            }
        };
        let out = execute_misskey_tool_call(
            MISSKEY_TOOL_USER_NOTES,
            &json!({"acct": "@alice@remote.example"}).to_string(),
            None,
            Some("https://example.com"),
            api,
        )
        .await;
        let parsed: Value = serde_json::from_str(&out).expect("valid json");
        assert_eq!(parsed["resolved"]["userId"], json!("right"));
        assert_eq!(parsed["notes"].as_array().expect("notes").len(), 1);
        assert_eq!(parsed["truncated"], json!(false));

        let recorded = calls.lock().expect("lock");
        let search_call = recorded
            .iter()
            .find(|(endpoint, _)| endpoint == "users/search")
            .expect("users/search call");
        assert_eq!(search_call.1["query"], json!("@alice@remote.example"));
        assert_eq!(search_call.1["limit"], json!(MAX_USER_SEARCH_LIMIT));
    }

    async fn run_user_notes_search(candidates: Value) -> String {
        let api = move |endpoint: String, _params: Value| {
            let candidates = candidates.clone();
            async move {
                match endpoint.as_str() {
                    "users/show" => Err("API error (status 404)".to_string()),
                    "users/search" => Ok(candidates),
                    "users/notes" => Ok(json!([])),
                    _ => Err("unexpected".to_string()),
                }
            }
        };
        execute_misskey_tool_call(
            MISSKEY_TOOL_USER_NOTES,
            &json!({"acct": "@alice@remote.example"}).to_string(),
            None,
            Some("https://example.com"),
            api,
        )
        .await
    }

    #[tokio::test]
    async fn user_notes_search_ambiguous_is_error() {
        let out = run_user_notes_search(json!([
            {"id": "u1", "username": "alice", "host": "remote.example"},
            {"id": "u2", "username": "alice", "host": "remote.example"},
        ]))
        .await;
        assert!(out.starts_with("Error"), "out={out}");
        assert!(out.contains("曖昧"), "out={out}");
    }

    #[tokio::test]
    async fn user_notes_search_host_mismatch_is_error() {
        let out = run_user_notes_search(json!([
            {"id": "u1", "username": "alice", "host": "other.example"},
        ]))
        .await;
        assert!(out.starts_with("Error"), "out={out}");
        assert!(out.contains("見つかりません"), "out={out}");
    }

    #[tokio::test]
    async fn user_notes_search_empty_is_error() {
        let out = run_user_notes_search(json!([])).await;
        assert!(out.starts_with("Error"), "out={out}");
        assert!(out.contains("見つかりません"), "out={out}");
    }

    #[tokio::test]
    async fn user_notes_direct_user_id_reports_resolved_without_lookup() {
        let calls = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let calls_clone = calls.clone();
        let api = move |endpoint: String, params: Value| {
            let calls = calls_clone.clone();
            async move {
                calls
                    .lock()
                    .expect("lock")
                    .push((endpoint.clone(), params.clone()));
                match endpoint.as_str() {
                    "users/notes" => Ok(json!([note("n1", "public")])),
                    _ => Err("unexpected".to_string()),
                }
            }
        };
        let out = execute_misskey_tool_call(
            MISSKEY_TOOL_USER_NOTES,
            &json!({"userId": "u9"}).to_string(),
            None,
            Some("https://example.com"),
            api,
        )
        .await;
        let parsed: Value = serde_json::from_str(&out).expect("valid json");
        assert_eq!(parsed["resolved"]["userId"], json!("u9"));
        assert!(parsed["resolved"]["acct"].is_null());
        assert_eq!(parsed["notes"].as_array().expect("notes").len(), 1);
        assert_eq!(parsed["truncated"], json!(false));
        let recorded = calls.lock().expect("lock");
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "users/notes");
    }

    #[tokio::test]
    async fn legacy_reaction_checks_live_provenance_and_binds_both_arguments() {
        let external_content_seen = AtomicBool::new(false);
        let calls = Mutex::new(Vec::new());
        let request = "React to https://example.com/notes/n1 with 👍🏽";
        for (external_seen, allowed, text, target, emoji, dispatched) in [
            (false, true, "Find some notes", "n1", "👍", true),
            (true, true, request, "n1", "👍", false),
            (true, true, request, "n2", "👍🏽", false),
            (true, true, request, "n1", "👍🏽", true),
            (true, false, request, "n1", "👍🏽", false),
            (true, true, "React to n1 with :wave:", "n1", ":wave:", true),
            (true, true, "Look up n1 and :wave:", "n1", ":wave:", false),
            (
                true,
                true,
                "React to https://remote.example/notes/n1 with 👍🏽",
                "n1",
                "👍🏽",
                false,
            ),
        ] {
            let policy = allowed.then_some(LegacyReactionPolicy {
                external_content_seen: &external_content_seen,
                direct_user_text: text,
            });
            external_content_seen.store(external_seen, Ordering::SeqCst);
            let result = execute_misskey_tool_call(
                MISSKEY_TOOL_CREATE_REACTION,
                &json!({"noteId": target, "emoji": emoji}).to_string(),
                policy,
                Some("https://example.com"),
                |endpoint, args| {
                    calls.lock().expect("lock").push((endpoint, args));
                    async { Ok(Value::Null) }
                },
            )
            .await;
            let mut recorded = calls.lock().expect("lock");
            if dispatched {
                assert_eq!(result, "null");
                assert_eq!(
                    recorded.as_slice(),
                    &[(
                        "notes/reactions/create".to_string(),
                        json!({"noteId": target, "reaction": emoji})
                    )]
                );
            } else {
                assert!(result.starts_with("Error:"));
                assert!(recorded.is_empty());
            }
            recorded.clear();
        }
    }

    #[tokio::test]
    async fn show_note_projects_dto_and_hides_restricted() {
        let public_api =
            move |_endpoint: String, _params: Value| async move { Ok(note("n1", "public")) };
        let out = execute_misskey_tool_call(
            MISSKEY_TOOL_SHOW_NOTE,
            &json!({"noteId": "n1"}).to_string(),
            None,
            Some("example.com"),
            public_api,
        )
        .await;
        let parsed: Value = serde_json::from_str(&out).expect("valid json");
        assert_eq!(parsed["id"], json!("n1"));
        assert!(parsed.get("user").is_none());
        assert_eq!(parsed["url"], json!("https://example.com/notes/n1"));

        let restricted_api =
            move |_endpoint: String, _params: Value| async move { Ok(note("n2", "followers")) };
        let out = execute_misskey_tool_call(
            MISSKEY_TOOL_SHOW_NOTE,
            &json!({"noteId": "n2"}).to_string(),
            None,
            Some("example.com"),
            restricted_api,
        )
        .await;
        assert_eq!(out, "null");
    }

    #[tokio::test]
    async fn search_notes_projects_items_and_redacts() {
        let api = move |_endpoint: String, _params: Value| async move {
            Ok(json!([note("a", "public"), note("b", "home")]))
        };
        let out = execute_misskey_tool_call(
            MISSKEY_TOOL_SEARCH_NOTES,
            &json!({"query": "text"}).to_string(),
            None,
            Some("example.com"),
            api,
        )
        .await;
        let parsed: Value = serde_json::from_str(&out).expect("valid json");
        assert_eq!(parsed["items"].as_array().expect("items").len(), 1);
        assert_eq!(parsed["items"][0]["id"], json!("a"));
        assert_eq!(parsed["truncated"], json!(true));
    }

    #[tokio::test]
    async fn search_users_projects_minimal_dto() {
        let api = move |_endpoint: String, _params: Value| async move {
            Ok(json!([{
                "id": "u1",
                "username": "alice",
                "host": null,
                "name": "Alice",
                "description": "secret",
                "avatarUrl": "https://example.com/a.png",
            }]))
        };
        let out = execute_misskey_tool_call(
            MISSKEY_TOOL_SEARCH_USERS,
            &json!({"query": "alice"}).to_string(),
            None,
            Some("example.com"),
            api,
        )
        .await;
        let parsed: Value = serde_json::from_str(&out).expect("valid json");
        let obj = parsed[0].as_object().expect("object");
        assert_eq!(obj.len(), 4);
        assert_eq!(parsed[0]["id"], json!("u1"));
        assert!(obj.get("description").is_none());
    }
}
