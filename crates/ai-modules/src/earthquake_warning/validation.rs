//! validation.ts の移植。受信データの検証と報告判定の純粋関数群。

use super::format::{convert_intensity_to_number, convert_p2p_scale, get_earthquake_magnitude};
use super::types::{
    P2PQuakeEarthquakeData, WolfxEarthquakeData, WolfxEarthquakeListEntry, WolfxTsunamiData,
};

/// P2P の `id` / `_id` を serde で一意に deserialize できる形へ正規化する。
/// `id` が文字列なら `id` を優先して `_id` を除去し、`id` が無く `_id` が
/// 文字列なら `id` へ移す。どちらも文字列でなければ false。
pub fn normalize_p2p_id_fields(value: &mut serde_json::Value) -> bool {
    let Some(obj) = value.as_object_mut() else {
        return false;
    };
    match (obj.get("id").cloned(), obj.get("_id").cloned()) {
        (Some(id), _) if id.is_string() => {
            obj.remove("_id");
            true
        }
        (None, Some(id)) if id.is_string() => {
            obj.remove("_id");
            obj.insert("id".to_string(), id);
            true
        }
        _ => false,
    }
}

/// 必須フィールドと型の検証 (TS parity — validateEarthquakeData)
pub fn validate_earthquake_data(data: &serde_json::Value) -> bool {
    let Some(record) = data.as_object() else {
        return false;
    };
    const REQUIRED: [&str; 9] = [
        "type",
        "EventID",
        "AnnouncedTime",
        "Hypocenter",
        "Latitude",
        "Longitude",
        "Serial",
        "Depth",
        "MaxIntensity",
    ];
    for field in REQUIRED {
        if !record.contains_key(field) {
            return false;
        }
    }

    if !record["EventID"].is_string()
        || !record["Hypocenter"].is_string()
        || !record["MaxIntensity"].is_string()
        || !record["Serial"].is_number()
    {
        return false;
    }
    // 空の EventID は全 EEW が同一イベントに集約されてしまうため拒否する。
    if record["EventID"]
        .as_str()
        .is_none_or(|s| s.trim().is_empty())
    {
        return false;
    }

    let magnitude = record.get("Magnitude").or_else(|| record.get("Magunitude"));
    let magnitude_valid = magnitude
        .and_then(serde_json::Value::as_f64)
        .is_some_and(f64::is_finite);
    let lat_valid = record["Latitude"].as_f64().is_some();
    let lon_valid = record["Longitude"].as_f64().is_some();
    let depth_valid = record["Depth"].as_f64().is_some();

    magnitude_valid && lat_valid && lon_valid && depth_valid
}

/// P2P 津波データの検証 (TS parity)
pub fn validate_tsunami_data(data: &serde_json::Value) -> bool {
    let Some(obj) = data.as_object() else {
        return false;
    };
    if !obj
        .get("id")
        .or_else(|| obj.get("_id"))
        .is_some_and(serde_json::Value::is_string)
    {
        return false;
    }
    if obj.get("code").and_then(serde_json::Value::as_i64) != Some(552) {
        return false;
    }
    if !obj.get("time").is_some_and(serde_json::Value::is_string) {
        return false;
    }
    if !obj
        .get("cancelled")
        .is_some_and(serde_json::Value::is_boolean)
    {
        return false;
    }
    let Some(issue) = obj.get("issue").and_then(|v| v.as_object()) else {
        return false;
    };
    if !issue.get("time").is_some_and(serde_json::Value::is_string)
        || !issue.get("type").is_some_and(serde_json::Value::is_string)
    {
        return false;
    }
    if let Some(areas) = obj.get("areas") {
        if !areas.is_array() {
            return false;
        }
    }
    true
}

