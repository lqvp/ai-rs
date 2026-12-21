//! types.ts の移植。Wolfx/P2PQuake のデータ型。
//! JSON は素直に serde へ落とす。TS の必須/任意の区別は Option で表現する。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WolfxEarthquakeData {
    #[serde(rename = "type", default)]
    pub data_type: String,
    #[serde(rename = "Title", default)]
    pub title: String,
    #[serde(rename = "CodeType", default)]
    pub code_type: String,
    #[serde(rename = "Issue", default)]
    pub issue: Option<WolfxIssue>,
    #[serde(rename = "EventID", default)]
    pub event_id: String,
    #[serde(rename = "Serial", default)]
    pub serial: f64,
    #[serde(rename = "AnnouncedTime", default)]
    pub announced_time: String,
    #[serde(rename = "OriginTime", default)]
    pub origin_time: String,
    #[serde(rename = "Hypocenter", default)]
    pub hypocenter: String,
    #[serde(rename = "Latitude", default)]
    pub latitude: f64,
    #[serde(rename = "Longitude", default)]
    pub longitude: f64,
    /// 推奨フィールド (TS parity)
    #[serde(rename = "Magnitude")]
    pub magnitude: Option<f64>,
    /// Wolfx 互換 (deprecated だが現行はこちらに入る)
    #[serde(rename = "Magunitude")]
    pub magunitude: Option<f64>,
    #[serde(rename = "Depth", default)]
    pub depth: f64,
    #[serde(rename = "MaxIntensity", default)]
    pub max_intensity: String,
    #[serde(rename = "Accuracy", default)]
    pub accuracy: Option<WolfxAccuracy>,
    #[serde(rename = "MaxIntChange")]
    pub max_int_change: Option<WolfxMaxIntChange>,
    #[serde(rename = "WarnArea")]
    pub warn_area: Option<Vec<WolfxWarnArea>>,
    #[serde(default)]
    pub is_sea: bool,
    #[serde(rename = "isSea", default)]
    pub is_sea_camel: bool,
    #[serde(rename = "isTraining", default)]
    pub is_training: bool,
    #[serde(rename = "isAssumption", default)]
    pub is_assumption: bool,
    #[serde(rename = "isWarn", default)]
    pub is_warn: bool,
    #[serde(rename = "isFinal", default)]
    pub is_final: bool,
    #[serde(rename = "isCancel", default)]
    pub is_cancel: bool,
    #[serde(rename = "OriginalText", default)]
    pub original_text: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WolfxIssue {
    #[serde(rename = "Source", default)]
    pub source: String,
    #[serde(rename = "Status", default)]
    pub status: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WolfxAccuracy {
    #[serde(rename = "Epicenter", default)]
    pub epicenter: String,
    #[serde(rename = "Depth", default)]
    pub depth: String,
    #[serde(rename = "Magnitude", default)]
    pub magnitude: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WolfxMaxIntChange {
    #[serde(rename = "String", default)]
    pub string: String,
    #[serde(rename = "Reason", default)]
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WolfxWarnArea {
    #[serde(rename = "Chiiki", default)]
    pub chiiki: String,
    #[serde(rename = "Shindo1", default)]
    pub shindo1: String,
    #[serde(rename = "Shindo2", default)]
    pub shindo2: String,
    #[serde(rename = "Time", default)]
    pub time: String,
    #[serde(rename = "Type", default)]
    pub r#type: String,
    #[serde(rename = "Arrive", default)]
    pub arrive: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HeartbeatData {
    #[serde(rename = "type", default)]
    pub data_type: String,
    #[serde(default)]
    pub ver: i64,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub timestamp: serde_json::Value,
}

/// Wolfx jma_eqlist の各地震情報 (No1〜No50)
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WolfxEarthquakeListEntry {
    #[serde(rename = "Title", default)]
    pub title: String,
    #[serde(rename = "EventID", default)]
    pub event_id: String,
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub time_full: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub magnitude: String,
    #[serde(default)]
    pub shindo: String,
    #[serde(default)]
    pub depth: String,
    #[serde(default)]
    pub latitude: String,
    #[serde(default)]
    pub longitude: String,
    #[serde(default)]
    pub info: String,
    #[serde(default)]
    pub pref: String,
    #[serde(default)]
    pub addr: String,
    #[serde(default)]
    pub scale: i64,
    #[serde(rename = "isArea")]
    pub is_area: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct WolfxSpecialEqReport {
    pub id: Option<String>,
    pub product: Option<String>,
    pub time: Option<String>,
    pub status: Option<String>,
    #[serde(rename = "eventIds")]
    pub event_ids: Option<Vec<String>>,
    pub kind: Option<String>,
    pub code: Option<String>,
    pub label: Option<String>,
    pub title: Option<String>,
    pub text: Option<String>,
    pub notice: Option<String>,
    pub next: Option<String>,
    pub appendix: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WolfxSpecialEqData {
    #[serde(rename = "type")]
    pub data_type: Option<String>,
    pub reports: Option<Vec<WolfxSpecialEqReport>>,
    pub appendices: Option<Vec<String>>,
    pub md5: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct WolfxTsunamiWave {
    pub time: Option<String>,
    pub height: Option<f64>,
    pub text: Option<String>,
    pub condition: Option<String>,
    #[serde(rename = "heightCondition")]
    pub height_condition: Option<String>,
    pub revise: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct WolfxTsunamiStation {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "highTide")]
    pub high_tide: Option<String>,
    #[serde(rename = "firstWave")]
    pub first_wave: Option<WolfxTsunamiWave>,
    #[serde(rename = "maxWave")]
    pub max_wave: Option<WolfxTsunamiWave>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct WolfxTsunamiArea {
    pub code: Option<String>,
    pub name: String,
    pub level: String,
    pub kind: Option<String>,
    #[serde(rename = "previousKind")]
    pub previous_kind: Option<String>,
    #[serde(rename = "firstWave")]
    pub first_wave: Option<WolfxTsunamiWave>,
    #[serde(rename = "maxWave")]
    pub max_wave: Option<WolfxTsunamiWave>,
    pub stations: Option<Vec<WolfxTsunamiStation>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct WolfxTsunamiObservation {
    pub id: Option<String>,
    pub product: Option<String>,
    pub time: Option<String>,
    pub status: Option<String>,
    #[serde(rename = "issuedAt")]
    pub issued_at: Option<String>,
    #[serde(rename = "targetTime")]
    pub target_time: Option<String>,
    pub title: Option<String>,
    pub serial: Option<String>,
    #[serde(rename = "eventIds")]
    pub event_ids: Option<Vec<String>>,
    pub areas: Option<Vec<WolfxTsunamiArea>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct WolfxTsunamiReport {
    pub id: Option<String>,
    pub product: Option<String>,
    pub time: Option<String>,
    pub status: Option<String>,
    #[serde(rename = "issuedAt")]
    pub issued_at: Option<String>,
    pub title: Option<String>,
    #[serde(rename = "validUntil")]
    pub valid_until: Option<String>,
    #[serde(rename = "eventIds")]
    pub event_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct WolfxTsunamiComments {
    pub forecast: Option<String>,
    pub warning: Option<String>,
    #[serde(rename = "freeForm")]
    pub free_form: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct WolfxTsunamiData {
    #[serde(rename = "type")]
    pub data_type: Option<String>,
    pub status: String,
    pub reason: Option<String>,
    pub trusted: Option<bool>,
    #[serde(rename = "validUntil")]
    pub valid_until: Option<String>,
    pub report: Option<WolfxTsunamiReport>,
    pub areas: Option<Vec<WolfxTsunamiArea>>,
    pub observations: Option<Vec<WolfxTsunamiObservation>>,
    pub comments: Option<WolfxTsunamiComments>,
    pub text: Option<String>,
}

// ---- P2PQuake ----

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct P2PIssue {
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub r#type: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub correct: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct P2PHypocenter {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub depth: f64,
    #[serde(default)]
    pub latitude: f64,
    #[serde(default)]
    pub longitude: f64,
    #[serde(default)]
    pub magnitude: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct P2PEarthquake {
    #[serde(default)]
    pub time: String,
    #[serde(rename = "maxScale", default)]
    pub max_scale: i64,
    pub hypocenter: Option<P2PHypocenter>,
    #[serde(rename = "domesticTsunami", default)]
    pub domestic_tsunami: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct P2PPoint {
    #[serde(default)]
    pub pref: String,
    #[serde(default)]
    pub addr: String,
    #[serde(default)]
    pub scale: i64,
    #[serde(rename = "isArea", default)]
    pub is_area: bool,
}

/// P2P 地震情報 (code 551)
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct P2PQuakeEarthquakeData {
    #[serde(default, alias = "_id")]
    pub id: String,
    #[serde(default)]
    pub code: i64,
    #[serde(default)]
    pub time: String,
    pub issue: Option<P2PIssue>,
    pub earthquake: Option<P2PEarthquake>,
    pub points: Option<Vec<P2PPoint>>,
    pub comments: Option<P2PComments>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct P2PComments {
    #[serde(rename = "freeFormComment", default)]
    pub free_form_comment: Option<String>,
}

/// P2P 津波情報 (code 552)
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct P2PQuakeTsunamiData {
    #[serde(default, alias = "_id")]
    pub id: String,
    #[serde(default)]
    pub code: i64,
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub cancelled: bool,
    pub issue: Option<P2PIssue>,
    pub areas: Option<Vec<P2PTsunamiArea>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct P2PTsunamiArea {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub grade: String,
    #[serde(default)]
    pub immediate: bool,
    #[serde(rename = "firstHeight", default)]
    pub first_height: Option<P2PTsunamiFirstHeight>,
    #[serde(rename = "maxHeight", default)]
    pub max_height: Option<P2PTsunamiMaxHeight>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct P2PTsunamiFirstHeight {
    #[serde(default)]
    pub condition: String,
    #[serde(rename = "arrivalTime", default)]
    pub arrival_time: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct P2PTsunamiMaxHeight {
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub value: Option<f64>,
}
