//! tools.ts の移植。LLM ツールの spec 構築と実行ディスパッチ。
//! config の integrations セクションは `llm.exa` / `llm.kagi` の型付き
//! セクションから読む (TS config.integrations.exa/kagi parity)。

use super::constants::{
    EXA_TOOL_READ, EXA_TOOL_SEARCH, KAGI_TOOL_FASTGPT, KAGI_TOOL_READ, KAGI_TOOL_SEARCH,
    KAGI_TOOL_SUMMARIZE, WEB_SOURCE_READ,
};
use super::memory::memory_tools::{build_memory_tool_specs, MEMORY_TOOL_SEARCH};
use super::misskey_tools::{
    build_misskey_tool_specs, MISSKEY_TOOL_CREATE_REACTION, MISSKEY_TOOL_SEARCH_NOTES,
    MISSKEY_TOOL_SEARCH_USERS, MISSKEY_TOOL_SHOW_NOTE, MISSKEY_TOOL_USER_NOTES,
};
use super::tool_context::WebToolContext;
use super::types::{OpenaiFunctionTool, OpenaiFunctionToolDef};
use super::web::exa::{exa_contents, exa_search};
use super::web::kagi::{
    kagi_extract, kagi_fastgpt, kagi_search, kagi_summarize, KagiExtractOptions, KagiSearchOptions,
};

pub const MAX_OPENAI_TOOLS: usize = 128;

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

pub struct IntegrationConfig {
    pub exa_enabled: bool,
    pub exa_api_key: Option<String>,
    pub exa_search_enabled: bool,
    pub exa_read_enabled: bool,
    pub exa_search_max_results: Option<usize>,
    pub exa_read_max_characters: Option<usize>,
    pub kagi_enabled: bool,
    pub kagi_api_key: Option<String>,
    pub kagi_search_enabled: bool,
    pub kagi_read_enabled: bool,
    pub kagi_fastgpt_enabled: bool,
    pub kagi_summarizer_enabled: bool,
    pub kagi_fastgpt_cache: bool,
    pub kagi_search_max_results: Option<usize>,
    pub kagi_search_workflow: Option<String>,
    pub kagi_search_extract_count: Option<usize>,
    pub kagi_search_extract_max_characters: Option<usize>,
    pub kagi_search_timeout_seconds: Option<u64>,
    pub kagi_search_extract_timeout_seconds: Option<u64>,
    pub kagi_read_max_characters: Option<usize>,
    pub kagi_read_max_total_characters: Option<usize>,
    pub kagi_read_timeout_seconds: Option<u64>,
}

