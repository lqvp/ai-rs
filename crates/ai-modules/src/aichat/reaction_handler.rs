//! リアクション通知ハンドラ (module.rs から分離)。

use ai_core::{Message, ModuleContext};
use std::sync::Arc;
use tokio::sync::Mutex;

use super::module::{build_guardrail_config, check_is_master, AichatState};

/// リアクション通知ハンドラ (TS ReactionFollowUpHandler.handleNotification parity)
/// 好感度微増 + 条件を満たす場合に遅延して追いリプを検討する
pub(super) async fn handle_reaction_notification(
    ctx: &ModuleContext,
    state_ref: &Arc<Mutex<Option<AichatState>>>,
    body: &serde_json::Value,
) {
    let reactor = body.get("user").cloned().unwrap_or(serde_json::Value::Null);
    let note = body.get("note").cloned().unwrap_or(serde_json::Value::Null);
    let reactor_id = reactor
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let note_id = note
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if reactor_id.is_empty() || note_id.is_empty() {
        return;
    }
    let guard = state_ref.lock().await;
    let Some(state) = guard.as_ref() else {
        return;
    };
    let self_id = ctx.runtime.self_user_id.clone().unwrap_or_default();
    let reactor_is_bot = reactor
        .get("isBot")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if reactor_id == self_id || reactor_is_bot {
        return;
    }
    let note_visibility = note
        .get("visibility")
        .and_then(|v| v.as_str())
        .unwrap_or("public");
    if super::reaction_followup::RESTRICTED_VISIBILITIES.contains(&note_visibility) {
        return;
    }
    let reactor_username = reactor
        .get("username")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let reactor_host = reactor
        .get("host")
        .and_then(|v| v.as_str())
        .map(std::string::ToString::to_string);
    let is_master = {
        let msg = Message {
            id: String::new(),
            user_id: reactor_id.clone(),
            username: reactor_username.clone(),
            host: reactor_host.clone(),
            birthday: None,
            text: None,
            reply_id: None,
            visibility: None,
            is_chat: false,
            quote_id: None,
            visible_user_ids: Vec::new(),
            raw: serde_json::Value::Null,
        };
        check_is_master(ctx, &msg)
    };
    // blocked/opt-out 判定 (TS parity)
    let user_ref = super::affinity_store::AffinityUserRef {
        id: Some(reactor_id.clone()),
        username: reactor_username.clone(),
        host: reactor_host.clone(),
        is_bot: false,
    };
    let entry = state
        .affinity_store
        .get_entry(&user_ref, is_master, None)
        .await;
    if entry.opted_out.unwrap_or(false) {
        return;
    }
    // 好感度微増 (TS parity — applyReactionBump、失敗しても続行)
    let _ = state
        .affinity_store
        .apply_reaction_bump(&user_ref, &note_id, is_master)
        .await;

    // 追いリプゲート群 (TS parity — 順序も同一)
    let cfg_enabled = ctx
        .runtime
        .config
        .aichat_reaction_follow_up()
        .and_then(|s| s.enabled)
        .unwrap_or(true);
    if !cfg_enabled {
        return;
    }
    // feature flag + サーキットブレーカー (TS parity)
    let guardrail_config = build_guardrail_config(&ctx.runtime.config);
    if !state
        .safety_controller
        .is_feature_enabled("reactionFollowUp", &guardrail_config)
        || state
            .safety_controller
            .is_circuit_open(chrono::Utc::now().timestamp_millis())
    {
        return;
    }
    let note_user_id = note.get("userId").and_then(|v| v.as_str()).unwrap_or("");
    if note_user_id != self_id {
        return;
    }
    let reaction = body
        .get("reaction")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if super::reaction_followup::CONVERSATION_ENDER_REACTIONS.contains(&reaction.as_str()) {
        return;
    }
    let session = state.history.find_by_post_id(&note_id).await;
    let Some(session) = session else {
        return;
    };
    if session.is_chat.unwrap_or(false) {
        return;
    }
    let latest_id = session
        .latest_post_id
        .clone()
        .unwrap_or_else(|| session.post_id.clone());
    if latest_id != note_id {
        return;
    }
    if session.follow_up_used.unwrap_or(false) {
        return;
    }
    if let Some(owner) = &session.owner_user_id {
        if *owner != reactor_id {
            return;
        }
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    let note_max_age_ms = ctx
        .runtime
        .config
        .aichat_reaction_follow_up()
        .and_then(|s| s.note_max_age_minutes)
        .unwrap_or(15)
        * 60_000;
    let ref_ts = session.updated_at.unwrap_or(session.created_at);
    if now_ms - ref_ts > note_max_age_ms {
        return;
    }
    let min_affinity = ctx
        .runtime
        .config
        .aichat_reaction_follow_up()
        .and_then(|s| s.min_affinity)
        .unwrap_or(30);
    if !is_master && entry.score < min_affinity {
        return;
    }
    let cooldown_ms = ctx
        .runtime
        .config
        .aichat_reaction_follow_up()
        .and_then(|s| s.user_cooldown_minutes)
        .unwrap_or(360)
        * 60_000;
    if let Some(last) = state.followup_store.last_follow_up_at(&reactor_id).await {
        if now_ms - last < cooldown_ms {
            return;
        }
    }
    let note_text = note
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    // リアクションは原則として会話の終端。返事を期待する投稿へのリアクションだけ
    // LLM に追いリプの是非を判断させる (旧来の確率ゲートは invitedOnly=false 時のみ)
    let invited_only = ctx
        .runtime
        .config
        .aichat_reaction_follow_up()
        .is_none_or(ai_config::AichatReactionFollowUp::invited_only_enabled);
    if invited_only {
        if !super::reaction_policy::note_invites_follow_up(&note_text) {
            return;
        }
    } else {
        let probability = ctx
            .runtime
            .config
            .aichat_reaction_follow_up()
            .and_then(|s| s.probability)
            .unwrap_or(0.25);
        use rand::RngExt;
        if rand::rng().random::<f64>() >= probability {
            return;
        }
    }
    // dry_run 時は記録のみ (TS parity)
    if super::guardrails::provenance_gate::AutonomySafetyController::is_dry_run(&guardrail_config) {
        return;
    }
    let session_id = session
        .session_id
        .clone()
        .unwrap_or_else(|| session.post_id.clone());
    let note_visibility_owned = note_visibility.to_string();
    let reactor_id_owned = reactor_id.clone();
    let delay_seconds = ctx
        .runtime
        .config
        .aichat_reaction_follow_up()
        .and_then(|s| s.delay_seconds)
        .unwrap_or(10);
    let delay_ms = if delay_seconds <= 0 {
        0u64
    } else {
        use rand::RngExt;
        let jitter = rand::rng().random::<f64>() * 4.0 - 2.0;
        ((delay_seconds as f64 + jitter).max(0.0) * 1000.0) as u64
    };
    let state_ref2 = state_ref.clone();
    let ctx2 = ctx.clone();
    drop(guard);
    tokio::spawn(async move {
        if delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
        let now_ms2 = chrono::Utc::now().timestamp_millis();
        // 必要なコンポーネントだけ clone してロックを即座に解放する —
        // ロックを保持したまま LLM 呼び出しをすると、ユーザーの返信マーカー
        // 記録 (on_context_reply) がブロックされ追いリプ抑制が効かなくなる
        let (
            in_flight_notes,
            followup_locks,
            history_repo,
            playbook_loader,
            llm_guard,
            safety_controller,
            reply_markers,
            followup_store,
        ) = {
            let guard = state_ref2.lock().await;
            match guard.as_ref() {
                Some(state) => (
                    std::sync::Arc::clone(&state.in_flight_notes),
                    state.session_locks.clone(),
                    state.history.clone(),
                    state.playbook_loader.clone(),
                    state.llm_guard.clone(),
                    state.safety_controller.clone(),
                    state.reply_markers.clone(),
                    state.followup_store.clone(),
                ),
                None => return,
            }
        };
        let guardrail_config = build_guardrail_config(&ctx2.runtime.config);
        super::reaction_followup::execute_follow_up(
            &ctx2,
            &in_flight_notes,
            &followup_locks,
            &history_repo,
            &playbook_loader,
            &llm_guard,
            &safety_controller,
            &session_id,
            &note_id,
            &note_text,
            &note_visibility_owned,
            &reactor_id_owned,
            &reactor_username,
            reactor_host.as_deref(),
            &reaction,
            &reply_markers,
            &followup_store,
            &guardrail_config,
            now_ms2,
        )
        .await;
    });
}
