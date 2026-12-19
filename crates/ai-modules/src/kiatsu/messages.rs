//! messages.ts の移植。気圧投稿の文面組み立て (純粋関数)。

use super::pressure_trend::format_delta_hpa;

pub const ATTRIBUTION: &str =
    "気象データ: Open-Meteo（JMA MSM） https://open-meteo.com/ / CC-BY 4.0 https://creativecommons.org/licenses/by/4.0/";

pub fn describe_delta(delta_hpa: f64) -> String {
    format!("直近3時間で {} hPa", format_delta_hpa(delta_hpa))
}

fn normalize_spot(location_name: Option<&str>) -> String {
    location_name.unwrap_or("").trim().to_string()
}

/// 警報投稿の本文 (TS parity — 因果やレベル語彙は書かない)
pub fn build_alert_message(location_name: Option<&str>, delta_hpa: f64) -> String {
    let spot = normalize_spot(location_name);
    let detail = if spot.is_empty() {
        describe_delta(delta_hpa)
    } else {
        format!("{spot}付近、{}", describe_delta(delta_hpa))
    };
    format!("気圧が下がってきています（{detail}）。無理しないでね。\n{ATTRIBUTION}")
}

/// メンション返信本文 (TS parity)
pub fn build_mention_message(
    location_name: Option<&str>,
    delta_hpa: Option<f64>,
    observed_at_local: Option<&str>,
    has_forecast_image: bool,
) -> String {
    let spot = normalize_spot(location_name);
    let hour = observed_at_local.and_then(|s| s.get(11..16));
    let suffix = hour.map(|h| format!("（{h}時点）")).unwrap_or_default();

    if delta_hpa.is_none() {
        if has_forecast_image {
            let prefix = if spot.is_empty() {
                String::new()
            } else {
                format!("{spot}付近の")
            };
            return format!(
                "{prefix}直近3時間の気圧変化は欠測のため計算できませんでした{suffix}。\n{ATTRIBUTION}"
            );
        }
        return "気圧データを取得できませんでした。少し待ってからもう一度話しかけてね。"
            .to_string();
    }

    let delta = delta_hpa.unwrap();
    let subject = if spot.is_empty() {
        "気圧".to_string()
    } else {
        format!("{spot}付近の気圧")
    };
    format!(
        "{subject}は{} 変化しています{suffix}。\n{ATTRIBUTION}",
        describe_delta(delta)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_message() {
        let m = build_alert_message(Some("中央区"), -2.3);
        assert!(m.contains("中央区付近、直近3時間で -2.3 hPa"));
        assert!(m.contains("Open-Meteo"));
    }

    #[test]
    fn mention_null_no_image() {
        let m = build_mention_message(None, None, None, false);
        assert!(m.contains("取得できませんでした"));
    }

    #[test]
    fn mention_null_with_image() {
        let m = build_mention_message(Some("東京"), None, Some("2026-01-01T10:00"), true);
        assert!(m.contains("東京付近の"));
        assert!(m.contains("10:00時点"));
    }
}
