//! guardrails/provenance-gate.ts の移植。自律アクションのガードレール。
//! Kill Switch・時間/日次/ユーザー別予算・サーキットブレーカーまで TS parity。

use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProvenanceTier {
    T0System,
    T1UserDirect,
    T2TlAmbient,
    T3ExternalTool,
    T4SelfGenerated,
}

/// メモリ書き込みは直接ユーザー発言からのみ (TS parity)
pub fn can_write_memory_from_provenance(tier: ProvenanceTier) -> bool {
    tier == ProvenanceTier::T1UserDirect
}

/// 書き込みアクションはシステム or 直接ユーザー発言からのみ (TS parity)
pub fn can_trigger_write_action_from_provenance(tier: ProvenanceTier) -> bool {
    matches!(
        tier,
        ProvenanceTier::T0System | ProvenanceTier::T1UserDirect
    )
}

/// 最も低い (信頼できない) 出所を返す (TS parity)
pub fn lowest_provenance(tiers: &[ProvenanceTier]) -> ProvenanceTier {
    let rank = |t: ProvenanceTier| -> i64 {
        match t {
            ProvenanceTier::T0System => 0,
            ProvenanceTier::T1UserDirect => 1,
            ProvenanceTier::T2TlAmbient => 2,
            ProvenanceTier::T3ExternalTool => 3,
            ProvenanceTier::T4SelfGenerated => 4,
        }
    };
    let mut worst = ProvenanceTier::T0System;
    for tier in tiers {
        if rank(*tier) > rank(worst) {
            worst = *tier;
        }
    }
    worst
}

pub type AutonomyFeature = &'static str;

pub const FEATURE_WANDER_REPLY: &str = "wanderReply";
pub const FEATURE_WANDER_POST: &str = "wanderPost";
pub const FEATURE_WANDER_REACTION: &str = "wanderReaction";
pub const FEATURE_WANDER_POLL: &str = "wanderPoll";
pub const FEATURE_REACTION_FOLLOW_UP: &str = "reactionFollowUp";
pub const FEATURE_COALESCE_INTERRUPT: &str = "coalesceInterrupt";
pub const FEATURE_PRESENCE_REACTION: &str = "presenceReaction";
pub const FEATURE_EVENT_FOLLOW_UP: &str = "eventFollowUp";

