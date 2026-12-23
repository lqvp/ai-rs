//! guardrails/provenance-gate.ts の移植。自律アクションのガードレール。
//! Kill Switch・時間/日次/ユーザー別予算・サーキットブレーカーまで TS parity。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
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
pub const FEATURE_PROFILE_MOOD: &str = "profileMood";
pub const FEATURE_SELF_THREAD: &str = "selfThread";
pub const FEATURE_TL_ATMOSPHERE: &str = "tlAtmosphere";
pub const FEATURE_AMBIENT_POLL: &str = "ambientPoll";
pub const FEATURE_BOOKMARK_CLIP: &str = "bookmarkClip";
pub const FEATURE_BOOKMARK_MATURATION: &str = "bookmarkMaturation";
pub const FEATURE_OPS_DIGEST: &str = "opsDigest";
pub const FEATURE_MEMORY_CONSOLIDATION: &str = "memoryConsolidation";
pub const FEATURE_INQUIRY_PROJECT: &str = "inquiryProject";
pub const FEATURE_TOOL_GAP_RFC: &str = "toolGapRfc";
pub const FEATURE_BEHAVIOR_CALIBRATION: &str = "behaviorCalibration";

/// 自律機能フラグとして知っている名前。設定の typo 検出に使う。
pub const KNOWN_FEATURES: &[&str] = &[
    "wanderReply",
    "wanderPost",
    "wanderReaction",
    "wanderPoll",
    "wanderBookmark",
    "wanderRenote",
    "wanderFollow",
    "reactionFollowUp",
    "coalesceInterrupt",
    "presenceReaction",
    "eventFollowUp",
    "renoteAck",
    "followBack",
    "autoNote",
    "keywordComposition",
    "profileMood",
    "selfThread",
    "tlAtmosphere",
    "ambientPoll",
    "bookmarkClip",
    "bookmarkMaturation",
    "opsDigest",
    "memoryConsolidation",
    "inquiryProject",
    "toolGapRfc",
    "behaviorCalibration",
];

/// 既定で無効な新機能。`features` に明示登録されていない限り実行しない。
pub const FEATURES_DEFAULT_OFF: &[&str] = &[
    "profileMood",
    "selfThread",
    "tlAtmosphere",
    "ambientPoll",
    "bookmarkClip",
    "bookmarkMaturation",
    "opsDigest",
    "memoryConsolidation",
    "inquiryProject",
    "toolGapRfc",
    "behaviorCalibration",
];

pub fn is_known_feature(name: &str) -> bool {
    KNOWN_FEATURES.contains(&name)
}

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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ControllerState {
    #[serde(default)]
    current_day: String,
    #[serde(default)]
    daily_count: usize,
    #[serde(default)]
    hourly_timestamps: Vec<i64>,
    #[serde(default)]
    user_daily_counts: HashMap<String, usize>,
    #[serde(default)]
    recent_guard_violations: Vec<i64>,
    #[serde(default)]
    circuit_open_until: i64,
    #[serde(default)]
    runtime_overrides: HashMap<String, bool>,
}