/// P2P 地震データの検証 (TS parity)
pub fn validate_p2p_quake_earthquake_data(data: &serde_json::Value) -> bool {
    let Some(obj) = data.as_object() else {
        return false;
    };
    if !obj
        .get("id")
        .or_else(|| obj.get("_id"))
        .is_some_and(serde_json::Value::is_string)
        || obj.get("code").and_then(serde_json::Value::as_i64) != Some(551)
    {
        return false;
    }
    let Some(issue) = obj.get("issue").and_then(|v| v.as_object()) else {
        return false;
    };
    if !issue.get("time").is_some_and(serde_json::Value::is_string)
        || !issue.get("type").is_some_and(serde_json::Value::is_string)
    {
        return false;
    }
    let Some(eq) = obj.get("earthquake").and_then(|v| v.as_object()) else {
        return false;
    };
    if !eq.get("time").is_some_and(serde_json::Value::is_string)
        || !eq.get("maxScale").is_some_and(serde_json::Value::is_number)
    {
        return false;
    }
    // 震源欄の検証 — ただし震度速報 (ScalePrompt) は発表時点で震源未確定のため
    // P2P 仕様上 hypocenter 自体が省略されうる。その場合も速報として有効とする
    let is_scaleprompt = issue
        .get("type")
        .and_then(|v| v.as_str())
        .is_some_and(|t| t == "ScalePrompt");
    if !is_scaleprompt {
        let Some(hypo) = eq.get("hypocenter").and_then(|v| v.as_object()) else {
            return false;
        };
        if !hypo.get("name").is_some_and(serde_json::Value::is_string)
            || !hypo.get("depth").is_some_and(serde_json::Value::is_number)
            || !hypo
                .get("latitude")
                .is_some_and(serde_json::Value::is_number)
            || !hypo
                .get("longitude")
                .is_some_and(serde_json::Value::is_number)
            || !hypo
                .get("magnitude")
                .is_some_and(serde_json::Value::is_number)
        {
            return false;
        }
    }
    if let Some(points) = obj.get("points") {
        if !points.is_array() {
            return false;
        }
    }
    true
}

pub struct ReportThreshold {
    /// これ未満の震度は報告しない
    pub min_intensity: i64,
    /// 震度4未満の場合に要求するマグニチュード
    pub min_magnitude_for_weak: f64,
}

pub fn should_report_p2p_quake_earthquake(
    data: &P2PQuakeEarthquakeData,
    threshold: &ReportThreshold,
) -> bool {
    let Some(eq) = &data.earthquake else {
        return false;
    };
    let intensity_value = convert_intensity_to_number(&convert_p2p_scale(eq.max_scale));
    if intensity_value < threshold.min_intensity {
        return false;
    }
    let magnitude = eq.hypocenter.as_ref().map_or(f64::NAN, |h| h.magnitude);
    !(intensity_value < 4 && magnitude.is_finite() && magnitude < threshold.min_magnitude_for_weak)
}

pub fn should_report_earthquake(data: &WolfxEarthquakeData, threshold: &ReportThreshold) -> bool {
    let intensity_value = convert_intensity_to_number(&data.max_intensity);
    if intensity_value < threshold.min_intensity {
        return false;
    }
    if intensity_value < 4 && get_earthquake_magnitude(data) < threshold.min_magnitude_for_weak {
        return false;
    }
    true
}

/// 確定済み地震情報を単独ノートとして報告するか (TS parity)
pub fn should_report_earthquake_info(
    entry: &WolfxEarthquakeListEntry,
    threshold: &ReportThreshold,
) -> bool {
    let intensity_value = convert_intensity_to_number(&entry.shindo);
    if intensity_value < threshold.min_intensity {
        return false;
    }
    let magnitude: f64 = entry.magnitude.parse().unwrap_or(f64::NAN);
    !(intensity_value < 4 && magnitude.is_finite() && magnitude < threshold.min_magnitude_for_weak)
}

/// 分+震源地のキー (TS parity — 数字以外を除去して先頭12桁)
pub fn earthquake_minute_location_key(time: &str, location: &str) -> String {
    let digits: String = time.chars().filter(char::is_ascii_digit).collect();
    let minute: String = digits.chars().take(12).collect();
    format!("{minute}|{location}")
}

