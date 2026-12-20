//! weather モジュール。TS 版 `src/modules/weather/` の移植。
//! Open-Meteo による天気予報: メンション応答 + 毎朝の自動投稿。
//!
//! 降水確率のバケット集約 (T-1〜T時の1時間値を6時間区間の最大値へ)、
//! 3文字未満地名の接尾辞リトライ、WMO コードマップはすべて TS parity。

use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use serde::Deserialize;
use std::sync::Arc;

const FORECAST_URL: &str = "https://api.open-meteo.com/v1/forecast";
const GEOCODING_URL: &str = "https://geocoding-api.open-meteo.com/v1/search";
const REQUEST_TIMEOUT_MS: u64 = 10_000;
const FORECAST_DAYS: usize = 3;
const DATE_LABELS: &[&str] = &["今日", "明日", "明後日"];

/// LLM 向け天気サマリー (TS summarizeForecast parity)
pub fn summarize_forecast(location_name: &str, forecast: &WeatherForecast) -> String {
    let max = forecast
        .temp_max
        .map(|t| format!("{}℃", t.round()))
        .unwrap_or_else(|| "不明".to_string());
    let min = forecast
        .temp_min
        .map(|t| format!("{}℃", t.round()))
        .unwrap_or_else(|| "不明".to_string());
    let rain = match &forecast.rain {
        None => "降水確率データなし".to_string(),
        Some(r) => [
            ("0-6時", r.t00_06),
            ("6-12時", r.t06_12),
            ("12-18時", r.t12_18),
            ("18-24時", r.t18_24),
        ]
        .iter()
        .map(|(label, v)| {
            format!(
                "{}:{}",
                label,
                v.map(|x| format!("{}%", x.round() as i64))
                    .unwrap_or_else(|| "-".to_string())
            )
        })
        .collect::<Vec<_>>()
        .join(", "),
    };
    format!(
        "{}の{}の天気は{}です。最高気温{}、最低気温{}。降水確率は{}です。",
        location_name, forecast.date_label, forecast.weather.description, max, min, rain
    )
}

pub const OPEN_METEO_ATTRIBUTION: &str =
    "Weather data by Open-Meteo.com https://open-meteo.com/ / CC-BY 4.0 https://creativecommons.org/licenses/by/4.0/";

// ---------------- types.ts ----------------

#[derive(Debug, Clone, Copy)]
pub struct WmoInfo {
    pub emoji: &'static str,
    pub description: &'static str,
    pub serif_key: &'static str,
}