#[derive(Debug, Clone, Default)]
pub struct AutonomyGuardrailConfig {
    pub dry_run: Option<bool>,
    pub features: Option<HashMap<String, bool>>,
    pub max_autonomous_actions_per_hour: Option<usize>,
    pub max_autonomous_actions_per_day: Option<usize>,
    pub max_autonomous_per_user_per_day: Option<usize>,
    pub circuit_breaker_trip_count: Option<usize>,
    pub circuit_breaker_cooldown_minutes: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutonomyActionDecision {
    Allowed { dry_run: bool },
    Blocked(&'static str), // 'kill_switch' | 'circuit_breaker_open' | 'hourly_budget' | 'daily_budget' | 'user_daily_budget'
}

const HOUR_MS: i64 = 60 * 60 * 1000;
const TEN_MINUTES_MS: i64 = 10 * 60 * 1000;

fn today_key() -> String {
    chrono::Utc::now()
        .with_timezone(&chrono_tz::Asia::Tokyo)
        .format("%Y-%m-%d")
        .to_string()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

struct ControllerState {
    current_day: String,
    daily_count: usize,
    hourly_timestamps: Vec<i64>,
    user_daily_counts: HashMap<String, usize>,
    recent_guard_violations: Vec<i64>,
    circuit_open_until: i64,
    runtime_overrides: HashMap<String, bool>,
}

/// 自律系の安全制御 (TS AutonomySafetyController parity)
pub struct AutonomySafetyController {
    state: Mutex<ControllerState>,
}

impl Default for AutonomySafetyController {
    fn default() -> Self {
        Self::new()
    }
}

impl AutonomySafetyController {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(ControllerState {
                current_day: today_key(),
                daily_count: 0,
                hourly_timestamps: Vec::new(),
                user_daily_counts: HashMap::new(),
                recent_guard_violations: Vec::new(),
                circuit_open_until: 0,
                runtime_overrides: HashMap::new(),
            }),
        }
    }

    pub fn set_feature_enabled(&self, feature: &str, enabled: bool) {
        self.state
            .lock()
            .unwrap()
            .runtime_overrides
            .insert(feature.to_string(), enabled);
    }

    pub fn is_feature_enabled(&self, feature: &str, config: &AutonomyGuardrailConfig) -> bool {
        let state = self.state.lock().unwrap();
        if let Some(override_value) = state.runtime_overrides.get(feature) {
            return *override_value;
        }
        config
            .features
            .as_ref()
            .and_then(|f| f.get(feature))
            .copied()
            .unwrap_or(true)
    }

    pub fn is_dry_run(config: &AutonomyGuardrailConfig) -> bool {
        config.dry_run == Some(true)
    }

    pub fn is_circuit_open(&self, now: i64) -> bool {
        self.state.lock().unwrap().circuit_open_until > now
    }

    /// ガードレール遮断の記録。閾値超過でサーキットオープン (TS parity)
    pub fn record_guardrail_trip(&self, config: &AutonomyGuardrailConfig) -> bool {
        let now = now_ms();
        let trip_count = config.circuit_breaker_trip_count.unwrap_or(5);
        let cooldown_min = config.circuit_breaker_cooldown_minutes.unwrap_or(30);

        let mut state = self.state.lock().unwrap();
        state
            .recent_guard_violations
            .retain(|ts| now - ts < TEN_MINUTES_MS);
        state.recent_guard_violations.push(now);

        if state.recent_guard_violations.len() >= trip_count {
            state.circuit_open_until = now + cooldown_min * 60_000;
            state.recent_guard_violations.clear();
            return true;
        }
        false
    }

    fn rollover_if_needed(state: &mut ControllerState) {
        let today = today_key();
        if state.current_day != today {
            state.current_day = today;
            state.daily_count = 0;
            state.user_daily_counts.clear();
        }
    }

    /// 自律アクション可否の判定 (TS checkAutonomousAction parity)
    pub fn check_autonomous_action(
        &self,
        feature: &str,
        target_user_id: Option<&str>,
        consume_budget: bool,
        config: &AutonomyGuardrailConfig,
    ) -> AutonomyActionDecision {
        let now = now_ms();
        let mut state = self.state.lock().unwrap();
        Self::rollover_if_needed(&mut state);

        drop(state);
        if !self.is_feature_enabled(feature, config) {
            return AutonomyActionDecision::Blocked("kill_switch");
        }
        let mut state = self.state.lock().unwrap();

        if state.circuit_open_until > now {
            return AutonomyActionDecision::Blocked("circuit_breaker_open");
        }

        let max_per_hour = config.max_autonomous_actions_per_hour.unwrap_or(12);
        let max_per_day = config.max_autonomous_actions_per_day.unwrap_or(48);
        let max_per_user_per_day = config.max_autonomous_per_user_per_day.unwrap_or(4);

        state.hourly_timestamps.retain(|ts| now - ts < HOUR_MS);

        if state.hourly_timestamps.len() >= max_per_hour {
            return AutonomyActionDecision::Blocked("hourly_budget");
        }
        if state.daily_count >= max_per_day {
            return AutonomyActionDecision::Blocked("daily_budget");
        }
        if let Some(user_id) = target_user_id {
            let user_count = state.user_daily_counts.get(user_id).copied().unwrap_or(0);
            if user_count >= max_per_user_per_day {
                return AutonomyActionDecision::Blocked("user_daily_budget");
            }
        }

        let dry_run = Self::is_dry_run(config);
        if !dry_run && consume_budget {
            state.hourly_timestamps.push(now);
            state.daily_count += 1;
            if let Some(user_id) = target_user_id {
                *state
                    .user_daily_counts
                    .entry(user_id.to_string())
                    .or_insert(0) += 1;
            }
        }
        AutonomyActionDecision::Allowed { dry_run }
    }
}
