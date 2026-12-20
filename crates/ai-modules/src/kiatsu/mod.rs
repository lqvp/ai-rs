//! kiatsu モジュール。TS 版 `src/modules/kiatsu/index.ts` の移植。
//!
//! Open-Meteo (JMA MSM) の気圧トレンド (ΔP3h) を定期評価し、閾値を
//! 下回る低下で警報を投稿する。状態機械・日次上限・停止/再開バックオフ・
//! メンション応答の仕様はすべて TS parity。
//!
//! TS 版は評価を Promise チェーンで直列化していたが、Rust 版は状態全体を
//! tokio::sync::Mutex で保持し、評価がロックを保持している間は他の評価
//! (定期 tick・メンション経由) が待つ構造にする。結果として直列化の
//! セマンティクスは同等で、in-flight への相乗りもロック待ちで実現される。

pub mod messages;
pub mod open_meteo;
pub mod pressure_trend;
pub mod render;

use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use open_meteo::{fetch_forecast, HourlyForecast, OpenMeteoOptions};
use pressure_trend::{
    backoff_delay_ms, delta_over_hours, evaluate_alert, format_local_hour_key,
    format_local_minute_key, index_of_local_hour, should_notify_suspension, validate_alert_options,
    AlertOptions, AlertState, COMPARISON_EPSILON, DEFAULT_ALERT_OPTIONS,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::Mutex;

const FALLBACK_HOURS: i64 = 1;
const NOTICE_LIMIT: u32 = 2;
const MAX_ALERT_ATTEMPTS: u32 = 3;
const ALERT_RETRY_SUPPRESS_MS: i64 = 30 * 60 * 1000;
const STALE_MS: i64 = 2 * 60 * 60 * 1000;
const HOUR_MS: i64 = 60 * 60 * 1000;
const DELTA_HOURS: i64 = 3;

mod defaults {
    pub const LATITUDE: f64 = 35.6702;
    pub const LONGITUDE: f64 = 139.774;
    pub const LOCATION_NAME: &str = "中央区";
    pub const REQUEST_TIMEOUT_MS: u64 = 10_000;
    pub const UPDATE_INTERVAL_MS: u64 = 10 * 60 * 1000;
    pub const MAX_POSTS_PER_DAY: i64 = 1;
    pub const MAX_ERROR_RETRIES: u32 = 5;
    pub const ERROR_COOLDOWN_MS: u64 = 60 * 60 * 1000;
}

/// 再起動をまたいで保持する状態 (TS parity の KiatsuData)
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct KiatsuData {
    #[serde(default)]
    spot: Option<String>,
    #[serde(rename = "thresholdHpa", default)]
    threshold_hpa: Option<f64>,
    #[serde(rename = "savedAtMs", default)]
    saved_at_ms: Option<i64>,
    #[serde(default)]
    alerting: Option<bool>,
    #[serde(default)]
    pending: Option<bool>,
    #[serde(rename = "postsToday", default)]
    posts_today: Option<i64>,
    #[serde(rename = "postsTodayKey", default)]
    posts_today_key: Option<String>,
    /// 表示用地点名 (座標を漏らさない — wander/会話ツール向け)
    #[serde(rename = "locationName", default)]
    location_name: Option<String>,
    /// wander 等の跨モジュール参照用サマリー (TS getCurrentPressureSummary parity)
    #[serde(rename = "latestDelta3h", default)]
    latest_delta3h: Option<f64>,
    #[serde(rename = "observedAtLocal", default)]
    observed_at_local: Option<String>,
    #[serde(rename = "observedAtMs", default)]
    observed_at_ms: Option<i64>,
}

/// 跨モジュール参照用の気圧サマリー (aichat wander から読む)
#[derive(Debug, Clone, serde::Deserialize)]
pub struct KiatsuPressureSummary {
    #[serde(rename = "locationName", default)]
    pub location_name: Option<String>,
    #[serde(rename = "latestDelta3h", default)]
    pub latest_delta3h: Option<f64>,
    #[serde(rename = "observedAtLocal", default)]
    pub observed_at_local: Option<String>,
    #[serde(rename = "observedAtMs", default)]
    pub observed_at_ms: Option<i64>,
    #[serde(default)]
    pub alerting: Option<bool>,
    #[serde(default)]
    pub spot: Option<String>,
}

struct ForecastSnapshot {
    forecast: Option<HourlyForecast>,
    start_index: usize,
    fetched_at_local: Option<String>,
    fetched_at_ms: Option<i64>,
    delta3h: Option<f64>,
    observed_at_local: Option<String>,
    observed_at_ms: Option<i64>,
}

/// モジュールの全状態。評価はこの Mutex を保持して直列化される
struct KiatsuState {
    latest_forecast: Option<HourlyForecast>,
    latest_forecast_start: usize,
    latest_forecast_fetched_at: Option<String>,
    latest_forecast_fetched_at_ms: Option<i64>,
    last_failed_fetch_at_ms: Option<i64>,
    latest_delta3h: Option<f64>,
    latest_observed_at_ms: Option<i64>,
    latest_observed_at_local: Option<String>,
    alert_state: AlertState,
    last_alert_evaluated_at_ms: Option<i64>,
    pending_alert: bool,
    pending_alert_attempts: u32,
    alert_retry_after: i64,
    error_count: u32,
    consecutive_missing_data: u32,
    suspended: bool,
    consecutive_suspensions: u32,
    noticed_suspensions: u32,
    pending_resume_notice: bool,
    posts_today: i64,
    posts_today_key: Option<String>,
}

impl Default for KiatsuState {
    fn default() -> Self {
        Self {
            latest_forecast: None,
            latest_forecast_start: 0,
            latest_forecast_fetched_at: None,
            latest_forecast_fetched_at_ms: None,
            last_failed_fetch_at_ms: None,
            latest_delta3h: None,
            latest_observed_at_ms: None,
            latest_observed_at_local: None,
            alert_state: AlertState { alerting: false },
            last_alert_evaluated_at_ms: None,
            pending_alert: false,
            pending_alert_attempts: 0,
            alert_retry_after: 0,
            error_count: 0,
            consecutive_missing_data: 0,
            suspended: false,
            consecutive_suspensions: 0,
            noticed_suspensions: 0,
            pending_resume_notice: false,
            posts_today: 0,
            posts_today_key: None,
        }
    }
}

pub struct KiatsuModule {
    state: Arc<Mutex<KiatsuState>>,
    /// クールダウン解除などで即時再評価を促すトリガー。
    /// evaluate → handle_error → evaluate の async 型再帰を避けるため、
    /// クールダウンタイマーは直接 evaluate を呼ばずここに通知する
    trigger: Arc<tokio::sync::Notify>,
}

impl KiatsuModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(Mutex::new(KiatsuState::default())),
            trigger: Arc::new(tokio::sync::Notify::new()),
        })
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn today_key() -> String {
    chrono::Utc::now()
        .with_timezone(&chrono_tz::Asia::Tokyo)
        .format("%Y-%m-%d")
        .to_string()
}