/// 自律系の安全制御 (TS AutonomySafetyController parity)
pub struct AutonomySafetyController {
    state: Mutex<ControllerState>,
    state_path: Option<PathBuf>,
    stop_file: Option<PathBuf>,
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
                ..ControllerState::default()
            }),
            state_path: None,
            stop_file: None,
        }
    }

    /// 状態ファイルから復元し、変更を JSON へ原子的に永続化する。
    /// kill switch は同じディレクトリの `.stop` ファイルで制御する。
    pub fn with_path(path: PathBuf) -> Self {
        let stop_file = path.with_extension("stop");
        let state = match std::fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<ControllerState>(&raw) {
                Ok(state) => state,
                Err(e) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "autonomy state file is corrupted; starting with defaults"
                    );
                    ControllerState::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => ControllerState::default(),
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "failed to read autonomy state file; starting with defaults"
                );
                ControllerState::default()
            }
        };
        Self {
            state: Mutex::new(state),
            state_path: Some(path),
            stop_file: Some(stop_file),
        }
    }

    fn persist(&self, state: &ControllerState) {
        let Some(path) = self.state_path.as_ref() else {
            return;
        };
        if let Err(e) = write_state_atomic(path, state) {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "failed to persist autonomy state"
            );
        }
    }

    pub fn set_feature_enabled(&self, feature: &str, enabled: bool) {
        let mut state = self.state.lock().unwrap();
        state.runtime_overrides.insert(feature.to_string(), enabled);
        self.persist(&state);
    }

    fn feature_enabled(
        state: &ControllerState,
        feature: &str,
        config: &AutonomyGuardrailConfig,
    ) -> bool {
        if let Some(override_value) = state.runtime_overrides.get(feature) {
            return *override_value;
        }
        config
            .features
            .as_ref()
            .and_then(|f| f.get(feature))
            .copied()
            .unwrap_or(!FEATURES_DEFAULT_OFF.contains(&feature))
    }

    pub fn is_feature_enabled(&self, feature: &str, config: &AutonomyGuardrailConfig) -> bool {
        if self.stop_file.as_ref().is_some_and(|p| p.exists()) {
            return false;
        }
        let state = self.state.lock().unwrap();
        Self::feature_enabled(&state, feature, config)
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

        let tripped = state.recent_guard_violations.len() >= trip_count;
        if tripped {
            state.circuit_open_until = now + cooldown_min * 60_000;
            state.recent_guard_violations.clear();
        }
        self.persist(&state);
        tripped
    }

    fn rollover_if_needed(state: &mut ControllerState) -> bool {
        let today = today_key();
        if state.current_day != today {
            state.current_day = today;
            state.daily_count = 0;
            state.user_daily_counts.clear();
            return true;
        }
        false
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
        if Self::rollover_if_needed(&mut state) {
            self.persist(&state);
        }

        if self.stop_file.as_ref().is_some_and(|p| p.exists())
            || !Self::feature_enabled(&state, feature, config)
        {
            return AutonomyActionDecision::Blocked("kill_switch");
        }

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
            self.persist(&state);
        }
        AutonomyActionDecision::Allowed { dry_run }
    }

    /// 運用ダイジェスト向けの読み取り専用メトリクススナップショットを返す。
    pub fn snapshot_metrics(&self) -> AutonomyMetricsSnapshot {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = now_ms();
        let today = today_key();
        let (daily_count, unique_users_today) = if state.current_day == today {
            (state.daily_count, state.user_daily_counts.len())
        } else {
            (0, 0)
        };
        let hourly_count = state
            .hourly_timestamps
            .iter()
            .filter(|ts| now - **ts < HOUR_MS)
            .count();
        let recent_guard_violations = state
            .recent_guard_violations
            .iter()
            .filter(|ts| now - **ts < TEN_MINUTES_MS)
            .count();
        AutonomyMetricsSnapshot {
            day: today,
            daily_count,
            hourly_count,
            recent_guard_violations,
            circuit_open: state.circuit_open_until > now,
            kill_switch_active: self.stop_file.as_ref().is_some_and(|p| p.exists()),
            unique_users_today,
        }
    }
}

/// 運用ダイジェスト用の T0 数値スナップショット（個人識別子・本文は含めない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutonomyMetricsSnapshot {
    pub day: String,
    pub daily_count: usize,
    pub hourly_count: usize,
    pub recent_guard_violations: usize,
    pub circuit_open: bool,
    pub kill_switch_active: bool,
    pub unique_users_today: usize,
}

