//! aichat モジュール。TS 版 `src/modules/aichat/` (12.9k行) の移植。
//! LLM エージェント基盤: OpenAI 互換クライアント・ツール呼び出し・
//! 長期記憶・自律行動 (wander/auto-note)・会話パイプライン。

pub mod affinity_store;
pub mod auto_note;
pub mod autonomous_bus;
pub mod autonomous_posts;
pub mod chat_handler;
pub mod constants;
pub mod conversation_horizon;
pub mod emoji_catalog;
pub mod engagement;
pub mod guardrails;
pub mod history_repository;
pub mod interaction_auditor;
pub mod json_file_store;
pub mod keyword_composition;
pub mod llm_usage_guard;
pub mod mcp_tools;
pub mod media;
pub mod memory;
pub mod misskey_tools;
pub mod note_context;
pub mod openai_settings;
pub mod operational_log;
pub mod playbook;
pub mod presence_signaler;
pub mod prompt_builder;
pub mod prompt_templates;
pub mod providers;
pub mod reaction_followup;
pub mod session_lifecycle;
pub mod step2_audit;
pub mod structured_llm;
pub mod tool_call_parser;
pub mod tool_context;
pub mod tools;
pub mod turn_controller;
pub mod types;
pub mod url_context;
pub mod wander;
pub mod wander_scheduler;
pub mod wander_store;
pub mod web;

pub mod module;