/// `YYYY-MM-DDTHH:mm` を Asia/Tokyo のミリ秒へ (TS parity — +09:00 明示)
fn parse_local_hour_ms(time_local: &str) -> Option<i64> {
    chrono::DateTime::parse_from_str(&format!("{time_local}:00+09:00"), "%Y-%m-%dT%H:%M:%S%z")
        .ok()
        .map(|dt| dt.timestamp_millis())
}

fn alert_options(ctx: &ModuleContext) -> AlertOptions {
    AlertOptions {
        threshold_hpa: ctx
            .runtime
            .config
            .kiatsu_section()
            .and_then(|k| k.alert_threshold_hpa)
            .unwrap_or(DEFAULT_ALERT_OPTIONS.threshold_hpa),
        hysteresis_hpa: ctx
            .runtime
            .config
            .kiatsu_section()
            .and_then(|k| k.hysteresis_hpa)
            .unwrap_or(DEFAULT_ALERT_OPTIONS.hysteresis_hpa),
    }
}

fn spot_key(ctx: &ModuleContext) -> String {
    let lat = ctx
        .runtime
        .config
        .kiatsu_section()
        .and_then(|k| k.latitude)
        .unwrap_or(defaults::LATITUDE);
    let lon = ctx
        .runtime
        .config
        .kiatsu_section()
        .and_then(|k| k.longitude)
        .unwrap_or(defaults::LONGITUDE);
    format!("{lat},{lon}")
}

