//! auto-note / keyword-composition のオーケストレーション
//! (TS index.ts の autoNote/keywordComposition タイパー配線 parity)。

use std::sync::Arc;

use ai_core::ModuleContext;

use super::llm_usage_guard::LlmUsageGuard;
use super::providers::openai::{gen_text_by_openai_detailed, OpenaiProviderContext};
use super::types::AiChat;

fn cfg_path<'a>(config: &'a ai_config::Config, path: &str) -> Option<&'a toml::Value> {
    let parts: Vec<&str> = path.split('.').collect();
    let mut current: Option<&toml::Value> = None;
    for (i, part) in parts.iter().enumerate() {
        current = match i {
            0 => match *part {
                "llm" => config.llm.as_ref(),
                "aichat" => config.aichat.as_ref(),
                _ => None,
            },
            _ => current?.get(*part),
        };
    }
    current
}

fn cfg_bool(config: &ai_config::Config, path: &str, default: bool) -> bool {
    cfg_path(config, path)
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

fn resolve_llm(config: &ai_config::Config) -> (String, String) {
    let api_url = cfg_path(config, "llm.openai.baseUrl")
        .and_then(|v| v.as_str())
        .unwrap_or("https://api.openai.com")
        .to_string();
    let api_key = cfg_path(config, "llm.openai.apiKey")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    (api_url, api_key)
}

/// シンプルな1回生成 (ツールなし)。TS genText parity
async fn gen_simple_text(
    ctx: &ModuleContext,
    guard: &Arc<LlmUsageGuard>,
    ai_chat: &AiChat,
) -> Option<String> {
    let integrations = super::tools::IntegrationConfig::from_toml(ctx.runtime.config.llm.as_ref());
    let provider_ctx = OpenaiProviderContext {
        capability_specs: Vec::new(),
        capability_names: std::collections::HashSet::new(),
        integrations: &integrations,
        guard: guard.clone(),
        is_master: false,
        is_verified_master_user_id: false,
        user_id: None,
        is_chat: false,
        note_id: None,
        reply_id: None,
        quote_id: None,
        allow_web_tools: false,
        max_rounds: Some(1),
        integrations_allow_misskey_tools: false,
        misskey_allow_reaction: false,
        include_memory_tools: false,
        mcp_runtime: None,
        extra_system_sections: Vec::new(),
        misskey_api: None,
    };
    let sink = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let result =
        gen_text_by_openai_detailed(ctx, ai_chat, &[], &provider_ctx, None, None, None, &sink)
            .await;
    if result.error || result.text.trim().is_empty() {
        return None;
    }
    Some(result.text)
}

/// レガシー自動ノート投稿 (TS postAutoNote parity)
pub async fn run_auto_note(ctx: &ModuleContext, guard: &Arc<LlmUsageGuard>) {
    let config = &ctx.runtime.config;
    let gate_config = super::auto_note::AutoNoteConfig {
        enabled: cfg_bool(config, "aichat.autoNote.enabled", false),
        disable_night_posting: cfg_bool(config, "aichat.autoNote.disableNightPosting", false),
        night_start: cfg_path(config, "aichat.autoNote.nightHours.start")
            .and_then(|v| v.as_integer())
            .unwrap_or(23),
        night_end: cfg_path(config, "aichat.autoNote.nightHours.end")
            .and_then(|v| v.as_integer())
            .unwrap_or(5),
        probability: cfg_path(config, "aichat.autoNote.probability").and_then(|v| v.as_float()),
        prompt: cfg_path(config, "aichat.autoNote.prompt")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    };
    let (api_url, api_key) = resolve_llm(config);
    let requires_key = api_url.starts_with("https://api.openai.com");
    let prompt = match super::auto_note::evaluate_auto_note_gate(
        &gate_config,
        requires_key,
        !api_key.is_empty(),
    ) {
        Ok(p) => p,
        Err(reason) => {
            tracing::debug!(reason, "auto-note skipped by gate");
            return;
        }
    };

    let ai_chat = AiChat {
        question: String::new(),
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
        allow_web_tools: Some(false),
        allow_sentinels: Some(false),
        turn_notice: None,
    };
    let Some(text) = gen_simple_text(ctx, guard, &ai_chat).await else {
        tracing::info!("auto-note generation failed; skip posting");
        return;
    };
    let Some(validated) = super::auto_note::validate_auto_note_text(&text) else {
        tracing::info!("auto-note text invalid; skip posting");
        return;
    };
    if let Err(e) = ctx
        .runtime
        .api
        .create_note(ai_misskey::CreateNote {
            text: Some(validated),
            ..Default::default()
        })
        .await
    {
        tracing::warn!(error = %e, "auto-note post failed");
    }
}

/// 覚えた単語の作文ノート (TS maybePostKeywordComposition parity)。
/// 1日1回ランダム時刻。state はモジュール data に永続化
pub async fn run_keyword_composition(
    ctx: &ModuleContext,
    guard: &Arc<LlmUsageGuard>,
    playbook_text: String,
    template_loader: &super::prompt_templates::PromptTemplateLoader,
) {
    #[derive(serde::Serialize, serde::Deserialize, Default)]
    struct CompositionState {
        last_composition_date: Option<String>,
        last_composition_at: Option<i64>,
        scheduled_composition_at: Option<i64>,
    }

    let now = chrono::Utc::now().timestamp_millis();
    let random = rand::random::<f64>();

    // 状態の読み込みとタイミング判定を不可分に行う
    let decision = ctx
        .update_data::<CompositionState, _, _>(move |state| {
            let mut state = state.unwrap_or_default();
            let (decision, next_scheduled) =
                super::keyword_composition::evaluate_composition_timing(
                    now,
                    state.last_composition_date.as_deref(),
                    state.last_composition_at,
                    state.scheduled_composition_at,
                    random,
                );
            if let Some(s) = next_scheduled {
                state.scheduled_composition_at = Some(s);
            }
            if let super::keyword_composition::CompositionDecision::Post { .. } = decision {
                // 0個でも「その日の実行済み」として記録 (TS parity)
                state.last_composition_date = Some(super::keyword_composition::today_key());
                state.last_composition_at = Some(now);
            }
            (state, decision)
        })
        .await;

    let since_ms = match decision {
        Ok(super::keyword_composition::CompositionDecision::Post { since_ms, .. }) => since_ms,
        _ => return,
    };

    // keyword モジュールの学習済み単語を跨モジュールで読む
    // (TS の共有コレクション `_keyword_learnedKeywords` parity)
    let learned = ctx
        .runtime
        .store
        .get_module_data::<crate::keyword::LearnedKeywords>("keyword")
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let keywords: Vec<String> = learned
        .entries
        .iter()
        .filter(|(_, learned_at)| **learned_at >= since_ms)
        .map(|(kw, _)| kw.clone())
        .collect();
    if keywords.is_empty() {
        tracing::info!("no learned keywords; skip composition");
        return;
    }

    let (api_url, api_key) = resolve_llm(&ctx.runtime.config);
    let rendered = template_loader.render(
        "keyword-composition",
        &std::collections::HashMap::from([(
            "keywords".to_string(),
            keywords
                .iter()
                .map(|k| format!("「{k}」"))
                .collect::<Vec<_>>()
                .join("、"),
        )]),
    );
    let ai_chat = AiChat {
        question: rendered,
        prompt: String::new(),
        api: api_url,
        key: api_key,
        from_mention: false,
        friend_name: None,
        grounding: None,
        history: None,
        timeline_context: None,
        playbook_text: if playbook_text.is_empty() {
            None
        } else {
            Some(playbook_text)
        },
        affinity_context: None,
        memory_context: None,
        allow_web_tools: Some(false),
        allow_sentinels: Some(false),
        turn_notice: None,
    };
    let Some(text) = gen_simple_text(ctx, guard, &ai_chat).await else {
        tracing::info!("keyword composition generation failed; skip posting");
        return;
    };
    let Some(validated) = super::auto_note::validate_auto_note_text(&text) else {
        return;
    };
    if let Err(e) = ctx
        .runtime
        .api
        .create_note(ai_misskey::CreateNote {
            text: Some(validated),
            ..Default::default()
        })
        .await
    {
        tracing::warn!(error = %e, "keyword composition post failed");
    }
}