pub fn wmo_info(code: i64) -> WmoInfo {
    match code {
        0 => WmoInfo {
            emoji: "☀️",
            description: "快晴",
            serif_key: "sunny",
        },
        1 => WmoInfo {
            emoji: "🌤️",
            description: "晴れ",
            serif_key: "sunny",
        },
        2 => WmoInfo {
            emoji: "⛅",
            description: "一部曇り",
            serif_key: "cloudy",
        },
        3 => WmoInfo {
            emoji: "☁️",
            description: "曇り",
            serif_key: "cloudy",
        },
        45 => WmoInfo {
            emoji: "🌫️",
            description: "霧",
            serif_key: "cloudy",
        },
        48 => WmoInfo {
            emoji: "🌫️",
            description: "霧氷",
            serif_key: "cloudy",
        },
        51 => WmoInfo {
            emoji: "🌦️",
            description: "軽い霧雨",
            serif_key: "rainy",
        },
        53 => WmoInfo {
            emoji: "🌦️",
            description: "霧雨",
            serif_key: "rainy",
        },
        55 => WmoInfo {
            emoji: "🌧️",
            description: "激しい霧雨",
            serif_key: "rainy",
        },
        56 => WmoInfo {
            emoji: "🌨️",
            description: "軽い着氷性の霧雨",
            serif_key: "snowy",
        },
        57 => WmoInfo {
            emoji: "🌨️",
            description: "着氷性の霧雨",
            serif_key: "snowy",
        },
        61 => WmoInfo {
            emoji: "☔",
            description: "小雨",
            serif_key: "rainy",
        },
        63 => WmoInfo {
            emoji: "☔",
            description: "雨",
            serif_key: "rainy",
        },
        65 => WmoInfo {
            emoji: "☔",
            description: "激しい雨",
            serif_key: "rainy",
        },
        66 => WmoInfo {
            emoji: "🌨️",
            description: "軽い着氷性の雨",
            serif_key: "snowy",
        },
        67 => WmoInfo {
            emoji: "🌨️",
            description: "着氷性の雨",
            serif_key: "snowy",
        },
        71 => WmoInfo {
            emoji: "☃️",
            description: "小雪",
            serif_key: "snowy",
        },
        73 => WmoInfo {
            emoji: "☃️",
            description: "雪",
            serif_key: "snowy",
        },
        75 => WmoInfo {
            emoji: "☃️",
            description: "大雪",
            serif_key: "snowy",
        },
        77 => WmoInfo {
            emoji: "❄️",
            description: "霧雪",
            serif_key: "snowy",
        },
        80 => WmoInfo {
            emoji: "☔",
            description: "にわか雨",
            serif_key: "rainy",
        },
        81 => WmoInfo {
            emoji: "☔",
            description: "激しいにわか雨",
            serif_key: "rainy",
        },
        82 => WmoInfo {
            emoji: "☔",
            description: "猛烈なにわか雨",
            serif_key: "rainy",
        },
        85 => WmoInfo {
            emoji: "❄️",
            description: "にわか雪",
            serif_key: "snowy",
        },
        86 => WmoInfo {
            emoji: "❄️",
            description: "激しいにわか雪",
            serif_key: "snowy",
        },
        95 => WmoInfo {
            emoji: "⚡",
            description: "雷雨",
            serif_key: "thunder",
        },
        96 => WmoInfo {
            emoji: "⛈️",
            description: "雷雨（雹）",
            serif_key: "thunder",
        },
        99 => WmoInfo {
            emoji: "⛈️",
            description: "激しい雷雨（雹）",
            serif_key: "thunder",
        },
        _ => WmoInfo {
            emoji: "❓",
            description: "不明",
            serif_key: "other",
        },
    }
}

#[derive(Debug, Clone, Default)]
pub struct RainChance {
    pub t00_06: Option<f64>,
    pub t06_12: Option<f64>,
    pub t12_18: Option<f64>,
    pub t18_24: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct WeatherForecast {
    pub date: String,
    pub date_label: String,
    pub weather: WmoInfo,
    pub temp_max: Option<f64>,
    pub temp_min: Option<f64>,
    pub rain: Option<RainChance>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GeocodingResult {
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
}

// ---------------- api.ts ----------------

#[derive(Deserialize)]
struct ForecastResponse {
    daily: Option<Daily>,
    hourly: Option<HourlyPrecipitation>,
}

#[derive(Deserialize)]
struct Daily {
    time: Vec<String>,
    weathercode: Vec<i64>,
    temperature_2m_max: Vec<Option<f64>>,
    temperature_2m_min: Vec<Option<f64>>,
}

#[derive(Deserialize)]
pub struct HourlyPrecipitation {
    time: Vec<String>,
    precipitation_probability: Vec<Option<f64>>,
}

fn next_day(date: &str) -> String {
    // YYYY-MM-DD の翌日 (月末またぎは chrono で)
    let parsed = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d");
    match parsed {
        Ok(d) => (d + chrono::Duration::days(1))
            .format("%Y-%m-%d")
            .to_string(),
        Err(_) => date.to_string(),
    }
}

/// 時間ごとの降水確率を対象日の6時間区間へ集約 (TS parity: 最大値採用、
/// T-1〜T時の1時間値なので hour-1 ベース、翌日00:00は18-24時台)
pub fn to_rain_chance(hourly: Option<&HourlyPrecipitation>, date: &str) -> Option<RainChance> {
    let hourly = hourly?;
    if hourly.time.is_empty() {
        return None;
    }
    let mut buckets: [Vec<f64>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let next_date = next_day(date);

    for (i, time) in hourly.time.iter().enumerate() {
        let sample_date = &time[..10.min(time.len())];
        let hour: i64 = match time.get(11..13).and_then(|h| h.parse().ok()) {
            Some(h) => h,
            None => continue,
        };
        let bucket = if hour == 0 {
            if sample_date != next_date {
                continue;
            }
            3
        } else if sample_date == date {
            ((hour - 1) / 6) as usize
        } else {
            continue;
        };
        if bucket > 3 {
            continue;
        }
        if let Some(Some(p)) = hourly.precipitation_probability.get(i) {
            buckets[bucket].push(*p);
        }
    }

    if buckets.iter().all(|b| b.is_empty()) {
        return None;
    }
    let max = |v: &Vec<f64>| {
        if v.is_empty() {
            None
        } else {
            v.iter().copied().reduce(f64::max)
        }
    };
    Some(RainChance {
        t00_06: max(&buckets[0]),
        t06_12: max(&buckets[1]),
        t12_18: max(&buckets[2]),
        t18_24: max(&buckets[3]),
    })
}

fn to_forecasts(data: &ForecastResponse) -> Vec<WeatherForecast> {
    let Some(daily) = &data.daily else {
        return Vec::new();
    };
    daily
        .time
        .iter()
        .take(FORECAST_DAYS)
        .enumerate()
        .map(|(index, date)| WeatherForecast {
            date: date.clone(),
            date_label: DATE_LABELS
                .get(index)
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("{index}日後")),
            weather: wmo_info(*daily.weathercode.get(index).unwrap_or(&-1)),
            temp_max: daily.temperature_2m_max.get(index).copied().flatten(),
            temp_min: daily.temperature_2m_min.get(index).copied().flatten(),
            rain: to_rain_chance(data.hourly.as_ref(), date),
        })
        .collect()
}

async fn get_json<T: for<'de> Deserialize<'de>>(
    url: &str,
    params: &[(&str, String)],
) -> anyhow::Result<T> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(REQUEST_TIMEOUT_MS))
        .build()?;
    let res = client.get(url).query(params).send().await?;
    if !res.status().is_success() {
        anyhow::bail!("http {}", res.status());
    }
    Ok(res.json::<T>().await?)
}