/// 投稿文と画像に出す地点名 (プライバシ保護で座標は出さない — TS parity)
fn display_location_name(ctx: &ModuleContext) -> Option<String> {
    if let Some(name) = ctx
        .runtime
        .config
        .kiatsu_section()
        .and_then(|k| k.location_name.clone())
    {
        let trimmed = name.trim().to_string();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    let uses_default_coordinates = {
        let section = ctx.runtime.config.kiatsu_section();
        section.and_then(|k| k.latitude).is_none() && section.and_then(|k| k.longitude).is_none()
    };
    if uses_default_coordinates {
        Some(defaults::LOCATION_NAME.to_string())
    } else {
        None
    }
}

/// 現在時刻に対応する予報点の添字。±1h のフォールバックは過去優先 (TS parity)
fn find_current_index(forecast: &HourlyForecast, now_ms_value: i64) -> i64 {
    let exact = index_of_local_hour(&forecast.hours, &format_local_hour_key(now_ms_value));
    if exact >= 0 {
        return exact;
    }
    for offset in 1..=FALLBACK_HOURS {
        for sign in [-1i64, 1] {
            let shifted = now_ms_value + sign * offset * HOUR_MS;
            let index = index_of_local_hour(&forecast.hours, &format_local_hour_key(shifted));
            if index >= 0 {
                return index;
            }
        }
    }
    -1
}

/// 評価処理。state ロックを保持したまま実行されるため直列化は構造で担保
async fn evaluate_internal(
    ctx: &ModuleContext,
    state: &Arc<Mutex<KiatsuState>>,
    trigger: &Arc<tokio::sync::Notify>,
    allow_post: bool,
    count_errors: bool,
) {
    let mut st = state.lock().await;

    if st.suspended {
        return;
    }

    sync_post_day(ctx, &mut st).await;

    let attempt_at_ms = now_ms();
    let latitude = ctx
        .runtime
        .config
        .kiatsu_section()
        .and_then(|k| k.latitude)
        .unwrap_or(defaults::LATITUDE);
    let longitude = ctx
        .runtime
        .config
        .kiatsu_section()
        .and_then(|k| k.longitude)
        .unwrap_or(defaults::LONGITUDE);
    let timeout_ms = ctx
        .runtime
        .config
        .kiatsu_section()
        .and_then(|k| k.request_timeout_ms)
        .map(|v| v as u64)
        .unwrap_or(defaults::REQUEST_TIMEOUT_MS);

    let forecast = match fetch_forecast(&OpenMeteoOptions {
        latitude,
        longitude,
        timeout_ms: Some(timeout_ms),
        past_days: None,
        forecast_days: None,
    })
    .await
    {
        Ok(f) => f,
        Err(e) => {
            st.last_failed_fetch_at_ms = Some(attempt_at_ms);
            tracing::warn!(error = %e, "kiatsu: fetch failed");
            if count_errors {
                st.consecutive_missing_data = 0;
                handle_error(ctx, state, trigger, &mut st).await;
            }
            return;
        }
    };

    let current_index = find_current_index(&forecast, attempt_at_ms);
    if current_index < 0 {
        st.last_failed_fetch_at_ms = Some(attempt_at_ms);
        tracing::warn!("kiatsu: no data near current time");
        if count_errors {
            st.consecutive_missing_data += 1;
            if st.consecutive_missing_data >= 2 {
                handle_error(ctx, state, trigger, &mut st).await;
            }
        }
        return;
    }

    st.last_failed_fetch_at_ms = None;

    // 使える時刻が見つかってから差し替える (TS parity)
    st.latest_forecast = Some(forecast.clone());
    st.latest_forecast_fetched_at = Some(format_local_minute_key(attempt_at_ms));
    st.latest_forecast_fetched_at_ms = Some(attempt_at_ms);
    st.latest_forecast_start = current_index as usize;

    let delta3h = delta_over_hours(&forecast.hours, current_index, DELTA_HOURS);
    let observed_at = forecast.hours[current_index as usize].time_local.clone();

    st.latest_delta3h = delta3h;
    st.latest_observed_at_ms = parse_local_hour_ms(&observed_at);
    st.latest_observed_at_local = Some(observed_at.clone());
    if delta3h.is_some() {
        st.consecutive_missing_data = 0;
        st.last_alert_evaluated_at_ms = Some(attempt_at_ms);
    }

    let options = alert_options(ctx);
    let (new_state, alert_trigger) = evaluate_alert(delta3h, st.alert_state, &options);
    st.alert_state = new_state;

    // 警報解除で未送信警報と再試行抑制を捨てる (TS parity)
    if !new_state.alerting {
        st.pending_alert = false;
        st.pending_alert_attempts = 0;
        st.alert_retry_after = 0;
    }

    if alert_trigger && delta3h.is_some() && !st.pending_alert {
        st.pending_alert = true;
        st.pending_alert_attempts = 0;
    }

    persist_state(ctx, &st).await;

    tracing::info!(
        delta = ?delta3h,
        alerting = new_state.alerting,
        "kiatsu: trend updated"
    );

    if allow_post {
        flush_pending_alert(ctx, &mut st).await;
    }

    if count_errors {
        if delta3h.is_none() {
            st.consecutive_missing_data += 1;
            if st.consecutive_missing_data >= 2 {
                handle_error(ctx, state, trigger, &mut st).await;
            }
        } else {
            on_recovered(ctx, &mut st).await;
        }
    }
}

/// 未送信の警報があれば送る (TS parity — 鮮度切れ破棄・欠測延期・
/// ヒステリシス帯見送り・日次上限・失敗時の指数抑制)
async fn flush_pending_alert(ctx: &ModuleContext, st: &mut KiatsuState) {
    if !st.pending_alert {
        return;
    }
    if now_ms() < st.alert_retry_after {
        return;
    }

    // 鮮度切れなら警報状態ごと破棄 (TS parity)
    if let Some(observed) = st.latest_observed_at_ms {
        if now_ms() - observed > STALE_MS {
            tracing::info!("kiatsu: pending alert is stale, discarding");
            st.pending_alert = false;
            st.pending_alert_attempts = 0;
            st.alert_retry_after = 0;
            st.alert_state = AlertState { alerting: false };
            st.last_alert_evaluated_at_ms = None;
            persist_state(ctx, st).await;
            return;
        }
    }

    let Some(delta3h) = st.latest_delta3h else {
        tracing::info!("kiatsu: data missing, postponing alert");
        return;
    };

    // しきい値未満の数値で遅れて警報を出さない (TS parity)
    let options = alert_options(ctx);
    let rounded_tenths = (delta3h * 10.0).round() / 10.0;
    if rounded_tenths >= 0.0 || delta3h > options.threshold_hpa + COMPARISON_EPSILON {
        tracing::info!("kiatsu: delta no longer below threshold, skipping alert");
        return;
    }

    sync_post_day(ctx, st).await;

    let max_posts = ctx
        .runtime
        .config
        .kiatsu_section()
        .and_then(|k| k.max_posts_per_day)
        .unwrap_or(defaults::MAX_POSTS_PER_DAY);
    if st.posts_today >= max_posts {
        tracing::info!("kiatsu: daily post limit reached");
        return;
    }

    let text = messages::build_alert_message(display_location_name(ctx).as_deref(), delta3h);
    let result = ctx
        .runtime
        .api
        .create_note(ai_misskey::CreateNote {
            text: Some(text),
            ..Default::default()
        })
        .await;

    match result {
        Ok(_) => {
            st.pending_alert = false;
            st.pending_alert_attempts = 0;
            st.alert_retry_after = 0;
            record_post(ctx, st).await;
        }
        Err(e) => {
            st.pending_alert_attempts += 1;
            tracing::warn!(error = %e, attempt = st.pending_alert_attempts, "kiatsu: alert post failed");
            if st.pending_alert_attempts >= MAX_ALERT_ATTEMPTS {
                st.pending_alert_attempts = 0;
                st.alert_retry_after = now_ms() + ALERT_RETRY_SUPPRESS_MS;
            }
        }
    }
}

/// 例外を漏らさず通知ノートを投稿 (TS parity)
async fn safe_post_notice(ctx: &ModuleContext, text: &str) {
    let _ = ctx
        .runtime
        .api
        .create_note(ai_misskey::CreateNote {
            text: Some(text.to_string()),
            ..Default::default()
        })
        .await;
}

async fn on_recovered(ctx: &ModuleContext, st: &mut KiatsuState) {
    if st.suspended {
        return;
    }
    st.error_count = 0;
    st.consecutive_suspensions = 0;
    st.noticed_suspensions = 0;
    if !st.pending_resume_notice {
        return;
    }
    st.pending_resume_notice = false;
    safe_post_notice(ctx, "気圧監視を再開しました。").await;
}

async fn handle_error(
    ctx: &ModuleContext,
    state: &Arc<Mutex<KiatsuState>>,
    trigger: &Arc<tokio::sync::Notify>,
    st: &mut KiatsuState,
) {
    if st.suspended {
        return;
    }
    st.error_count += 1;
    let max_retries = ctx
        .runtime
        .config
        .kiatsu_section()
        .and_then(|k| k.max_error_retries)
        .map(|v| v as u32)
        .unwrap_or(defaults::MAX_ERROR_RETRIES);
    if st.error_count <= max_retries {
        return;
    }

    st.suspended = true;
    let cooldown_ms = ctx
        .runtime
        .config
        .kiatsu_section()
        .and_then(|k| k.error_cooldown_ms)
        .map(|v| v as u64)
        .unwrap_or(defaults::ERROR_COOLDOWN_MS);
    let backoff_ms = backoff_delay_ms(cooldown_ms, st.consecutive_suspensions);
    st.consecutive_suspensions += 1;
    tracing::warn!(
        backoff_min = backoff_ms / 60000,
        "kiatsu: suspending monitor"
    );

    // クールダウンタイマー (TS parity — 通知成否に関わらず先に仕掛ける)
    {
        let state2 = state.clone();
        let trigger2 = trigger.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
            {
                let mut st = state2.lock().await;
                st.error_count = 0;
                st.consecutive_missing_data = 0;
                st.suspended = false;
                st.pending_resume_notice = true;
            }
            // 即時再評価はトリガー経由でメインループに委ねる
            // (直接 evaluate を呼ぶと async 型が再帰する)
            trigger2.notify_one();
        });
    }

    if should_notify_suspension(st.noticed_suspensions, NOTICE_LIMIT) {
        st.noticed_suspensions += 1;
        safe_post_notice(ctx, "エラーが続いています。気圧監視を一時停止しました。").await;
    }
}

