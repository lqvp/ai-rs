//! step2-audit.ts の移植。Step 2 (背景監査・リアクション決定) の実行と
//! LLM ツールによる既リアクション済みノートの重複防止を担う。

use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

use super::affinity_store::{AffinityStore, AffinityUserRef, InteractionParams};
use super::constants::FALLBACK_REACTION;
use super::emoji_catalog::EmojiCatalog;
use super::interaction_auditor::{audit_interaction, AuditInteractionParams};
use super::llm_usage_guard::LlmUsageGuard;
use super::presence_signaler::{FinalReactionReplacement, PresenceSignaler};
use super::prompt_templates::PromptTemplateLoader;
use ai_core::ModuleContext;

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

/// presence signaler 用の汎用 API 呼び出しクロージャを構築
pub fn build_presence_api_call(api: ai_misskey::ApiClient) -> super::presence_signaler::ApiCall {
    std::sync::Arc::new(move |endpoint: String, params: serde_json::Value| {
        let api = api.clone();
        Box::pin(async move {
            api.api::<serde_json::Value>(&endpoint, &params, true)
                .await
                .map_err(|e| e.to_string())
        })
    })
}

const TOOL_REACTED_TTL_MS: i64 = 3_600_000;
const RECENT_REACTIONS_MAX: usize = 8;
const PALETTE_MAX_COUNT: usize = 25;

/// Step2 監査の状態 (TS Step2AuditCoordinator parity)
pub struct Step2AuditCoordinator {
    tool_reacted_note_ids: Mutex<HashMap<String, i64>>,
    recent_reactions: Mutex<Vec<String>>,
}

impl Default for Step2AuditCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl Step2AuditCoordinator {
    pub fn new() -> Self {
        Self {
            tool_reacted_note_ids: Mutex::new(HashMap::new()),
            recent_reactions: Mutex::new(Vec::new()),
        }
    }

    /// ツール経由でリアクション済みのノートを記録 (TS markToolReacted parity)
    pub async fn mark_tool_reacted(&self, note_id: &str, now_ms: i64) {
        self.tool_reacted_note_ids
            .lock()
            .await
            .insert(note_id.to_string(), now_ms);
    }

    pub async fn is_tool_reacted(&self, note_id: &str) -> bool {
        self.tool_reacted_note_ids
            .lock()
            .await
            .contains_key(note_id)
    }

    /// TTL 切れのツールリアクション記録を掃除 (TS pruneToolReactedNoteIds parity)
    pub async fn prune_tool_reacted(&self, now_ms: i64) {
        self.tool_reacted_note_ids
            .lock()
            .await
            .retain(|_, ts| now_ms - *ts <= TOOL_REACTED_TTL_MS);
    }

    async fn remember_reaction(&self, reaction: &str) {
        let mut recent = self.recent_reactions.lock().await;
        recent.push(reaction.to_string());
        while recent.len() > RECENT_REACTIONS_MAX {
            recent.remove(0);
        }
    }

    /// 監査 + 好感度更新 + リアクション検証 (TS auditAndUpdateAffinity parity)
    #[allow(clippy::too_many_arguments)]
    pub async fn audit_and_update_affinity(
        &self,
        ctx: &ModuleContext,
        affinity_store: &Arc<AffinityStore>,
        emoji_catalog: &EmojiCatalog,
        prompt_loader: &PromptTemplateLoader,
        llm_guard: &Arc<LlmUsageGuard>,
        user: &AffinityUserRef,
        user_text: &str,
        is_master: bool,
        turn_seq: Option<i64>,
        initial_love_seed: Option<f64>,
        is_remote: bool,
        allow_reaction: bool,
    ) -> Option<String> {
        let entry = affinity_store
            .get_entry(user, is_master, initial_love_seed)
            .await;

        let palette = if allow_reaction {
            let recent = self.recent_reactions.lock().await.clone();
            emoji_catalog
                .select_palette(user_text, is_remote, &recent, PALETTE_MAX_COUNT)
                .await
        } else {
            Vec::new()
        };

        let loaded = prompt_loader.load("interaction-audit");
        let audit_system_prompt = if loaded.is_empty() {
            None
        } else {
            Some(loaded)
        };
        let audit = audit_interaction(
            ctx,
            llm_guard,
            &AuditInteractionParams {
                user_text: user_text.to_string(),
                current_note: entry.notes.clone(),
                current_score: entry.score,
                is_master,
                emoji_palette: palette,
                // memory の永続化は structured memory 側へ分離し、
                // affinity notes は legacy read-only (TS parity)
                allow_note_update: false,
                allow_reaction,
                system_prompt: audit_system_prompt,
            },
        )
        .await;

        let affinity_enabled = cfg_path(&ctx.runtime.config, "aichat.affinity.enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if affinity_enabled {
            let params = InteractionParams {
                user: user.clone(),
                is_master,
                delta: audit.delta,
                note: None,
                user_text: user_text.to_string(),
                source: "chat".to_string(),
                turn_seq,
                initial_love_seed,
            };
            // 保存失敗だけでリアクション選択まで止めない (TS parity)
            let _ = affinity_store.apply_interaction_update(&params).await;
        }

        if !allow_reaction {
            return None;
        }
        emoji_catalog
            .validate_reaction(
                audit.reaction.as_deref(),
                is_remote,
                Some(FALLBACK_REACTION),
            )
            .await
    }