/// 地名検索。3文字未満は接尾辞を補って再検索 (TS parity)
pub async fn search_location(query: &str) -> anyhow::Result<Option<GeocodingResult>> {
    let candidates: Vec<String> = if query.chars().count() >= 3 {
        vec![query.to_string()]
    } else {
        vec![
            format!("{query}都"),
            format!("{query}府"),
            format!("{query}県"),
            format!("{query}市"),
        ]
    };
    for name in candidates {
        #[derive(Deserialize)]
        struct GeoResponse {
            results: Option<Vec<GeocodingResult>>,
        }
        let data: GeoResponse = get_json(
            GEOCODING_URL,
            &[
                ("name", name),
                ("count", "1".to_string()),
                ("language", "ja".to_string()),
                ("countryCode", "JP".to_string()),
                ("format", "json".to_string()),
            ],
        )
        .await?;
        if let Some(result) = data.results.and_then(|r| r.into_iter().next()) {
            return Ok(Some(result));
        }
    }
    Ok(None)
}

pub async fn fetch_daily_forecasts(latitude: f64, longitude: f64) -> Vec<WeatherForecast> {
    let result: anyhow::Result<ForecastResponse> = get_json(
        FORECAST_URL,
        &[
            ("latitude", latitude.to_string()),
            ("longitude", longitude.to_string()),
            (
                "daily",
                "weathercode,temperature_2m_max,temperature_2m_min".to_string(),
            ),
            ("hourly", "precipitation_probability".to_string()),
            ("timezone", "auto".to_string()),
            ("forecast_days", (FORECAST_DAYS + 1).to_string()),
        ],
    )
    .await;
    match result {
        Ok(data) => {
            if data.daily.is_none() {
                tracing::warn!("weather: daily missing");
                return Vec::new();
            }
            to_forecasts(&data)
        }
        Err(e) => {
            tracing::warn!(error = %e, "weather: fetch failed");
            Vec::new()
        }
    }
}

// ---------------- format.ts ----------------

const CLOSING_MESSAGES: &[&str] = &[
    "今日も素敵な一日になりますように♪ ✨",
    "良い一日をお過ごしくださいね！ 😊",
    "何か良いことがありますように！ 🍀",
    "頑張ってくださいね！応援しています！ 💪",
    "無理せず、自分のペースでいきましょう。☕",
];