impl IntegrationConfig {
    /// 型付き `llm.exa` / `llm.kagi` セクションから構築する
    /// (TS parity — enabled 既定値の扱いまで同一)
    pub fn from_llm_section(section: Option<&ai_config::LlmSection>) -> Self {
        let exa = section.and_then(|s| s.exa.as_ref());
        let kagi = section.and_then(|s| s.kagi.as_ref());
        let exa_search = exa.and_then(|e| e.search.as_ref());
        let exa_read = exa.and_then(|e| e.read.as_ref());
        let kagi_search = kagi.and_then(|k| k.search.as_ref());
        let kagi_read = kagi.and_then(|k| k.read.as_ref());
        let kagi_fastgpt = kagi.and_then(|k| k.fastgpt.as_ref());
        let kagi_summarizer = kagi.and_then(|k| k.summarizer.as_ref());
        Self {
            exa_enabled: exa.and_then(|e| e.enabled).unwrap_or(false),
            exa_api_key: exa.and_then(|e| e.api_key.clone()),
            exa_search_enabled: exa_search.and_then(|s| s.enabled).unwrap_or(true),
            exa_read_enabled: exa_read.and_then(|r| r.enabled).unwrap_or(true),
            exa_search_max_results: exa_search.and_then(|s| s.max_results),
            exa_read_max_characters: exa_read.and_then(|r| r.max_characters),
            kagi_enabled: kagi.and_then(|k| k.enabled).unwrap_or(false),
            kagi_api_key: kagi.and_then(|k| k.api_key.clone()),
            kagi_search_enabled: kagi_search.and_then(|s| s.enabled).unwrap_or(true),
            kagi_read_enabled: kagi_read.and_then(|r| r.enabled).unwrap_or(true),
            kagi_fastgpt_enabled: kagi_fastgpt.and_then(|f| f.enabled).unwrap_or(false),
            kagi_summarizer_enabled: kagi_summarizer.and_then(|s| s.enabled).unwrap_or(false),
            kagi_fastgpt_cache: kagi_fastgpt.and_then(|f| f.cache).unwrap_or(true),
            kagi_search_max_results: kagi_search.and_then(|s| s.max_results),
            kagi_search_workflow: kagi_search
                .and_then(|s| s.workflow)
                .map(|w| w.as_str().to_string()),
            kagi_search_extract_count: kagi_search.and_then(|s| s.extract_count),
            kagi_search_extract_max_characters: kagi_search.and_then(|s| s.extract_max_characters),
            kagi_search_timeout_seconds: kagi_search.and_then(|s| s.timeout_seconds),
            kagi_search_extract_timeout_seconds: kagi_search
                .and_then(|s| s.extract_timeout_seconds),
            kagi_read_max_characters: kagi_read.and_then(|r| r.max_characters),
            kagi_read_max_total_characters: kagi_read.and_then(|r| r.max_total_characters),
            kagi_read_timeout_seconds: kagi_read.and_then(|r| r.timeout_seconds),
        }
    }
}

/// kagi_search のオプションを config とツール引数から組み立てる。
/// `extractCount` 引数があれば config の extractCount を上書きする。
fn kagi_search_options(
    integrations: &IntegrationConfig,
    args: &serde_json::Value,
) -> KagiSearchOptions {
    KagiSearchOptions {
        api_key: integrations.kagi_api_key.clone(),
        max_results: integrations.kagi_search_max_results,
        workflow: integrations.kagi_search_workflow.clone(),
        lens_id: None,
        region: None,
        safe_search: None,
        extract_count: args
            .get("extractCount")
            .and_then(serde_json::Value::as_u64)
            .map(|c| c as usize)
            .or(integrations.kagi_search_extract_count),
        extract_max_characters: integrations.kagi_search_extract_max_characters,
        timeout_seconds: integrations.kagi_search_timeout_seconds,
        extract_timeout_seconds: integrations.kagi_search_extract_timeout_seconds,
    }
}

pub struct OpenaiToolRuntime {
    pub tools: Vec<OpenaiFunctionTool>,
    pub has_any_tool: bool,
    /// ツール実行ラウンドの上限。`None` は無制限。
    pub max_rounds: Option<usize>,
}

pub struct BuildToolsOptions {
    pub allow_web_tools: bool,
    pub allow_misskey_tools: bool,
    pub allow_reaction: bool,
    pub max_rounds: Option<usize>,
    pub include_memory_tools: bool,
    pub extra_tools: Vec<OpenaiFunctionTool>,
}