async fn sync_post_day(ctx: &ModuleContext, st: &mut KiatsuState) {
    let today = today_key();
    if st.posts_today_key.as_deref() == Some(&today) {
        return;
    }
    st.posts_today_key = Some(today);
    st.posts_today = 0;
    persist_state(ctx, st).await;
}

async fn record_post(ctx: &ModuleContext, st: &mut KiatsuState) {
    // 送信中に日付が変わった場合に備え確定時点の日付で数える (TS parity)
    // sync_post_day は内部で persist するので二重保存を避けるため手続きのみ
    let today = today_key();
    if st.posts_today_key.as_deref() != Some(&today) {
        st.posts_today_key = Some(today);
        st.posts_today = 0;
    }
    st.posts_today += 1;
    persist_state(ctx, st).await;
    tracing::info!(posts_today = st.posts_today, "kiatsu: alert posted");
}

async fn persist_state(ctx: &ModuleContext, st: &KiatsuState) {
    let data = KiatsuData {
        spot: Some(spot_key(ctx)),
        location_name: display_location_name(ctx),
        threshold_hpa: Some(alert_options(ctx).threshold_hpa),
        saved_at_ms: st.last_alert_evaluated_at_ms,
        alerting: Some(st.alert_state.alerting),
        pending: Some(st.pending_alert),
        posts_today: Some(st.posts_today),
        posts_today_key: st.posts_today_key.clone(),
        latest_delta3h: st.latest_delta3h,
        observed_at_local: st.latest_observed_at_local.clone(),
        observed_at_ms: st.latest_observed_at_ms,
    };
    if let Err(e) = ctx.runtime.store.set_module_data("kiatsu", &data).await {
        tracing::warn!(error = %e, "kiatsu: failed to persist state");
    }
}

