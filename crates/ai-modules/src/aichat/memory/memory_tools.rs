//! memory/memory-tools.ts の移植。memory_search ツール (master専用)。

use super::memory_normalize::tokenize_for_retrieval;
use super::memory_retriever::{has_query_relevance, score_memory_for_query};
use super::memory_store::AichatMemoryStore;
use super::types::MemoryEntry;
use crate::aichat::types::{OpenaiFunctionTool, OpenaiToolCall};
use std::collections::HashSet;

pub const MEMORY_TOOL_SEARCH: &str = "memory_search";

const MAX_RESULTS: i64 = 8;
const DAY_MS: i64 = 86_400_000;

fn generic_memory_query_tokens() -> HashSet<&'static str> {
    [
        "について",
        "教えて",
        "おしえて",
        "ください",
        "確認",
        "調べて",
        "見て",
        "知りたい",
        "聞きたい",
    ]
    .into_iter()
    .collect()
}

fn broad_profile_query_tokens() -> HashSet<&'static str> {
    [
        "普段",
        "日常",
        "生活",
        "生活リズム",
        "リズム",
        "習慣",
        "悩み",
        "相談",
        "人柄",
        "最近",
        "様子",
        "活動",
        "近況",
        "趣味",
        "好み",
        "性格",
        "傾向",
        "紹介",
        "助言",
        "励まし",
        "応援",
        "アドバイス",
    ]
    .into_iter()
    .collect()
}

/// memory_search のツール仕様 (TS parity — description まで同一)
pub fn build_memory_tool_specs() -> Vec<OpenaiFunctionTool> {
    vec![OpenaiFunctionTool {
        r#type: "function".to_string(),
        function: crate::aichat::types::OpenaiFunctionToolDef {
            name: MEMORY_TOOL_SEARCH.to_string(),
            description: Some(
                "masterが明示的に依頼したときだけ、指定ユーザーの長期記憶を検索します。userは必須です。他ユーザーについて記憶から助言・紹介・確認を求められたときに使い、記憶が無い場合は公開情報ツールへ切り替えてください。private memoryも助言・励ましの材料に使えますが、公開返信では非公開の具体的な事実そのものや敏感な具体事情、逐語引用を伏せ、行動改善へ言い換えてください。"
                    .to_string(),
            ),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "user": {
                        "type": "string",
                        "description": "対象ユーザー。@name@host、@name、ユーザーIDのいずれか"
                    },
                    "query": {
                        "type": "string",
                        "description": "探したい話題や目的。省略時は対象ユーザーの重要な記憶を返す"
                    },
                    "limit": {
                        "type": "number",
                        "description": "取得件数（最大8）"
                    }
                },
                "required": ["user"]
            }),
        },
    }]
}

fn is_retrievable(entry: &MemoryEntry, now: i64) -> bool {
    entry.status == "active"
        && entry.superseded_by.is_none()
        && entry.expires_at.is_none_or(|e| e > now)
}

fn format_date_jst(timestamp: i64) -> String {
    let dt = chrono::DateTime::from_timestamp_millis(timestamp)
        .unwrap_or_default()
        .with_timezone(&chrono_tz::Asia::Tokyo);
    dt.format("%Y/%m/%d").to_string()
}

fn format_memory(entry: &MemoryEntry, now: i64) -> String {
    let age_days = ((now - entry.last_confirmed_at) / DAY_MS).max(0);
    [
        format!("- kind: {}", entry.kind),
        format!(
            "  visibility: {}",
            entry.visibility.as_deref().unwrap_or("private")
        ),
        format!("  importance: {}", entry.importance),
        format!("  confidence: {:.2}", entry.confidence),
        format!(
            "  last_confirmed: {} ({}日前)",
            format_date_jst(entry.last_confirmed_at),
            age_days
        ),
        format!("  content: {}", entry.content),
    ]
    .join("\n")
}

pub struct MemoryToolUserResolution {
    pub user_id: String,
    pub acct: Option<String>,
}

const MAX_RESULT_CHARS: usize = 6000;