/// ツール spec の構築 (TS buildOpenaiTools parity — config による gating まで同一)
pub fn build_openai_tools(
    integrations: &IntegrationConfig,
    options: &BuildToolsOptions,
) -> OpenaiToolRuntime {
    let include_exa_search = options.allow_web_tools
        && integrations.exa_enabled
        && integrations.exa_search_enabled
        && integrations.exa_api_key.is_some();
    let include_exa_read = options.allow_web_tools
        && integrations.exa_enabled
        && integrations.exa_read_enabled
        && integrations.exa_api_key.is_some();
    let include_kagi_search = options.allow_web_tools
        && integrations.kagi_enabled
        && integrations.kagi_search_enabled
        && integrations.kagi_api_key.is_some();
    let include_kagi_read = options.allow_web_tools
        && integrations.kagi_enabled
        && integrations.kagi_read_enabled
        && integrations.kagi_api_key.is_some();
    let include_kagi_fastgpt = options.allow_web_tools
        && integrations.kagi_enabled
        && integrations.kagi_fastgpt_enabled
        && integrations.kagi_api_key.is_some();
    let include_kagi_summarize = options.allow_web_tools
        && integrations.kagi_enabled
        && integrations.kagi_summarizer_enabled
        && integrations.kagi_api_key.is_some();

    let mut tools: Vec<OpenaiFunctionTool> = Vec::new();

    if include_exa_search {
        tools.push(object_tool(
            EXA_TOOL_SEARCH,
            "Exa でWeb検索を行い、上位の結果（タイトル/URL/ハイライト本文）を取得します。最新の話題や外部情報を参照したいときに使ってください。",
            serde_json::json!({
                "query": { "type": "string", "description": "検索クエリ（自然文）" },
            }),
            vec!["query"],
        ));
    }
    if include_exa_read {
        tools.push(object_tool(
            EXA_TOOL_READ,
            "Exa で指定URLの本文を取得します。検索結果やユーザー提示のURLの内容を確認したいときに使ってください。",
            serde_json::json!({
                "url": { "type": "string", "description": "取得対象のURL" },
            }),
            vec!["url"],
        ));
    }
    if include_kagi_search {
        tools.push(object_tool(
            KAGI_TOOL_SEARCH,
            "Kagi でWeb検索を行い、上位の結果（タイトル/URL/スニペット）を取得します。extractCount で上位結果の本文統合抽出もできます。",
            serde_json::json!({
                "query": { "type": "string", "description": "検索クエリ" },
                "extractCount": { "type": "number", "description": "上位何件の本文を統合抽出するか（0-5）" },
            }),
            vec!["query"],
        ));
    }
    if include_kagi_read {
        tools.push(object_tool(
            KAGI_TOOL_READ,
            "Kagi Extract で指定URLの本文/markdownを取得します。YouTube の transcript 取得にも使えます。複数URLは urls にまとめてください。",
            serde_json::json!({
                "url": { "type": "string", "description": "取得対象のURL" },
                "urls": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "複数取得する場合のURL一覧",
                },
            }),
            vec![],
        ));
    }
    if include_kagi_fastgpt {
        tools.push(object_tool(
            KAGI_TOOL_FASTGPT,
            "Kagi FastGPT で検索込みの即答を取得します。手早い事実確認に使ってください。",
            serde_json::json!({
                "query": { "type": "string", "description": "質問" },
            }),
            vec!["query"],
        ));
    }
    if include_kagi_summarize {
        tools.push(object_tool(
            KAGI_TOOL_SUMMARIZE,
            "Kagi Summarizer で指定URLの要約を取得します。",
            serde_json::json!({
                "url": { "type": "string", "description": "要約対象のURL" },
            }),
            vec!["url"],
        ));
    }

    // web_source_read は web ツールが1つでもあれば追加 (TS parity)
    let has_any_web_tool =
        include_exa_search || include_exa_read || include_kagi_search || include_kagi_read;
    if has_any_web_tool {
        tools.push(object_tool(
            WEB_SOURCE_READ,
            "この調査セッションで既に取得した本文キャッシュ(sourceId)の続きや特定箇所を読みます。全文を順に読まず、必要な語句(query)や範囲(offset)だけを指定してください。",
            serde_json::json!({
                "sourceId": { "type": "string", "description": "cache 済みソースID (S1 など)" },
                "offset": { "type": "number", "description": "読み始める文字位置" },
                "maxCharacters": { "type": "number", "description": "最大文字数（既定4000、上限8000）" },
                "query": { "type": "string", "description": "この語句の周辺を読む" },
            }),
            vec!["sourceId"],
        ));
    }

    if options.allow_misskey_tools {
        tools.extend(build_misskey_tool_specs(options.allow_reaction));
    }
    if options.include_memory_tools {
        tools.extend(build_memory_tool_specs());
    }
    tools.extend(options.extra_tools.clone());

    tools.truncate(MAX_OPENAI_TOOLS);
    let has_any_tool = !tools.is_empty();
    OpenaiToolRuntime {
        tools,
        has_any_tool,
        // 0 は「無制限」の意味。未設定は従来の既定 5 ラウンド
        max_rounds: match options.max_rounds {
            Some(0) => None,
            Some(n) => Some(n),
            None => Some(5),
        },
    }
}