async fn restore_state(ctx: &ModuleContext, state: &Arc<Mutex<KiatsuState>>) {
    let data: Option<KiatsuData> = ctx
        .runtime
        .store
        .get_module_data("kiatsu")
        .await
        .ok()
        .flatten();
    let Some(data) = data else { return };
    let mut st = state.lock().await;

    st.posts_today = data.posts_today.unwrap_or(0);
    st.posts_today_key = data.posts_today_key.clone();

    let spot_changed = data
        .spot
        .as_deref()
        .map(|s| s != spot_key(ctx))
        .unwrap_or(false);
    let threshold_changed = data
        .threshold_hpa
        .map(|t| t != alert_options(ctx).threshold_hpa)
        .unwrap_or(false);
    let saved_at_ms = data.saved_at_ms;
    let has_saved_alert_state = data.alerting == Some(true) || data.pending == Some(true);
    let state_expired = match saved_at_ms {
        Some(ms) => now_ms() - ms > STALE_MS,
        None => has_saved_alert_state,
    };

    if spot_changed || threshold_changed || state_expired {
        tracing::info!("kiatsu: not restoring stale alert state");
        st.alert_state = AlertState { alerting: false };
        st.pending_alert = false;
        st.alert_retry_after = 0;
        st.last_alert_evaluated_at_ms = None;
        persist_state(ctx, &st).await;
    } else {
        st.alert_state = AlertState {
            alerting: data.alerting == Some(true),
        };
        st.pending_alert = data.pending == Some(true);
        st.last_alert_evaluated_at_ms = saved_at_ms;
    }

    sync_post_day(ctx, &mut st).await;
}

