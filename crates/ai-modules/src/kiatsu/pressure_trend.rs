//! pressure-trend.ts の移植。ΔP3h 警報判定の純粋関数群。
//! 設計の解説コメントは TS 版に譲り、ここでは判定仕様のみ実装する。

pub const COMPARISON_EPSILON: f64 = 1e-9;
pub const MAX_TIMER_MS: u64 = 2_147_483_647;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlertState {
    pub alerting: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct AlertOptions {
    /// 投稿する閾値 (負値)。ΔP3h がこれ以下になったら警報
    pub threshold_hpa: f64,
    /// 解除の幅 (0 以上)。ΔP3h が threshold + hysteresis を超えたら解除
    pub hysteresis_hpa: f64,
}

pub const DEFAULT_ALERT_OPTIONS: AlertOptions = AlertOptions {
    threshold_hpa: -2.0,
    hysteresis_hpa: 0.5,
};

/// 設定ミスを黙って通さない検証 (TS parity — 不正値は起動時に落とす)
pub fn validate_alert_options(options: &AlertOptions) -> Result<(), String> {
    assert_valid_options(options)
}

fn assert_valid_options(options: &AlertOptions) -> Result<(), String> {
    let t = options.threshold_hpa;
    let h = options.hysteresis_hpa;
    if !t.is_finite() || t >= 0.0 {
        return Err(format!(
            "AlertOptions.thresholdHpa must be a finite negative number, got {t}"
        ));
    }
    if !h.is_finite() || h < 0.0 {
        return Err(format!(
            "AlertOptions.hysteresisHpa must be a finite non-negative number, got {h}"
        ));
    }
    if t + h > COMPARISON_EPSILON {
        return Err(format!(
            "AlertOptions release boundary (thresholdHpa + hysteresisHpa) must be <= 0, got {}",
            t + h
        ));
    }
    Ok(())
}

/// `YYYY-MM-DDTHH:00` 正時キー (Asia/Tokyo)
pub fn format_local_hour_key(ms: i64) -> String {
    let dt = chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .with_timezone(&chrono_tz::Asia::Tokyo);
    dt.format("%Y-%m-%dT%H:00").to_string()
}

/// `YYYY-MM-DDTHH:mm` 分キー (画像の取得時刻表示用)
pub fn format_local_minute_key(ms: i64) -> String {
    let dt = chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .with_timezone(&chrono_tz::Asia::Tokyo);
    dt.format("%Y-%m-%dT%H:%M").to_string()
}

use super::open_meteo::HourlyPoint;

pub fn index_of_local_hour(hours: &[HourlyPoint], target_hour_key: &str) -> i64 {
    hours
        .iter()
        .position(|p| p.time_local == target_hour_key)
        .map(|i| i as i64)
        .unwrap_or(-1)
}

/// target_index の点と k 個前の点の気圧差。欠測・範囲外は null (TS parity)
pub fn delta_over_hours(hours: &[HourlyPoint], target_index: i64, k: i64) -> Option<f64> {
    if k < 1 || target_index < 0 || target_index as usize >= hours.len() {
        return None;
    }
    let previous_index = target_index - k;
    if previous_index < 0 {
        return None;
    }
    let current = hours[target_index as usize].pressure_msl;
    let previous = hours[previous_index as usize].pressure_msl;
    match (current, previous) {
        (Some(c), Some(p)) => Some(c - p),
        _ => None,
    }
}

/// 警報状態を進める。state は変更せず新しい値を返す (TS parity)
pub fn evaluate_alert(
    delta3h: Option<f64>,
    state: AlertState,
    options: &AlertOptions,
) -> (AlertState, bool) {
    // 呼び出し側の設定バグは起動時に落ちている前提。ここでは無視する
    let _ = assert_valid_options(options);

    let Some(delta) = delta3h else {
        // 欠測時は状態を動かさない (安全側)
        return (
            AlertState {
                alerting: state.alerting,
            },
            false,
        );
    };

    if !state.alerting {
        let trigger = delta <= options.threshold_hpa + COMPARISON_EPSILON;
        return (AlertState { alerting: trigger }, trigger);
    }

    let release_at = options.threshold_hpa + options.hysteresis_hpa;
    let release = delta >= -COMPARISON_EPSILON || delta > release_at + COMPARISON_EPSILON;
    (AlertState { alerting: !release }, false)
}

/// 符号付き小数1桁 (例: `-2.3`, `+1.2`, `0.0`) — TS parity
pub fn format_delta_hpa(delta: f64) -> String {
    let rounded = (delta * 10.0).round() / 10.0;
    if rounded == 0.0 {
        return "0.0".to_string();
    }
    let text = format!("{:.1}", rounded.abs());
    if rounded < 0.0 {
        format!("-{text}")
    } else {
        format!("+{text}")
    }
}

const MAX_BACKOFF_SHIFT: u32 = 4;

/// 連続停止時の指数バックオフ (TS parity — 上限 16 倍 + 32bit クランプ)
pub fn backoff_delay_ms(base_ms: u64, suspension_count: u32) -> u64 {
    let shift = suspension_count.min(MAX_BACKOFF_SHIFT);
    (base_ms.saturating_mul(2u64.pow(shift))).min(MAX_TIMER_MS)
}

/// 停止通知の上限判定 (TS parity)
pub fn should_notify_suspension(noticed_count: u32, limit: u32) -> bool {
    noticed_count < limit
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> AlertOptions {
        DEFAULT_ALERT_OPTIONS
    }

    #[test]
    fn trigger_and_hysteresis() {
        let mut state = AlertState { alerting: false };
        // -2.0 以下で trigger
        let (s, trigger) = evaluate_alert(Some(-2.3), state, &opts());
        assert!(trigger);
        assert!(s.alerting);
        state = s;
        // -2.1 では解除されない (release は -1.5 超)
        let (s, trigger) = evaluate_alert(Some(-2.1), state, &opts());
        assert!(!trigger);
        assert!(s.alerting);
        state = s;
        // -1.4 で解除
        let (s, _) = evaluate_alert(Some(-1.4), state, &opts());
        assert!(!s.alerting);
    }

    #[test]
    fn release_on_zero_or_positive() {
        let state = AlertState { alerting: true };
        let (s, _) = evaluate_alert(Some(0.0), state, &opts());
        assert!(!s.alerting);
    }

    #[test]
    fn missing_keeps_state() {
        let state = AlertState { alerting: true };
        let (s, trigger) = evaluate_alert(None, state, &opts());
        assert!(s.alerting);
        assert!(!trigger);
    }

    #[test]
    fn format_delta() {
        assert_eq!(format_delta_hpa(-2.299999), "-2.3");
        assert_eq!(format_delta_hpa(1.24), "+1.2");
        assert_eq!(format_delta_hpa(0.0), "0.0");
        assert_eq!(format_delta_hpa(-0.04), "0.0");
    }

    #[test]
    fn backoff() {
        assert_eq!(backoff_delay_ms(3_600_000, 0), 3_600_000);
        assert_eq!(backoff_delay_ms(3_600_000, 1), 7_200_000);
        assert_eq!(backoff_delay_ms(3_600_000, 10), 3_600_000 * 16);
    }
}
