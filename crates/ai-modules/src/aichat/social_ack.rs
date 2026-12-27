//! 受信側の社会的行動 (リノート/引用への反応、フォローバック)。
//! 通知は即時・全件反応せず、確率・クールダウン・遅延で人間らしく間引く。

use super::affinity_store::{AffinityStore, AffinityUserRef};
use super::guardrails::provenance_gate::{
    AutonomyActionDecision, AutonomyGuardrailConfig, AutonomySafetyController,
};
use super::json_file_store::JsonFileStore;
use super::module::{build_guardrail_config, check_is_master, AichatState};
use ai_core::{Message, ModuleContext};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

/// リノート/引用へのリアクション確率。
pub const RENOTE_ACK_PROBABILITY: f64 = 0.35;
/// 同じユーザーへのリノート反応のクールダウン (12時間)。
pub const RENOTE_ACK_COOLDOWN_MS: i64 = 12 * 60 * 60 * 1000;
pub const RENOTE_ACK_EMOJI: &str = "❤️";
/// 通知処理の揺らぎ (2〜10秒)。
pub const MIN_ACK_DELAY_MS: u64 = 2_000;
pub const MAX_ACK_DELAY_MS: u64 = 10_000;
pub const FEATURE_RENOTE_ACK: &str = "renoteAck";
pub const FEATURE_FOLLOW_BACK: &str = "followBack";

/// 確率ゲート。roll は [0, 1) を想定する。
pub fn passes_renote_ack_probability(probability: f64, roll: f64) -> bool {
    if !probability.is_finite() || probability <= 0.0 {
        return false;
    }
    if probability >= 1.0 {
        return true;
    }
    roll.is_finite() && roll >= 0.0 && roll < probability
}

/// 前回の実行からクールダウンを過ぎたか。記録がなければ常に通す。
pub fn cooldown_elapsed(last_ms: Option<i64>, now_ms: i64, cooldown_ms: i64) -> bool {
    last_ms.is_none_or(|last| now_ms.saturating_sub(last) >= cooldown_ms.max(0))
}

/// リノート/引用通知に反応してよいか (自分・bot・opt-out・restricted を除外)。
pub fn passes_renote_ack_gate(
    actor_is_self: bool,
    actor_is_bot: bool,
    note_visibility: &str,
    opted_out: bool,
) -> bool {
    !actor_is_self
        && !actor_is_bot
        && !opted_out
        && !super::reaction_followup::RESTRICTED_VISIBILITIES.contains(&note_visibility)
}

/// フォローバックしてよいか (設定・自分・bot・opt-out・インスタンス方針)。
pub fn passes_follow_back_gate(
    enabled: bool,
    actor_is_self: bool,
    actor_is_bot: bool,
    opted_out: bool,
    host_followable: bool,
) -> bool {
    enabled && !actor_is_self && !actor_is_bot && !opted_out && host_followable
}