fn parse_object_arguments(arguments: &str, tool_name: &str) -> Result<serde_json::Value, String> {
    match serde_json::from_str::<serde_json::Value>(arguments) {
        Ok(v) if v.is_object() => Ok(v),
        Ok(_) => Err(format!(
            "Error: {tool_name} arguments must be a JSON object."
        )),
        Err(e) => Err(format!(
            "Error: {tool_name} arguments JSON parse failed: {e}"
        )),
    }
}

/// web ツール呼び出しの実行 (TS executeToolCall の web 部分 parity)。
/// misskey/memory/module/mcp のツールは呼び出し側で先にディスパッチする
pub async fn execute_web_tool_call(
    name: &str,
    arguments: &str,
    integrations: &IntegrationConfig,
    web_context: Option<&WebToolContext>,
) -> String {
    let args = match parse_object_arguments(arguments, name) {
        Ok(a) => a,
        Err(e) => return e,
    };

    match name {
        EXA_TOOL_SEARCH => {
            let query = args
                .get("query")
                .and_then(|q| q.as_str())
                .unwrap_or("")
                .trim();
            if query.is_empty() {
                return "Error: exa_search requires a non-empty \"query\" string.".to_string();
            }
            if integrations.exa_api_key.is_none() {
                return "Error: exa apiKey is not configured (set [llm.exa].apiKey).".to_string();
            }
            exa_search(
                query,
                &integrations.exa_api_key,
                integrations.exa_search_max_results,
            )
            .await
        }
        EXA_TOOL_READ => {
            let url = args
                .get("url")
                .and_then(|u| u.as_str())
                .unwrap_or("")
                .trim();
            if url.is_empty() {
                return "Error: exa_read requires a non-empty \"url\" string.".to_string();
            }
            if integrations.exa_api_key.is_none() {
                return "Error: exa apiKey is not configured (set [llm.exa].apiKey).".to_string();
            }
            // webContext 利用時は全文キャッシュのため大きく取る (TS parity — 100_000)
            let max_chars = if web_context.is_some() {
                Some(100_000)
            } else {
                integrations.exa_read_max_characters
            };
            exa_contents(url, &integrations.exa_api_key, max_chars).await
        }
        KAGI_TOOL_SEARCH => {
            let query = args
                .get("query")
                .and_then(|q| q.as_str())
                .unwrap_or("")
                .trim();
            if query.is_empty() {
                return "Error: kagi_search requires a non-empty \"query\" string.".to_string();
            }
            if integrations.kagi_api_key.is_none() {
                return "Error: kagi apiKey is not configured (set [llm.kagi].apiKey).".to_string();
            }
            kagi_search(query, &kagi_search_options(integrations, &args)).await
        }
        KAGI_TOOL_READ => {
            let mut urls: Vec<String> = Vec::new();
            if let Some(url) = args.get("url").and_then(|u| u.as_str()) {
                urls.push(url.to_string());
            }
            if let Some(arr) = args.get("urls").and_then(|u| u.as_array()) {
                for u in arr {
                    if let Some(url) = u.as_str() {
                        urls.push(url.to_string());
                    }
                }
            }
            if urls.iter().all(|u| u.trim().is_empty()) {
                return "Error: kagi_read requires a non-empty \"url\" string or \"urls\" array."
                    .to_string();
            }
            if integrations.kagi_api_key.is_none() {
                return "Error: kagi apiKey is not configured (set [llm.kagi].apiKey).".to_string();
            }
            if !integrations.kagi_read_enabled {
                return "Error: kagi read is disabled by configuration.".to_string();
            }
            let has_wc = web_context.is_some();
            kagi_extract(
                &urls,
                &KagiExtractOptions {
                    api_key: integrations.kagi_api_key.clone(),
                    max_characters: if has_wc {
                        Some(100_000)
                    } else {
                        integrations.kagi_read_max_characters
                    },
                    max_total_characters: if has_wc {
                        Some(100_000)
                    } else {
                        integrations.kagi_read_max_total_characters
                    },
                    timeout_seconds: integrations.kagi_read_timeout_seconds,
                },
            )
            .await
        }
        WEB_SOURCE_READ => {
            let Some(wc) = web_context else {
                return "Error: web_source_read is not available in this context.".to_string();
            };
            wc.read_source(&args)
        }
        KAGI_TOOL_FASTGPT => {
            let query = args
                .get("query")
                .and_then(|q| q.as_str())
                .unwrap_or("")
                .trim();
            if query.is_empty() {
                return "Error: kagi_fastgpt requires a non-empty \"query\" string.".to_string();
            }
            if !integrations.kagi_fastgpt_enabled {
                return "Error: kagi fastgpt is disabled by configuration.".to_string();
            }
            kagi_fastgpt(
                query,
                &integrations.kagi_api_key,
                integrations.kagi_fastgpt_cache,
            )
            .await
        }
        KAGI_TOOL_SUMMARIZE => {
            let url = args
                .get("url")
                .and_then(|u| u.as_str())
                .unwrap_or("")
                .trim();
            if url.is_empty() {
                return "Error: kagi_summarize requires a non-empty \"url\" string.".to_string();
            }
            if !integrations.kagi_summarizer_enabled {
                return "Error: kagi summarizer is disabled by configuration.".to_string();
            }
            kagi_summarize(url, &integrations.kagi_api_key).await
        }
        _ => format!("Error: unknown tool \"{name}\"."),
    }
}