fn write_state_atomic(path: &Path, state: &ControllerState) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let body = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "ai-rs-provenance-gate-{}-{label}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn known_features_contains_all_expected_names() {
        for name in [
            "wanderReply",
            "wanderPost",
            "wanderReaction",
            "wanderPoll",
            "wanderBookmark",
            "wanderRenote",
            "wanderFollow",
            "reactionFollowUp",
            "coalesceInterrupt",
            "presenceReaction",
            "eventFollowUp",
            "renoteAck",
            "followBack",
            "autoNote",
            "keywordComposition",
            "profileMood",
            "selfThread",
            "tlAtmosphere",
            "ambientPoll",
            "bookmarkClip",
            "bookmarkMaturation",
            "opsDigest",
            "memoryConsolidation",
            "inquiryProject",
            "toolGapRfc",
            "behaviorCalibration",
        ] {
            assert!(is_known_feature(name), "missing known feature: {name}");
        }
        assert!(!is_known_feature("wanderReaktio"));
        assert!(!is_known_feature(""));
        for name in KNOWN_FEATURES {
            assert!(is_known_feature(name));
        }
    }

    #[test]
    fn new_does_not_use_file_io() {
        let controller = AutonomySafetyController::new();
        assert!(controller.state_path.is_none());
        assert!(controller.stop_file.is_none());
        let config = AutonomyGuardrailConfig::default();
        assert_eq!(
            controller.check_autonomous_action("wanderReply", None, true, &config),
            AutonomyActionDecision::Allowed { dry_run: false }
        );
        controller.set_feature_enabled("wanderReply", false);
        controller.record_guardrail_trip(&config);
        assert!(controller.state_path.is_none());
    }

    #[test]
    fn new_features_default_off_while_existing_features_remain_on() {
        let controller = AutonomySafetyController::new();
        let config = AutonomyGuardrailConfig::default();
        assert!(controller.is_feature_enabled("wanderReply", &config));
        assert!(controller.is_feature_enabled("autoNote", &config));
        for feature in FEATURES_DEFAULT_OFF {
            assert!(
                !controller.is_feature_enabled(feature, &config),
                "new feature should default off: {feature}"
            );
        }
    }

    #[test]
    fn state_persists_across_restart() {
        let dir = TempDir::new("persist");
        let path = dir.path().join("aichat-autonomy-state.json");
        let base_config = AutonomyGuardrailConfig {
            features: Some(HashMap::from([("wanderPoll".to_string(), false)])),
            max_autonomous_actions_per_hour: Some(10),
            max_autonomous_actions_per_day: Some(10),
            max_autonomous_per_user_per_day: Some(10),
            ..AutonomyGuardrailConfig::default()
        };
        {
            let controller = AutonomySafetyController::with_path(path.clone());
            controller.set_feature_enabled("wanderPoll", true);
            assert!(controller.is_feature_enabled("wanderPoll", &base_config));
            assert_eq!(
                controller.check_autonomous_action("wanderReply", Some("u1"), true, &base_config),
                AutonomyActionDecision::Allowed { dry_run: false }
            );
        }

        let controller = AutonomySafetyController::with_path(path);
        assert!(controller.is_feature_enabled("wanderPoll", &base_config));
        let hourly_blocked = AutonomyGuardrailConfig {
            max_autonomous_actions_per_hour: Some(1),
            ..base_config.clone()
        };
        assert_eq!(
            controller.check_autonomous_action("wanderReply", Some("u1"), true, &hourly_blocked),
            AutonomyActionDecision::Blocked("hourly_budget")
        );
        let daily_blocked = AutonomyGuardrailConfig {
            max_autonomous_actions_per_day: Some(1),
            ..base_config.clone()
        };
        assert_eq!(
            controller.check_autonomous_action("wanderReply", Some("u1"), true, &daily_blocked),
            AutonomyActionDecision::Blocked("daily_budget")
        );
        let user_blocked = AutonomyGuardrailConfig {
            max_autonomous_per_user_per_day: Some(1),
            ..base_config
        };
        assert_eq!(
            controller.check_autonomous_action("wanderReply", Some("u1"), true, &user_blocked),
            AutonomyActionDecision::Blocked("user_daily_budget")
        );
    }

    #[test]
    fn stop_file_blocks_and_removal_restores() {
        let dir = TempDir::new("kill-switch");
        let path = dir.path().join("aichat-autonomy-state.json");
        let stop = path.with_extension("stop");
        let controller = AutonomySafetyController::with_path(path);
        let config = AutonomyGuardrailConfig::default();
        assert_eq!(
            controller.check_autonomous_action("wanderReply", None, false, &config),
            AutonomyActionDecision::Allowed { dry_run: false }
        );

        std::fs::write(&stop, "").unwrap();
        assert!(!controller.is_feature_enabled("wanderReply", &config));
        assert_eq!(
            controller.check_autonomous_action("wanderReply", None, false, &config),
            AutonomyActionDecision::Blocked("kill_switch")
        );

        std::fs::remove_file(&stop).unwrap();
        assert!(controller.is_feature_enabled("wanderReply", &config));
        assert_eq!(
            controller.check_autonomous_action("wanderReply", None, false, &config),
            AutonomyActionDecision::Allowed { dry_run: false }
        );
    }
}