/// メンション応答用スナップショット (TS parity — 現在時刻に切り出し直す)
fn capture_snapshot(st: &KiatsuState, now_ms_value: i64) -> ForecastSnapshot {
    let Some(forecast) = &st.latest_forecast else {
        return ForecastSnapshot {
            forecast: None,
            start_index: 0,
            fetched_at_local: None,
            fetched_at_ms: None,
            delta3h: None,
            observed_at_local: None,
            observed_at_ms: None,
        };
    };

    let current_index = find_current_index(forecast, now_ms_value);
    if current_index < 0 {
        return ForecastSnapshot {
            forecast: Some(forecast.clone()),
            start_index: st.latest_forecast_start,
            fetched_at_local: st.latest_forecast_fetched_at.clone(),
            fetched_at_ms: st.latest_forecast_fetched_at_ms,
            delta3h: None,
            observed_at_local: None,
            observed_at_ms: None,
        };
    }

    let observed_at_local = forecast.hours[current_index as usize].time_local.clone();
    ForecastSnapshot {
        forecast: Some(forecast.clone()),
        start_index: current_index as usize,
        fetched_at_local: st.latest_forecast_fetched_at.clone(),
        fetched_at_ms: st.latest_forecast_fetched_at_ms,
        delta3h: delta_over_hours(&forecast.hours, current_index, DELTA_HOURS),
        observed_at_ms: parse_local_hour_ms(&observed_at_local),
        observed_at_local: Some(observed_at_local),
    }
}

fn is_snapshot_fresh(snapshot: &ForecastSnapshot, now_ms_value: i64) -> bool {
    snapshot.forecast.is_some()
        && snapshot
            .fetched_at_ms
            .map(|ms| now_ms_value - ms <= STALE_MS)
            .unwrap_or(false)
        && snapshot
            .observed_at_ms
            .map(|ms| now_ms_value - ms <= STALE_MS)
            .unwrap_or(false)
}

/// メンション前に必要なら予報を更新 (TS parity — 失敗直後の再試行抑制・
/// キャッシュ鮮度内なら再取得しない)
async fn ensure_fresh_for_mention(
    ctx: &ModuleContext,
    state: &Arc<Mutex<KiatsuState>>,
    trigger: &Arc<tokio::sync::Notify>,
) {
    // 進行中の評価がある場合、ロック取得自体が「相乗り」になる
    let update_interval_ms = ctx
        .runtime
        .config
        .kiatsu_section()
        .and_then(|k| k.update_interval_ms)
        .unwrap_or(defaults::UPDATE_INTERVAL_MS as i64);
    let now = now_ms();

    {
        let st = state.lock().await;
        if let Some(failed) = st.last_failed_fetch_at_ms {
            if now - failed < update_interval_ms {
                return;
            }
        }
        let snapshot = capture_snapshot(&st, now);
        let recently_fetched = st
            .latest_forecast_fetched_at_ms
            .map(|ms| now - ms < update_interval_ms)
            .unwrap_or(false)
            && is_snapshot_fresh(&snapshot, now);
        if recently_fetched {
            return;
        }
    }

    evaluate_internal(ctx, state, trigger, false, false).await;
}