/// misskey ツール名の判定 (TS parity)
pub fn is_misskey_tool(name: &str) -> bool {
    [
        MISSKEY_TOOL_SEARCH_NOTES,
        MISSKEY_TOOL_SHOW_NOTE,
        MISSKEY_TOOL_SEARCH_USERS,
        MISSKEY_TOOL_USER_NOTES,
        MISSKEY_TOOL_CREATE_REACTION,
    ]
    .contains(&name)
}

pub fn is_memory_tool(name: &str) -> bool {
    name == MEMORY_TOOL_SEARCH
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_integrations() -> IntegrationConfig {
        IntegrationConfig {
            exa_enabled: false,
            exa_api_key: None,
            exa_search_enabled: true,
            exa_read_enabled: true,
            exa_search_max_results: None,
            exa_read_max_characters: None,
            kagi_enabled: true,
            kagi_api_key: Some("kagi-key".to_string()),
            kagi_search_enabled: true,
            kagi_read_enabled: true,
            kagi_fastgpt_enabled: false,
            kagi_summarizer_enabled: false,
            kagi_fastgpt_cache: true,
            kagi_search_max_results: Some(10),
            kagi_search_workflow: Some("search".to_string()),
            kagi_search_extract_count: Some(3),
            kagi_search_extract_max_characters: Some(4000),
            kagi_search_timeout_seconds: Some(4),
            kagi_search_extract_timeout_seconds: Some(4),
            kagi_read_max_characters: None,
            kagi_read_max_total_characters: None,
            kagi_read_timeout_seconds: None,
        }
    }

    #[test]
    fn kagi_search_options_use_config_and_arg_override() {
        let integrations = test_integrations();
        let options = kagi_search_options(&integrations, &serde_json::json!({"query": "x"}));
        assert_eq!(options.workflow.as_deref(), Some("search"));
        assert_eq!(options.extract_count, Some(3));
        assert_eq!(options.extract_max_characters, Some(4000));
        assert_eq!(options.timeout_seconds, Some(4));
        assert_eq!(options.extract_timeout_seconds, Some(4));

        let options = kagi_search_options(
            &integrations,
            &serde_json::json!({"query": "x", "extractCount": 5}),
        );
        assert_eq!(options.extract_count, Some(5));
    }
}
