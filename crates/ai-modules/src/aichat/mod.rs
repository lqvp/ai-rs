//! aichat モジュール。TS 版 `src/modules/aichat/` (12.9k行) の移植。
//! LLM エージェント基盤: OpenAI 互換クライアント・ツール呼び出し・
//! 長期記憶・自律行動 (wander/auto-note)・会話パイプライン。

pub mod affinity_store;
pub mod auto_note;
pub mod autonomous_bus;
pub mod autonomous_posts;
pub mod behavior_calibration;
pub mod bookmark_curation;
pub mod chat_handler;
pub mod chat_turn;
pub mod constants;
pub mod conversation_horizon;
pub mod emoji_catalog;
pub mod engagement;
pub mod guardrails;
pub mod history_repository;
pub mod inquiry_project;
pub mod interaction_auditor;
pub mod json_file_store;
pub mod keyword_composition;
pub mod llm_usage_guard;
pub mod mcp_tools;
pub mod media;
pub mod memory;
pub mod memory_consolidation;
pub mod misskey_tools;
pub mod note_context;
pub mod openai_settings;
pub mod operational_log;
pub mod ops_digest;
pub mod playbook;
pub mod presence_signaler;
pub mod profile_mood;
pub mod prompt_builder;
pub mod prompt_templates;
pub mod providers;
pub mod reaction_followup;
pub mod reaction_handler;
pub mod reaction_policy;
pub mod self_improvement;
pub mod self_thread;
pub mod session_lifecycle;
pub mod social_ack;
pub mod step2_audit;
pub mod structured_llm;
pub mod subagent;
pub mod tl_atmosphere;
pub mod tool_call_parser;
pub mod tool_context;
pub mod tool_gap_rfc;
pub mod tool_policy;
pub mod tools;
pub mod turn_controller;
pub mod types;
pub mod url_context;
pub mod wander;
pub mod wander_scheduler;
pub mod wander_store;
pub mod wander_tick;
pub mod web;

pub mod module;

/// aichat モジュールが実際にインストールされる条件 (有効かつ LLM 接続設定がある)。
/// emoji-react など他モジュールが「aichat が動いているか」を判定するときに使う。
pub fn aichat_install_enabled(config: &ai_config::Config) -> bool {
    let enabled = config
        .aichat
        .as_ref()
        .and_then(|s| s.enabled)
        .unwrap_or(true);
    if !enabled {
        return false;
    }
    let api_key = config
        .llm_openai()
        .and_then(|s| s.api_key.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let base_url = config
        .llm_openai()
        .and_then(|s| s.base_url.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    api_key.is_some() || base_url.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"
[server]
host = "https://example.com"
[bot]
token = "tok"
"#;

    #[test]
    fn aichat_install_requires_enabled_and_llm() {
        let no_llm = ai_config::load_str(BASE).expect("parse");
        assert!(!aichat_install_enabled(&no_llm));

        let with_llm = ai_config::load_str(&format!(
            "{BASE}\n[llm.openai]\nbaseUrl = \"https://llm.example.com\"\n"
        ))
        .expect("parse");
        assert!(aichat_install_enabled(&with_llm));

        let disabled = ai_config::load_str(&format!(
            "{BASE}\n[aichat]\nenabled = false\n[llm.openai]\nbaseUrl = \"https://llm.example.com\"\n"
        ))
        .expect("parse");
        assert!(!aichat_install_enabled(&disabled));
    }
}