fn rain_color(p: f64) -> &'static str {
    if p == 0.0 {
        "32cd32"
    } else if p <= 20.0 {
        "6495ed"
    } else if p <= 50.0 {
        "ffa500"
    } else {
        "ff4500"
    }
}

fn mfm_bold(s: &str) -> String {
    format!("**{s}**")
}

fn mfm_color(s: &str, hex: &str) -> String {
    format!("$[fg.color={hex} {s}]")
}

fn fmt_temp(v: Option<f64>) -> String {
    v.map(|t| format!("{}℃", t.round() as i64))
        .unwrap_or_else(|| "?".to_string())
}

fn format_temp_block(forecast: &WeatherForecast) -> String {
    let max = mfm_color(&fmt_temp(forecast.temp_max), "ff4500");
    let min = mfm_color(&fmt_temp(forecast.temp_min), "4169e1");
    format!("🌡️ {}\n最高: {max}\n最低: {min}", mfm_bold("気温"))
}

fn format_rain_block(rain: &RainChance) -> String {
    let rows: Vec<String> = [
        ("0-6時", rain.t00_06),
        ("6-12時", rain.t06_12),
        ("12-18時", rain.t12_18),
        ("18-24時", rain.t18_24),
    ]
    .iter()
    .map(|(label, value)| {
        let (text, color) = match value {
            None => ("-".to_string(), "777777"),
            Some(v) => (format!("{}%", v), rain_color(*v)),
        };
        format!("{label}:{}", mfm_color(&text, color))
    })
    .collect();
    format!("☔ {}\n{}", mfm_bold("降水確率"), rows.join("\n"))
}

pub fn format_weather_to_mfm(place: &str, forecast: &WeatherForecast, greeting: &str) -> String {
    let title = format!("{}の{}の天気", place, forecast.date_label);
    let mut body = format!(
        "<center>\n{} {}\n---\n{}の天気は「{}」みたいですよ！\n\n",
        mfm_bold(&title),
        forecast.weather.emoji,
        forecast.date_label,
        mfm_bold(forecast.weather.description),
    );

    if forecast.temp_max.is_some() || forecast.temp_min.is_some() {
        body += &format!("{}\n\n", format_temp_block(forecast));
    } else {
        // serifs.weather.noTemp
        body += "今日は気温データがありませんでした。ごめんなさい…\n\n";
    }

    if let Some(rain) = &forecast.rain {
        body += &format!("{}\n\n", format_rain_block(rain));
    }

    body += "---\n</center>\n";
    if !greeting.is_empty() {
        body += &format!("{greeting}\n");
    }
    use rand::Rng;
    let idx = rand::rng().random_range(0..CLOSING_MESSAGES.len());
    body += CLOSING_MESSAGES[idx];
    body += &format!("\n{OPEN_METEO_ATTRIBUTION}");
    body
}

// ---------------- index.ts ----------------

fn normalize_date_label(day_input: Option<&str>) -> &'static str {
    match day_input {
        None => "今日",
        Some(d) if d == "明日" || d == "あした" => "明日",
        Some(d) if d == "明後日" || d == "あさって" => "明後日",
        Some(_) => "今日",
    }
}

fn weather_config_str(ctx: &ModuleContext, key: &str) -> Option<String> {
    ctx.runtime
        .config
        .weather
        .as_ref()
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

fn weather_config_i64(ctx: &ModuleContext, key: &str) -> Option<i64> {
    ctx.runtime
        .config
        .weather
        .as_ref()
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_integer())
}

fn default_place(ctx: &ModuleContext) -> String {
    weather_config_str(ctx, "place").unwrap_or_else(|| "東京都".to_string())
}

fn default_post_hour(ctx: &ModuleContext) -> i64 {
    weather_config_i64(ctx, "postHour").unwrap_or(7)
}

#[allow(clippy::large_enum_variant)]
pub enum Lookup {
    Ok {
        location: GeocodingResult,
        forecast: WeatherForecast,
    },
    NotFound,
    Error,
}

pub struct WeatherModule;