    /// 背景監査 + リアクション適用 (TS runBackgroundAudit parity)
    #[allow(clippy::too_many_arguments)]
    pub async fn run_background_audit(
        &self,
        ctx: &ModuleContext,
        affinity_store: &Arc<AffinityStore>,
        emoji_catalog: &EmojiCatalog,
        prompt_loader: &PromptTemplateLoader,
        llm_guard: &Arc<LlmUsageGuard>,
        presence_signaler: &Arc<PresenceSignaler>,
        note_id: &str,
        is_chat: bool,
        user: &AffinityUserRef,
        user_text: &str,
        is_master: bool,
        turn_seq: Option<i64>,
        initial_love_seed: Option<f64>,
        is_remote: bool,
        react: bool,
    ) -> Option<String> {
        let api = ctx.runtime.api.clone();
        let note_id_owned = note_id.to_string();
        // リアクション不要/不可なら残った presence を無音解除 (TS clearLingeringPresence parity)
        let clear_lingering = || {
            let api = api.clone();
            let note_id = note_id_owned.clone();
            let presence = presence_signaler.clone();
            async move {
                let call = build_presence_api_call(api);
                presence.clear_presence_reaction(&note_id, &call).await;
            }
        };

        let audit_enabled = cfg_path(&ctx.runtime.config, "aichat.audit.enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if !audit_enabled {
            if !is_chat && !self.is_tool_reacted(note_id).await {
                clear_lingering().await;
            }
            return None;
        }

        let allow_reaction = react && !is_chat && !self.is_tool_reacted(note_id).await;

        let validated = self
            .audit_and_update_affinity(
                ctx,
                affinity_store,
                emoji_catalog,
                prompt_loader,
                llm_guard,
                user,
                user_text,
                is_master,
                turn_seq,
                initial_love_seed,
                is_remote,
                allow_reaction,
            )
            .await;

        if !allow_reaction || validated.is_none() {
            if !is_chat && !self.is_tool_reacted(note_id).await {
                clear_lingering().await;
            }
            return None;
        }
        let validated = validated.unwrap();

        // presence リアクションを最終リアクションに差し替え
        // (TS replaceReaction 経路 parity)
        let api2 = ctx.runtime.api.clone();
        let note_id2 = note_id.to_string();
        let validated_clone = validated.clone();
        let replacement = presence_signaler
            .replace_with_final_reaction(
                note_id,
                Some(&validated),
                move |emoji| {
                    let api = api2.clone();
                    let note_id = note_id2.clone();
                    async move {
                        let r = ai_misskey::Reaction::parse(&emoji);
                        if let Err(e) = api.create_reaction(&note_id, &r).await {
                            tracing::warn!(error = %e, "step2 react failed");
                            // カスタム絵文字失敗時は fallback (TS parity)
                            if emoji.starts_with(':') {
                                let fallback = ai_misskey::Reaction::parse(FALLBACK_REACTION);
                                let _ = api.create_reaction(&note_id, &fallback).await;
                            }
                        }
                    }
                },
                &build_presence_api_call(ctx.runtime.api.clone()),
            )
            .await;

        let applied = match replacement {
            FinalReactionReplacement::AlreadyPresent
            | FinalReactionReplacement::CreateAttempted => Some(validated_clone.clone()),
            FinalReactionReplacement::None => None,
        };
        if let Some(applied) = &applied {
            self.remember_reaction(applied).await;
        }
        applied
    }

    /// react_only 用 — リアクション1つを返す (TS resolveReactOnlyReaction parity)
    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_react_only_reaction(
        &self,
        ctx: &ModuleContext,
        affinity_store: &Arc<AffinityStore>,
        emoji_catalog: &EmojiCatalog,
        prompt_loader: &PromptTemplateLoader,
        llm_guard: &Arc<LlmUsageGuard>,
        note_id: &str,
        user: &AffinityUserRef,
        user_text: &str,
        is_master: bool,
        turn_seq: Option<i64>,
        initial_love_seed: Option<f64>,
        is_remote: bool,
    ) -> String {
        let audit_enabled = cfg_path(&ctx.runtime.config, "aichat.audit.enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if !audit_enabled {
            self.remember_reaction(FALLBACK_REACTION).await;
            return FALLBACK_REACTION.to_string();
        }
        let allow_reaction = !self.is_tool_reacted(note_id).await;
        let validated = self
            .audit_and_update_affinity(
                ctx,
                affinity_store,
                emoji_catalog,
                prompt_loader,
                llm_guard,
                user,
                user_text,
                is_master,
                turn_seq,
                initial_love_seed,
                is_remote,
                allow_reaction,
            )
            .await;
        let reaction = validated.unwrap_or_else(|| FALLBACK_REACTION.to_string());
        self.remember_reaction(&reaction).await;
        reaction
    }
}
