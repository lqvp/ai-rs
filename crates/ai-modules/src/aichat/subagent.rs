//! バックグラウンドで動くサブエージェント。
//! 長い調査・計算・コード実行を別の LLM リクエストとして走らせ、
//! メインの会話には先に返事を返せるようにする。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ai_core::{Message, ModuleContext};
use tokio::sync::Mutex;

use super::module::AichatState;
use super::providers::openai::{gen_text_by_openai_detailed, OpenaiProviderContext};
use super::types::{AiChat, OpenaiFunctionTool, OpenaiFunctionToolDef};

pub const SUBAGENT_TOOL_START: &str = "subagent_start";

struct ActiveGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

fn try_acquire(counter: &Arc<AtomicUsize>, max: usize) -> Option<ActiveGuard> {
    loop {
        let current = counter.load(Ordering::SeqCst);
        if current >= max {
            return None;
        }
        if counter
            .compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return Some(ActiveGuard {
                counter: counter.clone(),
            });
        }
    }
}

pub fn tool_spec() -> OpenaiFunctionTool {
    OpenaiFunctionTool {
        r#type: "function".to_string(),
        function: OpenaiFunctionToolDef {
            name: SUBAGENT_TOOL_START.to_string(),
            description: Some(
                "時間のかかる調査・計算・コード実行をバックグラウンドのサブエージェントに依頼します。依頼したらすぐに「今、裏でやってるよー」のように短く返信し、結果は後から届くことを伝えてください。"
                    .to_string(),
            ),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description": "サブエージェントに任せる具体的な作業。目的と期待する出力を書く。"
                    },
                    "context": {
                        "type": "string",
                        "description": "作業に必要な補足情報（任意）。秘密情報は書かない。"
                    }
                },
                "required": ["task"]
            }),
        },
    }
}

fn resolve_llm(config: &ai_config::Config) -> (String, String) {
    let api_url = config
        .llm_openai()
        .and_then(|s| s.base_url.as_deref())
        .unwrap_or("https://api.openai.com")
        .to_string();
    let api_key = config
        .llm_openai()
        .and_then(|s| s.api_key.as_deref())
        .unwrap_or("")
        .to_string();
    (api_url, api_key)
}

pub async fn start_subagent(
    ctx: &ModuleContext,
    msg: &Message,
    arguments: &str,
    state_ref: &Arc<Mutex<Option<AichatState>>>,
    inherited_external_content: bool,
) -> String {
    let Some(cfg) = ctx.runtime.config.aichat_subagent() else {
        return "Error: subagent is not configured.".to_string();
    };
    if !cfg.enabled.unwrap_or(false) {
        return "Error: subagent is disabled.".to_string();
    }
    let args: serde_json::Value = match serde_json::from_str::<serde_json::Value>(arguments) {
        Ok(value) if value.is_object() => value,
        _ => return "Error: subagent_start requires a JSON object.".to_string(),
    };
    let task = args
        .get("task")
        .and_then(|v| v.as_str())
        .map_or("", str::trim);
    if task.is_empty() {
        return "Error: task must not be empty.".to_string();
    }
    if task.chars().count() > 4000 {
        return "Error: task is too long.".to_string();
    }
    let context = args
        .get("context")
        .and_then(|v| v.as_str())
        .map_or("", str::trim);
    let context: String = context.chars().take(4000).collect();

    let max_concurrent = cfg.max_concurrent.unwrap_or(2).max(1);
    let (llm_guard, mcp_manager, active_counter) = {
        let guard = state_ref.lock().await;
        let Some(state) = guard.as_ref() else {
            return "Error: aichat state is not ready.".to_string();
        };
        (
            state.llm_guard.clone(),
            state.mcp_manager.clone(),
            state.subagent_active.clone(),
        )
    };
    let Some(active_guard) = try_acquire(&active_counter, max_concurrent) else {
        return "Error: 現在実行中のサブエージェントが上限に達しています。少し待ってから再度依頼してください。"
            .to_string();
    };

    let timeout_seconds = cfg.timeout_seconds.unwrap_or(300).max(10);
    // 0 は無制限 (共通ツールビルダーで None に正規化)。未設定は従来の既定 6 ラウンド
    let max_rounds = cfg.max_rounds.unwrap_or(6);
    let ctx_for_task = ctx.clone();
    let msg_for_task = msg.clone();
    let task_for_task = task.to_string();
    let context_for_task = context;
    ctx.spawn(async move {
        let _active_guard = active_guard;
        let result = tokio::time::timeout(
            Duration::from_secs(timeout_seconds),
            run_subagent(
                &ctx_for_task,
                &msg_for_task,
                &task_for_task,
                &context_for_task,
                &llm_guard,
                &mcp_manager,
                max_rounds,
                inherited_external_content,
            ),
        )
        .await;
        let reply = match result {
            Ok(Some(text)) => text,
            Ok(None) => "ごめんなさい、裏でやってた作業がうまくいかなかったみたい…".to_string(),
            Err(_) => "ごめんなさい、裏でやってた作業が時間内に終わらなかったみたい…".to_string(),
        };
        if let Err(error) = crate::util::reply_note(&ctx_for_task, &msg_for_task, reply, None).await
        {
            tracing::warn!(error = %error, "failed to post subagent result");
        } else {
            tracing::info!(task = %task_for_task, "subagent task completed");
        }
    });

    "バックグラウンドタスクを開始しました。ユーザーには「今、裏で調べてるよー」のように短く返信し、結果は後から届くことを伝えてください。"
        .to_string()
}