impl WeatherModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    pub async fn lookup(place: &str, date_label: &str) -> Lookup {
        let location = match search_location(place).await {
            Ok(Some(l)) => l,
            Ok(None) => return Lookup::NotFound,
            Err(e) => {
                tracing::warn!(error = %e, "weather: geocoding failed");
                return Lookup::Error;
            }
        };
        let forecasts = fetch_daily_forecasts(location.latitude, location.longitude).await;
        let forecast = forecasts.into_iter().find(|f| f.date_label == date_label);
        match forecast {
            Some(f) => Lookup::Ok {
                location,
                forecast: f,
            },
            None => Lookup::Error,
        }
    }

    async fn post_auto_note(ctx: &ModuleContext) {
        let place = default_place(ctx);
        let location = match search_location(&place).await {
            Ok(Some(l)) => l,
            _ => {
                tracing::info!("weather: auto-note location not found");
                return;
            }
        };
        let forecasts = fetch_daily_forecasts(location.latitude, location.longitude).await;
        let Some(today) = forecasts.into_iter().next() else {
            return;
        };
        let greeting = ctx.runtime.serifs.get(
            &format!("weather.autoNote.{}", today.weather.serif_key),
            &[],
        );
        let text = format_weather_to_mfm(&location.name, &today, &greeting);
        if let Err(e) = ctx
            .runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(text),
                ..Default::default()
            })
            .await
        {
            tracing::warn!(error = %e, "weather: auto-note failed");
        }
    }
}

/// 初回投稿のターゲット時刻 (UNIX ms)。TS parity: postHour は初期時刻の
/// 計算にだけ使い、以降は 24h 刻みで進める。hour >= 24 や負値は
/// TS の Date.UTC と同じく日付繰り上げ/繰り下げで正規化される
fn initial_post_target_ms(ctx: &ModuleContext) -> i64 {
    let hour = default_post_hour(ctx);
    let now = chrono::Utc::now().with_timezone(&chrono_tz::Asia::Tokyo);
    let day_carry = hour.div_euclid(24);
    let hour_of_day = hour.rem_euclid(24) as u32;
    let mut target = now
        .date_naive()
        .and_hms_opt(hour_of_day, 0, 0)
        .unwrap_or_else(|| now.date_naive().and_hms_opt(0, 0, 0).unwrap())
        .and_local_timezone(chrono_tz::Asia::Tokyo)
        .unwrap()
        + chrono::Duration::days(day_carry);
    if target <= now {
        target += chrono::Duration::days(1);
    }
    target.timestamp_millis()
}

#[async_trait]
impl Module for WeatherModule {
    fn name(&self) -> &'static str {
        "weather"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        // 次回の postHour:00 (JST) まで待ってから日次実行 (TS parity)
        let initial_target = initial_post_target_ms(ctx);
        // once API はないので spawn 内で sleep → 初回実行 → 24h ループ。
        // tokio の interval は初回即時発火するため every 登録だと
        // 初回と重複してしまう (TS の every は初回も interval 後)
        // TS parity: 初回時刻は postHour から計算し、以降は正確に 24h 刻み
        // で進める。投稿処理にかかる時間でドリフトしないよう、
        // ターゲット時刻をエポックで保持して毎回 24h 加算する
        ctx.spawn({
            let ctx2 = ctx.clone();
            async move {
                let mut target_ms = initial_target;
                loop {
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    let wait_ms = (target_ms - now_ms).max(0) as u64;
                    tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
                    Self::post_auto_note(&ctx2).await;
                    target_ms += 86_400_000;
                }
            }
        });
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
        // オーケストレーターゲート (TS parity) — full mode では mention 応答しない。
        // orchestrator 有効時は anchored canonical パターンのみ受理する
        let canonical_re = regex::Regex::new(
            r"^(?:天気予報|天気|てんき)(?:[\s　]+(今日|明日|明後日|あした|あさって))?(?:[\s　]+([\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}a-zA-Z0-9]+))?$",
        )
        .unwrap();
        let extracted = crate::util::extracted_text(text);
        let canonical_caps = canonical_re.captures(extracted.trim());
        if !crate::util::passes_orchestrator_gate(
            &ctx.runtime.config,
            &extracted,
            canonical_caps.is_some(),
        ) {
            return Ok(MentionResult::Pass);
        }
        let loose_re = regex::Regex::new(
            r"(?:天気予報|天気|てんき)[\s　]*(今日|明日|明後日|あした|あさって)?[\s　]*([\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}a-zA-Z0-9]+)?",
        )
        .unwrap();
        // orchestrator 有効時は canonical、無効時は loose (TS parity)
        let use_canonical = crate::util::is_orchestrator_enabled(&ctx.runtime.config);
        let caps = if use_canonical {
            canonical_caps
        } else {
            loose_re.captures(text)
        };
        let Some(caps) = caps else {
            return Ok(MentionResult::Pass);
        };