pub fn validate_wolfx_special_eq_data(data: &serde_json::Value) -> bool {
    if !data.is_object() {
        return false;
    }
    if let Some(reports) = data.get("reports") {
        if !reports.is_array() {
            return false;
        }
    }
    true
}

pub fn validate_wolfx_tsunami_data(data: &serde_json::Value) -> bool {
    let Some(obj) = data.as_object() else {
        return false;
    };
    if !obj.get("status").is_some_and(serde_json::Value::is_string) {
        return false;
    }
    if let Some(trusted) = obj.get("trusted") {
        if !trusted.is_boolean() {
            return false;
        }
    }
    if let Some(valid_until) = obj.get("validUntil") {
        if !valid_until.is_null() && !valid_until.is_string() {
            return false;
        }
    }
    if let Some(areas) = obj.get("areas") {
        if !areas.is_array() {
            return false;
        }
    }
    if let Some(observations) = obj.get("observations") {
        if !observations.is_array() {
            return false;
        }
    }
    true
}

/// trusted かつ validUntil が未来か (TS parity)
pub fn is_trusted_wolfx_tsunami(data: &WolfxTsunamiData, now_ms: i64) -> bool {
    if data.trusted != Some(true) {
        return false;
    }
    let Some(valid_until) = &data.valid_until else {
        return false;
    };
    chrono::DateTime::parse_from_rfc3339(valid_until).is_ok_and(|dt| dt.timestamp_millis() > now_ms)
}

pub fn is_reportable_wolfx_tsunami(data: &WolfxTsunamiData) -> bool {
    matches!(data.status.as_str(), "active" | "forecast_only" | "cleared")
}

/// 署名 — validUntil は揺れるため除く (TS parity)。
/// struct は Serialize を持たないため受信 JSON (raw) から構築する
pub fn wolfx_tsunami_signature(raw: &serde_json::Value) -> String {
    let mut report = raw
        .get("report")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    if let Some(obj) = report.as_object_mut() {
        obj.remove("validUntil");
    }
    serde_json::json!([
        raw.get("status")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        report,
        raw.get("areas")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([])),
        raw.get("observations")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([])),
        raw.get("comments")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({})),
        raw.get("text")
            .cloned()
            .unwrap_or_else(|| serde_json::json!("")),
    ])
    .to_string()
}

pub fn wolfx_tsunami_event_key(data: &WolfxTsunamiData) -> String {
    let key = data
        .report
        .as_ref()
        .and_then(|r| r.event_ids.as_ref().and_then(|ids| ids.first()).cloned())
        .or_else(|| data.report.as_ref().and_then(|r| r.id.clone()));
    match key {
        Some(k) if !k.trim().is_empty() => k,
        // id 欠落時に全件 "unknown" へ集約すると別事象が同一スレッドに
        // 誤リンクされるため、title+time の複合キーにフォールバックする
        _ => {
            let (title, time) = data
                .report
                .as_ref()
                .map_or((None, None), |r| (r.title.clone(), r.time.clone()));
            match (title, time) {
                (Some(t), Some(tm)) => format!("composite:{t}:{tm}"),
                (Some(t), None) => format!("composite:{t}"),
                _ => "unknown".to_string(),
            }
        }
    }
}

pub fn validate_earthquake_list_entry(data: &serde_json::Value) -> bool {
    let Some(obj) = data.as_object() else {
        return false;
    };
    let non_empty_str = |key: &str| {
        obj.get(key)
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty())
    };
    non_empty_str("Title")
        && non_empty_str("EventID")
        && obj.get("time").is_some_and(serde_json::Value::is_string)
        && obj
            .get("time_full")
            .is_some_and(serde_json::Value::is_string)
        && obj
            .get("location")
            .is_some_and(serde_json::Value::is_string)
        && obj
            .get("magnitude")
            .is_some_and(serde_json::Value::is_string)
        && obj.get("shindo").is_some_and(serde_json::Value::is_string)
        && obj.get("depth").is_some_and(serde_json::Value::is_string)
        && obj
            .get("latitude")
            .is_some_and(serde_json::Value::is_string)
        && obj
            .get("longitude")
            .is_some_and(serde_json::Value::is_string)
        && obj.get("info").is_some_and(serde_json::Value::is_string)
}