/// memory_search ツールの実行 (TS executeMemoryToolCall parity)。
/// resolve_user / is_user_opted_out / on_private_memories_read は
/// 呼び出し側 (index) が注入する
pub async fn execute_memory_tool_call<F, R, O>(
    call: &OpenaiToolCall,
    store: &AichatMemoryStore,
    resolve_user: R,
    is_user_opted_out: O,
    on_private_memories_read: F,
    now: i64,
) -> String
where
    R: std::future::Future<Output = Option<MemoryToolUserResolution>>,
    O: std::future::Future<Output = bool>,
    F: FnOnce(Vec<String>),
{
    if call.function.name != MEMORY_TOOL_SEARCH {
        return format!("Error: unknown memory tool \"{}\".", call.function.name);
    }
    let args: serde_json::Value =
        match serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
            Ok(v) if v.is_object() => v,
            Ok(_) => {
                return format!(
                    "Error: {} arguments must be a JSON object.",
                    call.function.name
                )
            }
            Err(e) => {
                return format!(
                    "Error: {} arguments JSON parse failed: {}",
                    call.function.name, e
                )
            }
        };

    let user_reference = args
        .get("user")
        .and_then(|u| u.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let Some(user_reference) = user_reference else {
        return format!("Error: {MEMORY_TOOL_SEARCH} requires a non-empty \"user\" string.");
    };
    let query = args
        .get("query")
        .and_then(|q| q.as_str())
        .map_or_default(|s| s.trim().to_string());
    let limit = args
        .get("limit")
        .and_then(serde_json::Value::as_i64)
        .filter(|l| *l >= 1)
        .map_or(5, |l| l.min(MAX_RESULTS) as usize);

    let Some(resolved) = resolve_user.await else {
        return format!(
            "Error: ユーザー \"{user_reference}\" を解決できませんでした。ユーザー名/hostまたはユーザーIDを確認し、必要なら misskey_search_users や misskey_user_notes で公開情報を調べてください。"
        );
    };
    let opted_out = is_user_opted_out.await;
    if opted_out {
        return format!(
            "対象ユーザー {} は長期記憶の保存・参照または藍チャット応答を停止しています。memoryは使わず、公開情報だけを使うか、できない旨を簡潔に伝えてください。",
            resolved.acct.clone().unwrap_or_else(|| resolved.user_id.clone())
        );
    }

    let generic = generic_memory_query_tokens();
    let broad = broad_profile_query_tokens();
    let content_tokens: Vec<String> = tokenize_for_retrieval(&query)
        .into_iter()
        .filter(|t| !generic.contains(t.as_str()))
        .collect();
    let re_meta = regex::Regex::new(
        r"(?:メモリ|記憶)\s*(?:から|の中(?:から|に)?|を\s*(?:参照|見|検索|調べ|確認|思い出))",
    )
    .unwrap();
    let uses_memory_meta_reference = re_meta.is_match(&query);
    let has_specific_topic_token = content_tokens
        .iter()
        .any(|t| t != "メモリ" && t != "記憶" && !broad.contains(t.as_str()));
    let query_tokens: HashSet<String> = content_tokens
        .iter()
        .filter(|t| {
            (has_specific_topic_token && !uses_memory_meta_reference)
                || (t.as_str() != "メモリ" && t.as_str() != "記憶")
        })
        .cloned()
        .collect();
    let is_broad_profile_query =
        query_tokens.is_empty() || query_tokens.iter().all(|t| broad.contains(t.as_str()));

    let entries = store.get_entries().await;
    let mut filtered: Vec<MemoryEntry> = entries
        .iter()
        .filter(|entry| {
            entry.user_id.as_deref() == Some(resolved.user_id.as_str())
                && entry.scope != "bot"
                && is_retrievable(entry, now)
                && (is_broad_profile_query || has_query_relevance(entry, &query_tokens, now))
        })
        .cloned()
        .collect();
    filtered.sort_by(|a, b| {
        let diff = score_memory_for_query(b, &query_tokens, now)
            - score_memory_for_query(a, &query_tokens, now);
        if diff == 0.0 {
            b.last_confirmed_at.cmp(&a.last_confirmed_at)
        } else {
            // スコアが NaN になってもソートで panic させない。
            diff.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal)
        }
    });
    filtered.truncate(limit);

    let profile_summary = store.get_profile_summary(&resolved.user_id).await;
    let mut private_contents: Vec<String> = filtered
        .iter()
        .filter(|e| e.visibility.as_deref().unwrap_or("private") == "private")
        .map(|e| e.content.clone())
        .collect();
    if let Some(summary) = &profile_summary {
        if !summary.content.is_empty() {
            private_contents.push(summary.content.clone());
        }
    }
    if !private_contents.is_empty() {
        on_private_memories_read(private_contents);
    }

    let mut sections = vec![
        format!(
            "target_user: {}",
            resolved
                .acct
                .clone()
                .unwrap_or_else(|| "(acct不明)".to_string())
        ),
        format!("target_user_id: {}", resolved.user_id),
        format!("memory_count: {}", filtered.len()),
    ];
    if let Some(summary) = &profile_summary {
        if !summary.content.is_empty() {
            sections.push(format!("profile_summary: {}", summary.content));
        }
    }
    for entry in &filtered {
        sections.push(format_memory(entry, now));
    }
    if filtered.is_empty() && profile_summary.is_none() {
        sections.push(
            "該当する長期記憶はありません。公開情報ツールで調べるか、無い旨を伝えてください。"
                .to_string(),
        );
    }
    // 出力は上限文字数で切り詰める (TS parity)
    let joined = sections.join("\n\n");
    if joined.chars().count() > MAX_RESULT_CHARS {
        format!(
            "{}…(truncated)",
            crate::util::truncate_chars(&joined, MAX_RESULT_CHARS)
        )
    } else {
        joined
    }
}