#[async_trait]
impl Module for KiatsuModule {
    fn name(&self) -> &'static str {
        "kiatsu"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        if ctx.runtime.config.kiatsu_section().and_then(|k| k.enabled) == Some(false) {
            return Ok(InstallOutcome::Disabled);
        }

        // 設定ミスは起動時に落とす (TS parity)
        let options = alert_options(ctx);
        if let Err(e) = validate_alert_options(&options) {
            tracing::error!("kiatsu: invalid alert options: {e}");
            return Ok(InstallOutcome::Disabled);
        }

        restore_state(ctx, &self.state).await;

        // 定期評価 (TS parity — 即時初回 + updateIntervalMs 周期)
        let update_interval_ms = ctx
            .runtime
            .config
            .kiatsu_section()
            .and_then(|k| k.update_interval_ms)
            .map(|v| v as u64)
            .unwrap_or(defaults::UPDATE_INTERVAL_MS);
        {
            let state = self.state.clone();
            let trigger = self.trigger.clone();
            let ctx2 = ctx.clone();
            ctx.spawn(async move {
                loop {
                    evaluate_internal(&ctx2, &state, &trigger, true, true).await;
                    tokio::select! {
                        _ = tokio::time::sleep(std::time::Duration::from_millis(update_interval_ms)) => {}
                        _ = trigger.notified() => {}
                    }
                }
            });
        }

        Ok(InstallOutcome::Active)
    }

    async fn on_mention(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        let Some(text) = &msg.text else {
            return Ok(MentionResult::Pass);
        };
        if !crate::util::msg_includes(text, &["気圧", "きあつ", "kiatsu"]) {
            return Ok(MentionResult::Pass);
        }

        ensure_fresh_for_mention(ctx, &self.state, &self.trigger).await;

        let now = now_ms();
        let (snapshot, location_name) = {
            let st = self.state.lock().await;
            (capture_snapshot(&st, now), display_location_name(ctx))
        };

        // 鮮度切れのときは古い画像を添付しない (TS parity)
        let mut file_id: Option<String> = None;
        if is_snapshot_fresh(&snapshot, now) {
            if let Some(forecast) = &snapshot.forecast {
                let image = render::render_kiatsu_image(
                    forecast,
                    &render::RenderKiatsuOptions {
                        location_name: location_name.clone(),
                        start_index: Some(snapshot.start_index),
                        threshold_hpa: Some(alert_options(ctx).threshold_hpa),
                        fetched_at_local: snapshot.fetched_at_local.clone(),
                        now_local: Some(format_local_hour_key(now)),
                        max_columns: None,
                    },
                );
                match ctx
                    .runtime
                    .api
                    .upload_drive_file(image, "kiatsu.png", "image/png")
                    .await
                {
                    Ok(file) => file_id = Some(file.id.clone()),
                    Err(e) => tracing::warn!(error = %e, "kiatsu: image upload failed"),
                }
            }
        }

        // 返信直前に鮮度を再判定 (TS parity — 削除は完了を待たない)
        let reply_is_fresh = is_snapshot_fresh(&snapshot, now_ms());
        if file_id.is_some() && !reply_is_fresh {
            if let Some(id) = &file_id {
                let api = ctx.runtime.api.clone();
                let id = id.clone();
                tokio::spawn(async move {
                    let _ = api
                        .api::<serde_json::Value>(
                            "drive/files/delete",
                            &serde_json::json!({ "fileId": id }),
                            false,
                        )
                        .await;
                });
            }
        }
        let reply_file = if reply_is_fresh { file_id } else { None };
        let delta_for_reply = if reply_is_fresh {
            snapshot.delta3h
        } else {
            None
        };

        let reply_text = messages::build_mention_message(
            location_name.as_deref(),
            delta_for_reply,
            if reply_is_fresh {
                snapshot.observed_at_local.as_deref()
            } else {
                None
            },
            reply_file.is_some(),
        );

        let extra = reply_file.map(|id| serde_json::json!({ "fileIds": [id] }));
        crate::util::reply_note_with(ctx, msg, reply_text, extra).await?;

        Ok(MentionResult::Handled {
            reaction: None,
            immediate: true,
        })
    }
}