#[allow(clippy::too_many_arguments)]
async fn run_subagent(
    ctx: &ModuleContext,
    msg: &Message,
    task: &str,
    context: &str,
    llm_guard: &Arc<super::llm_usage_guard::LlmUsageGuard>,
    mcp_manager: &Arc<super::mcp_tools::McpClientManager>,
    max_rounds: usize,
    inherited_external_content: bool,
) -> Option<String> {
    let config = &ctx.runtime.config;
    let external_content_seen = Arc::new(AtomicBool::new(inherited_external_content));
    let servers = config.aichat_tools().and_then(|s| s.mcp_servers.clone());
    let mcp_runtime = match servers {
        Some(map) if !map.is_empty() => {
            let policy = super::mcp_tools::McpToolRuntimePolicy {
                is_master: true,
                has_third_party_context: inherited_external_content,
            };
            let task_scheduler = Arc::new(super::mcp_task_poll::McpTaskScheduler::new(
                ctx.runtime.clone(),
                msg.user_id.clone(),
                msg.is_chat,
                msg.id.clone(),
                msg.visibility.clone(),
                msg.visible_user_ids.clone(),
            ));
            Some(Arc::new(
                super::mcp_tools::create_mcp_runtime(
                    &map,
                    &policy,
                    mcp_manager,
                    external_content_seen.clone(),
                    ctx.runtime.media_store.clone(),
                    Some(task_scheduler),
                )
                .await,
            ))
        }
        _ => None,
    };
    let integrations =
        super::tools::IntegrationConfig::from_llm_section(ctx.runtime.config.llm.as_ref());
    let (api_url, api_key) = resolve_llm(config);
    let web_enabled = config
        .aichat_chat()
        .and_then(|s| s.web_search)
        .unwrap_or(false);
    let prompt = format!(
        "あなたは Misskey bot「ツナ」の裏方サブエージェントです。次の依頼を調査・計算・整理し、依頼主に伝わる自然な日本語の結果だけを返してください。ツールの生 JSON・内部手順・エラー全文は書かず、秘密情報や他人の非公開情報は書きません。前置きは不要です。\n\n[依頼]\n{task}\n\n[参考情報]\n{context}"
    );
    let ai_chat = AiChat {
        question: task.to_string(),
        prompt,
        api: api_url,
        key: api_key,
        from_mention: false,
        friend_name: None,
        grounding: None,
        history: None,
        timeline_context: None,
        playbook_text: None,
        affinity_context: None,
        memory_context: None,
        allow_web_tools: Some(web_enabled),
        allow_sentinels: Some(false),
        turn_notice: None,
    };
    let provider_ctx = OpenaiProviderContext {
        capability_specs: Vec::new(),
        capability_names: std::collections::HashSet::new(),
        integrations: &integrations,
        guard: llm_guard.clone(),
        is_master: false,
        is_verified_master_user_id: false,
        user_id: Some(msg.user_id.clone()),
        is_chat: msg.is_chat,
        note_id: Some(msg.id.clone()),
        reply_id: msg.reply_id.clone(),
        quote_id: msg.quote_id.clone(),
        allow_web_tools: web_enabled,
        max_rounds: Some(max_rounds),
        integrations_allow_misskey_tools: false,
        misskey_allow_reaction: false,
        include_memory_tools: false,
        mcp_runtime,
        extra_system_sections: Vec::new(),
        external_content_seen,
        misskey_api: None,
    };
    let sink = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let result =
        gen_text_by_openai_detailed(ctx, &ai_chat, &[], &provider_ctx, None, None, None, &sink)
            .await;
    if result.error || result.text.trim().is_empty() {
        return None;
    }
    Some(result.text.trim().to_string())
}