        let date_label = normalize_date_label(caps.get(1).map(|m| m.as_str().trim()));
        let place = caps
            .get(2)
            .map(|m| m.as_str().trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default_place(ctx));

        match Self::lookup(&place, date_label).await {
            Lookup::NotFound => {
                let reply = ctx
                    .runtime
                    .serifs
                    .get("weather.notFound", &[("place", &place)]);
                crate::util::reply_note(ctx, msg, reply, None).await?;
                Ok(MentionResult::handled_with_reaction("❌"))
            }
            Lookup::Error => {
                let reply = ctx.runtime.serifs.get("weather.fetchError", &[]);
                crate::util::reply_note(ctx, msg, reply, None).await?;
                Ok(MentionResult::handled_with_reaction("❌"))
            }
            Lookup::Ok { location, forecast } => {
                let emoji = forecast.weather.emoji.to_string();
                let text = format_weather_to_mfm(&location.name, &forecast, "");
                crate::util::reply_note(ctx, msg, text, None).await?;
                Ok(MentionResult::handled_with_reaction(emoji))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rain_chance_buckets() {
        // 対象日 2026-01-10: 1時→T00_06, 8時→T06_12, 翌0時→T18_24
        let hourly = HourlyPrecipitation {
            time: vec![
                "2026-01-10T01:00".to_string(),
                "2026-01-10T08:00".to_string(),
                "2026-01-10T15:00".to_string(),
                "2026-01-11T00:00".to_string(),
            ],
            precipitation_probability: vec![Some(10.0), Some(40.0), Some(70.0), Some(90.0)],
        };
        let rc = to_rain_chance(Some(&hourly), "2026-01-10").unwrap();
        assert_eq!(rc.t00_06, Some(10.0));
        assert_eq!(rc.t06_12, Some(40.0));
        assert_eq!(rc.t12_18, Some(70.0));
        assert_eq!(rc.t18_24, Some(90.0));
    }

    #[test]
    fn rain_chance_max_wins() {
        let hourly = HourlyPrecipitation {
            time: vec![
                "2026-01-10T02:00".to_string(),
                "2026-01-10T03:00".to_string(),
            ],
            precipitation_probability: vec![Some(10.0), Some(50.0)],
        };
        let rc = to_rain_chance(Some(&hourly), "2026-01-10").unwrap();
        assert_eq!(rc.t00_06, Some(50.0));
    }

    #[test]
    fn date_label_normalize() {
        assert_eq!(normalize_date_label(None), "今日");
        assert_eq!(normalize_date_label(Some("あした")), "明日");
        assert_eq!(normalize_date_label(Some("あさって")), "明後日");
        assert_eq!(normalize_date_label(Some("xyz")), "今日");
    }

    #[test]
    fn mfm_format_smoke() {
        let f = WeatherForecast {
            date: "2026-01-10".to_string(),
            date_label: "今日".to_string(),
            weather: wmo_info(1),
            temp_max: Some(12.3),
            temp_min: Some(3.7),
            rain: Some(RainChance {
                t00_06: Some(0.0),
                t06_12: Some(30.0),
                t12_18: None,
                t18_24: Some(80.0),
            }),
        };
        let out = format_weather_to_mfm("東京", &f, "");
        assert!(out.contains("東京の今日の天気"));
        assert!(out.contains("晴れ"));
        assert!(out.contains("12℃"));
        assert!(out.contains("Open-Meteo"));
    }
}