/// 通知処理の遅延 (ms)。jitter は 0..=1 に丸める。
pub fn social_ack_delay_ms(jitter: f64) -> u64 {
    let clamped = if jitter.is_finite() {
        jitter.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let span = MAX_ACK_DELAY_MS - MIN_ACK_DELAY_MS;
    MIN_ACK_DELAY_MS + (clamped * span as f64).round() as u64
}

/// 通知元ホストがフォロー方針に適合するか。ローカルユーザーは常に許可する。
pub fn is_host_followable(
    host: Option<&str>,
    allowed_hosts: &[String],
    excluded_instances: &[String],
) -> bool {
    match host.filter(|h| !h.is_empty()) {
        None => true,
        Some(host) => {
            crate::follow::FollowModule::should_follow_user(host, allowed_hosts, excluded_instances)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SocialAckState {
    pub version: i64,
    #[serde(rename = "userLastRenoteAckAt", default)]
    pub user_last_renote_ack_at: HashMap<String, i64>,
}

fn create_default_state() -> SocialAckState {
    SocialAckState {
        version: 1,
        user_last_renote_ack_at: HashMap::new(),
    }
}

fn normalize_state(raw: serde_json::Value) -> SocialAckState {
    serde_json::from_value(raw).unwrap_or_else(|_| create_default_state())
}

pub struct SocialAckStore {
    store: Arc<JsonFileStore<SocialAckState>>,
}

impl SocialAckStore {
    pub fn new(file_path: PathBuf) -> Self {
        Self {
            store: Arc::new(JsonFileStore::new(
                file_path,
                create_default_state,
                normalize_state,
                false,
            )),
        }
    }

    /// クールダウン確認と予約を原子的に行う。遅延中に同じユーザーの通知が
    /// 重なっても二重に反応しないよう、実行前にここで時刻を確保する。
    pub async fn try_reserve_renote_ack(
        &self,
        user_id: &str,
        now_ms: i64,
        cooldown_ms: i64,
    ) -> bool {
        let user_id = user_id.to_string();
        self.store
            .update(|state| {
                let last = state.user_last_renote_ack_at.get(&user_id).copied();
                if !cooldown_elapsed(last, now_ms, cooldown_ms) {
                    return (false, false);
                }
                state
                    .user_last_renote_ack_at
                    .insert(user_id.clone(), now_ms);
                (true, true)
            })
            .await
            .unwrap_or(false)
    }

    /// 実行中止や API 失敗時に、予約した時刻がそのまま残っていれば取り消す。
    pub async fn release_renote_ack(&self, user_id: &str, reserved_at: i64) {
        let user_id = user_id.to_string();
        let _ = self
            .store
            .update(|state| {
                if state.user_last_renote_ack_at.get(&user_id).copied() == Some(reserved_at) {
                    state.user_last_renote_ack_at.remove(&user_id);
                    ((), true)
                } else {
                    ((), false)
                }
            })
            .await;
    }
}

#[derive(Clone)]
struct SocialActor {
    id: String,
    username: String,
    host: Option<String>,
    is_bot: bool,
}

fn parse_actor(actor: &serde_json::Value) -> Option<SocialActor> {
    let id = actor
        .get("id")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let username = actor
        .get("username")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let host = actor
        .get("host")
        .and_then(serde_json::Value::as_str)
        .filter(|h| !h.is_empty())
        .map(std::string::ToString::to_string);
    let is_bot = actor
        .get("isBot")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    Some(SocialActor {
        id,
        username,
        host,
        is_bot,
    })
}

fn actor_is_master(ctx: &ModuleContext, actor: &SocialActor) -> bool {
    let msg = Message {
        id: String::new(),
        user_id: actor.id.clone(),
        username: actor.username.clone(),
        host: actor.host.clone(),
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
}

async fn actor_opted_out(
    ctx: &ModuleContext,
    affinity_store: &AffinityStore,
    actor: &SocialActor,
) -> bool {
    let user_ref = AffinityUserRef {
        id: Some(actor.id.clone()),
        username: actor.username.clone(),
        host: actor.host.clone(),
        is_bot: false,
    };
    affinity_store
        .get_entry(&user_ref, actor_is_master(ctx, actor), None)
        .await
        .opted_out
        .unwrap_or(false)
}

async fn reaction_enabled_for(ctx: &ModuleContext, user_id: &str) -> bool {
    match ai_core::Friend::load(&ctx.runtime.store, user_id).await {
        Ok(Some(mut friend)) => crate::reaction_config::is_reaction_enabled(&mut friend).await,
        _ => true,
    }
}

fn guardrail_feature_enabled(
    safety_controller: &AutonomySafetyController,
    feature: &str,
    config: &AutonomyGuardrailConfig,
) -> bool {
    safety_controller.is_feature_enabled(feature, config)
}

/// 予算を消費して実行可否を判定する。dry_run は実行しない (予算も消費しない)。
fn guardrail_action_allowed(
    safety_controller: &AutonomySafetyController,
    feature: &str,
    user_id: &str,
    config: &AutonomyGuardrailConfig,
) -> bool {
    match safety_controller.check_autonomous_action(feature, Some(user_id), true, config) {
        AutonomyActionDecision::Allowed { dry_run: false } => true,
        AutonomyActionDecision::Allowed { dry_run: true } => false,
        AutonomyActionDecision::Blocked(_) => {
            safety_controller.record_guardrail_trip(config);
            false
        }
    }
}

/// リノート/引用通知ハンドラ。
pub(super) async fn handle_renote_notification(
    ctx: &ModuleContext,
    state_ref: &Arc<Mutex<Option<AichatState>>>,
    body: &serde_json::Value,
) {
    if !ctx
        .runtime
        .config
        .aichat_social()
        .is_none_or(ai_config::AichatSocial::renote_ack_enabled)
    {
        return;
    }
    let actor_json = body.get("user").cloned().unwrap_or(serde_json::Value::Null);
    let note = body.get("note").cloned().unwrap_or(serde_json::Value::Null);
    let Some(actor) = parse_actor(&actor_json) else {
        return;
    };
    let Some(note_id) = note
        .get("id")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(std::string::ToString::to_string)
    else {
        return;
    };
    let self_id = ctx.runtime.self_user_id.clone().unwrap_or_default();
    let actor_is_self = !self_id.is_empty() && actor.id == self_id;
    let visibility = note
        .get("visibility")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("public");
    let (affinity_store, safety_controller, social_ack_store) = {
        let guard = state_ref.lock().await;
        let Some(state) = guard.as_ref() else {
            return;
        };
        (
            state.affinity_store.clone(),
            state.safety_controller.clone(),
            state.social_ack_store.clone(),
        )
    };
    let opted_out = actor_opted_out(ctx, &affinity_store, &actor).await;
    if !passes_renote_ack_gate(actor_is_self, actor.is_bot, visibility, opted_out) {
        return;
    }
    if !reaction_enabled_for(ctx, &actor.id).await {
        return;
    }
    let guardrail_config = build_guardrail_config(&ctx.runtime.config);
    if !guardrail_feature_enabled(&safety_controller, FEATURE_RENOTE_ACK, &guardrail_config) {
        return;
    }
    use rand::RngExt;
    if !passes_renote_ack_probability(RENOTE_ACK_PROBABILITY, rand::rng().random::<f64>()) {
        return;
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    if !social_ack_store
        .try_reserve_renote_ack(&actor.id, now_ms, RENOTE_ACK_COOLDOWN_MS)
        .await
    {
        return;
    }
    if !guardrail_action_allowed(
        &safety_controller,
        FEATURE_RENOTE_ACK,
        &actor.id,
        &guardrail_config,
    ) {
        social_ack_store.release_renote_ack(&actor.id, now_ms).await;
        return;
    }
    let delay_ms = social_ack_delay_ms(rand::rng().random::<f64>());
    let ctx2 = ctx.clone();
    let actor_id = actor.id.clone();
    let cancel = ctx.cancellation_token();
    let affinity_for_ack = affinity_store.clone();
    let actor_for_ack = actor;
    tokio::spawn(async move {
        tokio::select! {
            () = cancel.cancelled() => {
                social_ack_store.release_renote_ack(&actor_id, now_ms).await;
                return;
            }
            () = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => {}
        }
        // 待機中に変わった設定を送信直前に確認する。予算は予約済み。
        if actor_opted_out(&ctx2, &affinity_for_ack, &actor_for_ack).await
            || !reaction_enabled_for(&ctx2, &actor_id).await
            || !guardrail_feature_enabled(&safety_controller, FEATURE_RENOTE_ACK, &guardrail_config)
        {
            social_ack_store.release_renote_ack(&actor_id, now_ms).await;
            return;
        }
        let reaction = ai_misskey::types::Reaction::parse(RENOTE_ACK_EMOJI);
        match ctx2.runtime.api.create_reaction(&note_id, &reaction).await {
            Ok(()) => {
                tracing::debug!(user_id = %actor_id, note_id = %note_id, "social: acknowledged renote");
            }
            Err(e) => {
                tracing::warn!(error = %e, user_id = %actor_id, "social: renote ack reaction failed");
                social_ack_store.release_renote_ack(&actor_id, now_ms).await;
            }
        }
    });
}

/// フォロー通知ハンドラ (設定 followBack=true のときだけフォローバックする)。
pub(super) async fn handle_follow_notification(
    ctx: &ModuleContext,
    state_ref: &Arc<Mutex<Option<AichatState>>>,
    body: &serde_json::Value,
) {
    let follow_back_enabled = ctx
        .runtime
        .config
        .aichat_social()
        .is_some_and(ai_config::AichatSocial::follow_back_enabled);
    if !follow_back_enabled {
        return;
    }
    let actor_json = body.get("user").cloned().unwrap_or(serde_json::Value::Null);
    let Some(actor) = parse_actor(&actor_json) else {
        return;
    };
    let self_id = ctx.runtime.self_user_id.clone().unwrap_or_default();
    let actor_is_self = !self_id.is_empty() && actor.id == self_id;
    let allowed_hosts = ctx.runtime.config.follow.allowed_hosts.clone();
    let exclude_instances = ctx.runtime.config.follow.exclude_instances.clone();
    let host_followable =
        is_host_followable(actor.host.as_deref(), &allowed_hosts, &exclude_instances);
    let (affinity_store, safety_controller) = {
        let guard = state_ref.lock().await;
        let Some(state) = guard.as_ref() else {
            return;
        };
        (
            state.affinity_store.clone(),
            state.safety_controller.clone(),
        )
    };
    let opted_out = actor_opted_out(ctx, &affinity_store, &actor).await;
    if !passes_follow_back_gate(
        follow_back_enabled,
        actor_is_self,
        actor.is_bot,
        opted_out,
        host_followable,
    ) {
        return;
    }
    let guardrail_config = build_guardrail_config(&ctx.runtime.config);
    if !guardrail_feature_enabled(&safety_controller, FEATURE_FOLLOW_BACK, &guardrail_config) {
        return;
    }
    // 既にフォロー済みなら何もしない。詳細取得に失敗したらフォローしない
    let detailed = match ctx
        .runtime
        .api
        .api::<serde_json::Value>(
            "users/show",
            &serde_json::json!({ "userId": actor.id }),
            true,
        )
        .await
    {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, user_id = %actor.id, "social: failed to fetch user for follow-back");
            return;
        }
    };
    let is_following = detailed
        .get("isFollowing")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if is_following {
        return;
    }
    let detailed_host = detailed.get("host").and_then(serde_json::Value::as_str);
    let effective_host = detailed_host.or(actor.host.as_deref());
    if !is_host_followable(effective_host, &allowed_hosts, &exclude_instances) {
        return;
    }
    if !guardrail_action_allowed(
        &safety_controller,
        FEATURE_FOLLOW_BACK,
        &actor.id,
        &guardrail_config,
    ) {
        return;
    }
    use rand::RngExt;
    let delay_ms = social_ack_delay_ms(rand::rng().random::<f64>());
    let ctx2 = ctx.clone();
    let actor_id = actor.id.clone();
    let cancel = ctx.cancellation_token();
    let affinity_for_follow = affinity_store.clone();
    let actor_for_follow = actor;
    tokio::spawn(async move {
        tokio::select! {
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => {}
        }
        if actor_opted_out(&ctx2, &affinity_for_follow, &actor_for_follow).await
            || !guardrail_feature_enabled(
                &safety_controller,
                FEATURE_FOLLOW_BACK,
                &guardrail_config,
            )
        {
            return;
        }
        match ctx2.runtime.api.follow(&actor_id).await {
            Ok(()) => {
                crate::follow::FollowModule::record_autonomous_follow(&ctx2, &actor_id);
                tracing::info!(user_id = %actor_id, "social: followed back");
            }
            Err(e) => {
                tracing::warn!(error = %e, user_id = %actor_id, "social: follow-back failed");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probability_gate_respects_roll_and_bounds() {
        assert!(passes_renote_ack_probability(0.35, 0.34));
        assert!(!passes_renote_ack_probability(0.35, 0.35));
        assert!(!passes_renote_ack_probability(0.0, 0.0));
        assert!(passes_renote_ack_probability(1.0, 0.99));
        assert!(!passes_renote_ack_probability(f64::NAN, 0.1));
        assert!(!passes_renote_ack_probability(0.5, -0.1));
    }

    #[test]
    fn cooldown_gate_uses_last_ack_time() {
        assert!(cooldown_elapsed(None, 1_000, 500));
        assert!(!cooldown_elapsed(Some(1_000), 1_499, 500));
        assert!(cooldown_elapsed(Some(1_000), 1_500, 500));
        // 時計が巻き戻っても直近扱い
        assert!(!cooldown_elapsed(Some(2_000), 1_000, 500));
        assert!(cooldown_elapsed(Some(1_000), 1_000, 0));
    }

    #[test]
    fn renote_gate_excludes_self_bot_optout_and_restricted() {
        assert!(passes_renote_ack_gate(false, false, "public", false));
        assert!(!passes_renote_ack_gate(false, false, "home", false));
        assert!(!passes_renote_ack_gate(true, false, "public", false));
        assert!(!passes_renote_ack_gate(false, true, "public", false));
        assert!(!passes_renote_ack_gate(false, false, "public", true));
        assert!(!passes_renote_ack_gate(false, false, "followers", false));
        assert!(!passes_renote_ack_gate(false, false, "specified", false));
    }

    #[test]
    fn follow_back_gate_requires_opt_in_and_safe_target() {
        assert!(passes_follow_back_gate(true, false, false, false, true));
        assert!(!passes_follow_back_gate(false, false, false, false, true));
        assert!(!passes_follow_back_gate(true, true, false, false, true));
        assert!(!passes_follow_back_gate(true, false, true, false, true));
        assert!(!passes_follow_back_gate(true, false, false, true, true));
        assert!(!passes_follow_back_gate(true, false, false, false, false));
    }

    #[test]
    fn delay_is_clamped_between_two_and_ten_seconds() {
        assert_eq!(social_ack_delay_ms(0.0), MIN_ACK_DELAY_MS);
        assert_eq!(social_ack_delay_ms(1.0), MAX_ACK_DELAY_MS);
        assert_eq!(social_ack_delay_ms(0.5), 6_000);
        assert_eq!(social_ack_delay_ms(-1.0), MIN_ACK_DELAY_MS);
        assert_eq!(social_ack_delay_ms(2.0), MAX_ACK_DELAY_MS);
        assert_eq!(social_ack_delay_ms(f64::NAN), MIN_ACK_DELAY_MS);
    }

    #[test]
    fn host_policy_matches_follow_module_rules() {
        let allowed = vec!["example.com".to_string()];
        let excluded = vec!["bad.example".to_string()];
        assert!(is_host_followable(None, &allowed, &excluded));
        assert!(is_host_followable(Some(""), &allowed, &excluded));
        assert!(is_host_followable(Some("example.com"), &allowed, &excluded));
        assert!(!is_host_followable(
            Some("other.example"),
            &allowed,
            &excluded
        ));
        assert!(!is_host_followable(Some("bad.example"), &[], &excluded));
        assert!(is_host_followable(Some("ok.example"), &[], &excluded));
    }
}