/// No1〜No50 を数値順に抽出 (TS parity)
pub fn extract_earthquake_list_entries(data: &serde_json::Value) -> Vec<WolfxEarthquakeListEntry> {
    let Some(obj) = data.as_object() else {
        return Vec::new();
    };
    let re = regex::Regex::new(r"^No\d+$").unwrap();
    let mut keys: Vec<&String> = obj.keys().filter(|k| re.is_match(k)).collect();
    keys.sort_by_key(|k| k[2..].parse::<i64>().unwrap_or(0));
    keys.iter()
        .filter_map(|k| obj.get(*k))
        .filter(|v| validate_earthquake_list_entry(v))
        .filter_map(|v| serde_json::from_value(v.clone()).ok())
        .collect()
}

pub fn earthquake_info_signature(entry: &WolfxEarthquakeListEntry) -> String {
    serde_json::json!([
        entry.title,
        entry.time_full,
        entry.location,
        entry.magnitude,
        entry.shindo,
        entry.depth,
        entry.latitude,
        entry.longitude,
        entry.info,
    ])
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::earthquake_warning::types::P2PQuakeTsunamiData;

    #[test]
    fn minute_location_key() {
        assert_eq!(
            earthquake_minute_location_key("2024/01/01 12:34:56", "test"),
            "202401011234|test"
        );
    }

    #[test]
    fn validate_wolfx_required() {
        let good = serde_json::json!({
            "type": "jma_eq",
            "EventID": "20240101120000",
            "AnnouncedTime": "2024/01/01 12:00:00",
            "Hypocenter": "テスト",
            "Latitude": 35.0,
            "Longitude": 139.0,
            "Serial": 1,
            "Depth": 10,
            "MaxIntensity": "4",
            "Magnitude": 5.0
        });
        assert!(validate_earthquake_data(&good));
        let mut bad = good.clone();
        bad.as_object_mut().unwrap().remove("Hypocenter");
        assert!(!validate_earthquake_data(&bad));
    }

    #[test]
    fn validate_p2p_websocket_underscore_id() {
        let mut value: serde_json::Value = serde_json::from_str(include_str!(
            "../../testdata/quakes/detailscale_chiba_20261221.json"
        ))
        .unwrap();
        let obj = value.as_object_mut().unwrap();
        let id = obj.remove("id").unwrap();
        obj.insert("_id".to_string(), id);

        assert!(validate_p2p_quake_earthquake_data(&value));
        let data: P2PQuakeEarthquakeData = serde_json::from_value(value).unwrap();
        assert_eq!(data.id, "6b28cddf719739069125474d");
    }

    #[test]
    fn validate_p2p_scaleprompt_real_payload() {
        let mut value: serde_json::Value = serde_json::from_str(include_str!(
            "../../testdata/quakes/scaleprompt_chiba_20261221.json"
        ))
        .unwrap();
        let obj = value.as_object_mut().unwrap();
        let id = obj.remove("id").unwrap();
        obj.insert("_id".to_string(), id);
        assert!(validate_p2p_quake_earthquake_data(&value));
        let data: P2PQuakeEarthquakeData = serde_json::from_value(value).unwrap();
        assert_eq!(data.id, "6b28cd75719739069125474b");
    }

    #[test]
    fn normalize_p2p_id_fields_handles_both_and_underscore_only() {
        let mut both: serde_json::Value = serde_json::from_str(include_str!(
            "../../testdata/quakes/detailscale_chiba_20261221.json"
        ))
        .unwrap();
        let original_id = both
            .get("id")
            .and_then(serde_json::Value::as_str)
            .unwrap()
            .to_string();
        both.as_object_mut()
            .unwrap()
            .insert("_id".to_string(), serde_json::json!("ws-id"));
        assert!(normalize_p2p_id_fields(&mut both));
        assert_eq!(
            both.get("id").and_then(serde_json::Value::as_str),
            Some(original_id.as_str())
        );
        assert!(both.get("_id").is_none());
        assert!(validate_p2p_quake_earthquake_data(&both));
        let data: P2PQuakeEarthquakeData = serde_json::from_value(both).unwrap();
        assert_eq!(data.id, original_id);

        let mut underscore = serde_json::json!({
            "_id": "ws-id",
            "code": 551
        });
        assert!(normalize_p2p_id_fields(&mut underscore));
        assert_eq!(
            underscore.get("id").and_then(serde_json::Value::as_str),
            Some("ws-id")
        );
        assert!(underscore.get("_id").is_none());

        let mut neither = serde_json::json!({"code": 551});
        assert!(!normalize_p2p_id_fields(&mut neither));
        let mut invalid_id = serde_json::json!({"id": null, "_id": "ws-id"});
        assert!(!normalize_p2p_id_fields(&mut invalid_id));
    }

    #[test]
    fn validate_and_deserialize_p2p_tsunami_underscore_id() {
        let mut value = serde_json::json!({
            "_id": "tsunami-ws-id",
            "code": 552,
            "time": "2026/12/21 15:54:00",
            "cancelled": false,
            "issue": {"time": "2026/12/21 15:55:00", "type": "Other"}
        });
        assert!(validate_tsunami_data(&value));
        assert!(normalize_p2p_id_fields(&mut value));
        assert!(validate_tsunami_data(&value));
        let data: P2PQuakeTsunamiData = serde_json::from_value(value).unwrap();
        assert_eq!(data.id, "tsunami-ws-id");
    }

    #[test]
    fn extract_entries_sorted() {
        let data = serde_json::json!({
            "No2": {
                "Title": "t", "EventID": "e2", "time": "", "time_full": "",
                "location": "", "magnitude": "", "shindo": "", "depth": "",
                "latitude": "", "longitude": "", "info": ""
            },
            "No1": {
                "Title": "t", "EventID": "e1", "time": "", "time_full": "",
                "location": "", "magnitude": "", "shindo": "", "depth": "",
                "latitude": "", "longitude": "", "info": ""
            }
        });
        let entries = extract_earthquake_list_entries(&data);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].event_id, "e1");
        assert_eq!(entries[1].event_id, "e2");
    }

    #[test]
    fn report_threshold() {
        let data = WolfxEarthquakeData {
            data_type: "jma_eq".into(),
            title: String::new(),
            code_type: String::new(),
            issue: None,
            event_id: "e".into(),
            serial: 1.0,
            announced_time: String::new(),
            origin_time: String::new(),
            hypocenter: String::new(),
            latitude: 0.0,
            longitude: 0.0,
            magnitude: Some(4.0),
            magunitude: None,
            depth: 10.0,
            max_intensity: "3".into(),
            accuracy: None,
            max_int_change: None,
            warn_area: None,
            is_sea: false,
            is_sea_camel: false,
            is_training: false,
            is_assumption: false,
            is_warn: false,
            is_final: false,
            is_cancel: false,
            original_text: String::new(),
        };
        let th = ReportThreshold {
            min_intensity: 3,
            min_magnitude_for_weak: 4.5,
        };
        // 震度3・M4.0 → 弱い地震のM要件 (4.5) を満たさないので報告しない
        assert!(!should_report_earthquake(&data, &th));
        let th2 = ReportThreshold {
            min_intensity: 3,
            min_magnitude_for_weak: 3.5,
        };
        assert!(should_report_earthquake(&data, &th2));
    }
}
