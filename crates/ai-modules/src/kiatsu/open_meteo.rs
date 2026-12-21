//! open-meteo.ts の移植。気圧モジュール用の Open-Meteo 取得層。
//! MSM (jma_msm) 固定・past 1 日・4 日の時間別気圧/気温/天気コード。

use serde::Deserialize;

pub const OPEN_METEO_FORECAST_URL: &str = "https://api.open-meteo.com/v1/forecast";
const HOURLY_FIELDS: &str = "pressure_msl,temperature_2m,weather_code";
const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const DEFAULT_PAST_DAYS: i64 = 1;
pub const DEFAULT_FORECAST_DAYS: i64 = 4;

#[derive(Debug, Clone)]
pub struct HourlyPoint {
    /// 地点のローカル時刻 `YYYY-MM-DDTHH:mm` (分は常に :00)
    pub time_local: String,
    pub pressure_msl: Option<f64>,
    pub temperature_c: Option<f64>,
    pub weather_code: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct HourlyForecast {
    pub latitude: f64,
    pub longitude: f64,
    pub elevation_m: Option<f64>,
    pub hours: Vec<HourlyPoint>,
}

#[derive(Deserialize)]
pub struct ForecastPayload {
    latitude: Option<f64>,
    longitude: Option<f64>,
    elevation: Option<f64>,
    hourly: Option<HourlyPayload>,
}

#[derive(Deserialize)]
pub struct HourlyPayload {
    time: Option<Vec<String>>,
    pressure_msl: Option<Vec<Option<f64>>>,
    temperature_2m: Option<Vec<Option<f64>>>,
    weather_code: Option<Vec<Option<f64>>>,
}

/// レスポンスを検証して正規化 (TS parity — 系列長の不一致はエラー)
pub fn parse_forecast(payload: &ForecastPayload) -> Result<HourlyForecast, String> {
    let latitude = payload
        .latitude
        .filter(|v| v.is_finite())
        .ok_or("Open-Meteo: latitude is missing or not a number")?;
    let longitude = payload
        .longitude
        .filter(|v| v.is_finite())
        .ok_or("Open-Meteo: longitude is missing or not a number")?;

    let hourly = payload
        .hourly
        .as_ref()
        .ok_or("Open-Meteo: hourly is missing")?;
    let time = hourly
        .time
        .as_ref()
        .filter(|t| !t.is_empty())
        .ok_or("Open-Meteo: hourly.time is missing")?;

    fn assert_same_length<'a, T>(
        name: &str,
        series: &'a Option<Vec<T>>,
        expected: usize,
    ) -> Result<&'a Vec<T>, String> {
        let s = series.as_ref().ok_or(format!(
            "Open-Meteo: hourly.{name} is missing but hourly.time has {expected} entries"
        ))?;
        if s.len() != expected {
            return Err(format!(
                "Open-Meteo: hourly.{name} length {} does not match hourly.time length {expected}",
                s.len()
            ));
        }
        Ok(s)
    }

    let pressure = assert_same_length("pressure_msl", &hourly.pressure_msl, time.len())?;
    let temperature = assert_same_length("temperature_2m", &hourly.temperature_2m, time.len())?;
    let weather_code = assert_same_length("weather_code", &hourly.weather_code, time.len())?;

    let hours: Vec<HourlyPoint> = time
        .iter()
        .enumerate()
        .map(|(i, time_local)| HourlyPoint {
            time_local: time_local.clone(),
            pressure_msl: pressure.get(i).copied().flatten().filter(|v| v.is_finite()),
            temperature_c: temperature
                .get(i)
                .copied()
                .flatten()
                .filter(|v| v.is_finite()),
            weather_code: weather_code
                .get(i)
                .copied()
                .flatten()
                .filter(|v| v.is_finite()),
        })
        .collect();

    Ok(HourlyForecast {
        latitude,
        longitude,
        elevation_m: payload.elevation.filter(|v| v.is_finite()),
        hours,
    })
}

#[derive(Debug, Clone)]
pub struct OpenMeteoOptions {
    pub latitude: f64,
    pub longitude: f64,
    pub timeout_ms: Option<u64>,
    pub past_days: Option<i64>,
    pub forecast_days: Option<i64>,
}

/// クエリ組み立て (TS parity — timezone 固定・jma_msm 固定)
pub fn build_query(options: &OpenMeteoOptions) -> Vec<(String, String)> {
    vec![
        ("latitude".into(), options.latitude.to_string()),
        ("longitude".into(), options.longitude.to_string()),
        ("hourly".into(), HOURLY_FIELDS.into()),
        ("timezone".into(), "Asia/Tokyo".into()),
        ("models".into(), "jma_msm".into()),
        (
            "past_days".into(),
            options.past_days.unwrap_or(DEFAULT_PAST_DAYS).to_string(),
        ),
        (
            "forecast_days".into(),
            options
                .forecast_days
                .unwrap_or(DEFAULT_FORECAST_DAYS)
                .to_string(),
        ),
    ]
}

/// 予報を取得して正規化する。エラーは Err(String) で返す
pub async fn fetch_forecast(options: &OpenMeteoOptions) -> Result<HourlyForecast, String> {
    let client = ai_misskey::bundled_roots_client_builder()
        .timeout(std::time::Duration::from_millis(
            options.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS),
        ))
        .build()
        .map_err(|e| e.to_string())?;
    let res = client
        .get(OPEN_METEO_FORECAST_URL)
        .query(&build_query(options))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("Open-Meteo: http {}", res.status()));
    }
    let payload = res
        .json::<ForecastPayload>()
        .await
        .map_err(|e| e.to_string())?;
    parse_forecast(&payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_shape() {
        let q = build_query(&OpenMeteoOptions {
            latitude: 35.6,
            longitude: 139.7,
            timeout_ms: None,
            past_days: None,
            forecast_days: None,
        });
        assert!(q.iter().any(|(k, v)| k == "models" && v == "jma_msm"));
        assert!(q.iter().any(|(k, v)| k == "timezone" && v == "Asia/Tokyo"));
        assert!(q.iter().any(|(k, v)| k == "past_days" && v == "1"));
    }
}
