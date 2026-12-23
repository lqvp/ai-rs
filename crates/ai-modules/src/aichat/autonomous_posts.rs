//! auto-note / keyword-composition のオーケストレーション
//! (TS index.ts の autoNote/keywordComposition タイパー配線 parity)。

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use ai_core::ModuleContext;

use super::guardrails::provenance_gate::{AutonomyActionDecision, AutonomySafetyController};
use super::llm_usage_guard::LlmUsageGuard;
use super::providers::openai::{gen_text_by_openai_detailed, OpenaiProviderContext};
use super::types::AiChat;

pub(super) fn resolve_llm(config: &ai_config::Config) -> (String, String) {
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

/// シンプルな1回生成 (ツールなし)。TS genText parity
pub(super) async fn gen_simple_text(
    ctx: &ModuleContext,
    guard: &Arc<LlmUsageGuard>,
    ai_chat: &AiChat,
) -> Option<String> {
    let integrations =
        super::tools::IntegrationConfig::from_llm_section(ctx.runtime.config.llm.as_ref());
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
        external_content_seen: Arc::new(AtomicBool::new(false)),
        misskey_api: None,
    };
    let sink = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let result =
        gen_text_by_openai_detailed(ctx, ai_chat, &[], &provider_ctx, None, None, None, &sink)
            .await;
    if result.error || result.text.trim().is_empty() {
        return None;
    }
    Some(result.text)
}

/// レガシー自動ノート投稿 (TS postAutoNote parity)
pub async fn run_auto_note(
    ctx: &ModuleContext,
    guard: &Arc<LlmUsageGuard>,
    safety_controller: &Arc<AutonomySafetyController>,
    bookmark_store: Option<super::bookmark_curation::BookmarkCurationStore>,
) {
    let config = &ctx.runtime.config;
    let gate_config = super::auto_note::AutoNoteConfig {
        enabled: config
            .aichat_auto_note()
            .and_then(|s| s.enabled)
            .unwrap_or(false),
        disable_night_posting: config
            .aichat_auto_note()
            .and_then(|s| s.disable_night_posting)
            .unwrap_or(false),
        night_start: config
            .aichat_auto_note()
            .and_then(|s| s.night_hours.as_ref())
            .and_then(|s| s.start)
            .unwrap_or(23),
        night_end: config
            .aichat_auto_note()
            .and_then(|s| s.night_hours.as_ref())
            .and_then(|s| s.end)
            .unwrap_or(5),
        probability: config.aichat_auto_note().and_then(|s| s.probability),
        prompt: config
            .aichat_auto_note()
            .and_then(|s| s.prompt.as_deref())
            .map(std::string::ToString::to_string),
    };
    let (api_url, api_key) = resolve_llm(config);
    let requires_key = api_url.starts_with("https://api.openai.com");
    let mut prompt = match super::auto_note::evaluate_auto_note_gate(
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

    if !guardrail_allows(safety_controller, "autoNote", ctx) {
        return;
    }

    // ブックマーク熟成で得た隔離シードがあれば、次の独り言の材料として1件だけ使う。
    if let Some(store) = bookmark_store {
        if config
            .aichat_bookmark_curation()
            .and_then(|c| c.enabled)
            .unwrap_or(false)
        {
            let ttl_days = config
                .aichat_bookmark_curation()
                .and_then(|c| c.ttl_days)
                .unwrap_or(14);
            if let Some(seed) = store
                .take_unused_seed(chrono::Utc::now().timestamp_millis(), ttl_days)
                .await
            {
                prompt.push_str("\n\n[最近の気づきメモ]\n");
                prompt.push_str(&seed.draft_thought);
            }
        }
    }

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
    safety_controller: &Arc<AutonomySafetyController>,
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

    if !guardrail_allows(safety_controller, "keywordComposition", ctx) {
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

fn guardrail_allows(
    safety_controller: &Arc<AutonomySafetyController>,
    feature: &str,
    ctx: &ModuleContext,
) -> bool {
    let config = super::module::build_guardrail_config(&ctx.runtime.config);
    match safety_controller.check_autonomous_action(feature, None, true, &config) {
        AutonomyActionDecision::Allowed { dry_run: false } => true,
        AutonomyActionDecision::Allowed { dry_run: true } => {
            tracing::info!(feature, "autonomous action skipped: dry-run");
            false
        }
        AutonomyActionDecision::Blocked(reason) => {
            tracing::debug!(feature, reason, "autonomous action skipped by guardrail");
            false
        }
    }
}
