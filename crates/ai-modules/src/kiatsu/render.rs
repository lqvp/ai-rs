//! render-kiatsu.ts の移植。気圧予報表の PNG 描画。
//! レイアウト値 (padding/colWidth/row heights) はすべて TS parity。
//!
//! 天気記号は同梱フォント収録の BMP 文字 (☀☁☂☃≡・) に限定し、
//! 雷だけベクター描画するのも TS parity。

use super::open_meteo::{HourlyForecast, HourlyPoint};
use super::pressure_trend::{format_delta_hpa, COMPARISON_EPSILON};
use ai_render::Canvas;

const DEFAULT_MAX_COLUMNS: usize = 12;
const DEFAULT_THRESHOLD_HPA: f64 = -2.0;
const MS_PER_DAY: i64 = 86_400_000;

#[derive(Default)]
pub struct RenderKiatsuOptions {
    pub max_columns: Option<usize>,
    pub location_name: Option<String>,
    /// 描画時点のローカル時刻 `YYYY-MM-DDTHH:00`
    pub now_local: Option<String>,
    pub start_index: Option<usize>,
    pub threshold_hpa: Option<f64>,
    /// 画像の取得時刻 `YYYY-MM-DDTHH:mm`
    pub fetched_at_local: Option<String>,
}

struct ForecastColumn {
    day_label: Option<String>,
    hour: Option<i64>,
    absolute_index: Option<usize>,
    point: Option<HourlyPoint>,
    is_missing: bool,
}

struct DropStyle {
    background: &'static str,
    foreground: &'static str,
}

struct ParsedHourlyTime {
    day_index: i64,
    hour: i64,
}

struct WeatherDisplay {
    symbol: &'static str,
    label: &'static str,
}

fn weather_display_by_serif_key(key: &str) -> WeatherDisplay {
    match key {
        "sunny" => WeatherDisplay {
            symbol: "☀",
            label: "晴",
        },
        "cloudy" => WeatherDisplay {
            symbol: "☁",
            label: "曇",
        },
        "rainy" => WeatherDisplay {
            symbol: "☂",
            label: "雨",
        },
        "snowy" => WeatherDisplay {
            symbol: "☃",
            label: "雪",
        },
        "thunder" => WeatherDisplay {
            symbol: "thunder-vector",
            label: "雷",
        },
        _ => WeatherDisplay {
            symbol: "・",
            label: "不明",
        },
    }
}

fn parse_hourly_time(time_local: &str) -> Option<ParsedHourlyTime> {
    // `YYYY-MM-DDTHH` の先頭部だけ読む (TS の TIME_LOCAL_PATTERN parity)
    let re = regex::Regex::new(r"^(\d{4})-(\d{2})-(\d{2})T(\d{2})").unwrap();
    let caps = re.captures(time_local)?;
    let year: i64 = caps.get(1)?.as_str().parse().ok()?;
    let month: i64 = caps.get(2)?.as_str().parse().ok()?;
    let day: i64 = caps.get(3)?.as_str().parse().ok()?;
    let hour: i64 = caps.get(4)?.as_str().parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 {
        return None;
    }
    let date = chrono::NaiveDate::from_ymd_opt(year as i32, month as u32, day as u32)?;
    let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1)?;
    let day_index = (date - epoch).num_milliseconds() / MS_PER_DAY;
    Some(ParsedHourlyTime { day_index, hour })
}

fn format_day_label(day_offset: i64) -> String {
    match day_offset {
        0 => "今日".to_string(),
        1 => "明日".to_string(),
        2 => "明後日".to_string(),
        -1 => "昨日".to_string(),
        d if d > 2 => format!("{d}日後"),
        d => format!("{}日前", -d),
    }
}

fn is_point_missing(point: Option<&HourlyPoint>) -> bool {
    let Some(p) = point else { return true };
    p.pressure_msl.is_none() && p.temperature_c.is_none() && p.weather_code.is_none()
}

fn build_forecast_columns(
    hours: &[HourlyPoint],
    max_columns: usize,
    start_index: usize,
    base: Option<&ParsedHourlyTime>,
) -> Vec<ForecastColumn> {
    let start_point = hours.get(start_index);
    let start_owned;
    let start = match base {
        Some(b) => Some(b),
        None => {
            start_owned = start_point.and_then(|p| parse_hourly_time(&p.time_local));
            start_owned.as_ref()
        }
    };

    let mut columns = Vec::new();
    for i in 0..max_columns {
        let absolute_index = start_index + i;
        let point = hours.get(absolute_index);
        let Some(point) = point else {
            columns.push(ForecastColumn {
                day_label: None,
                hour: None,
                absolute_index: None,
                point: None,
                is_missing: true,
            });
            continue;
        };

        let parsed = parse_hourly_time(&point.time_local);
        let day_offset = match (&parsed, start) {
            (Some(p), Some(s)) => p.day_index - s.day_index,
            _ => 0,
        };

        columns.push(ForecastColumn {
            day_label: parsed.as_ref().map(|_| format_day_label(day_offset)),
            hour: parsed.as_ref().map(|p| p.hour),
            absolute_index: Some(absolute_index),
            point: Some(point.clone()),
            is_missing: parsed.is_none() || is_point_missing(Some(point)),
        });
    }
    columns
}

fn get_weather_display(code: f64) -> WeatherDisplay {
    let info = crate::weather::wmo_info(code as i64);
    // 霧 (45/48) は三本線で区別 (TS parity)
    if code as i64 == 45 || code as i64 == 48 {
        return WeatherDisplay {
            symbol: "≡",
            label: "霧",
        };
    }
    weather_display_by_serif_key(info.serif_key)
}

fn pressure_trend(current: f64, previous: Option<f64>) -> &'static str {
    let Some(previous) = previous else { return "" };
    let diff = current - previous;
    if diff >= 0.3 - COMPARISON_EPSILON {
        "↑"
    } else if diff <= -0.3 + COMPARISON_EPSILON {
        "↓"
    } else {
        "→"
    }
}

fn drop_style(delta_hpa: Option<f64>, threshold_hpa: f64) -> DropStyle {
    let Some(delta) = delta_hpa else {
        return DropStyle {
            background: "#edf2f7",
            foreground: "#4a5568",
        };
    };
    if delta <= threshold_hpa + COMPARISON_EPSILON {
        return DropStyle {
            background: "#ffc4c4",
            foreground: "#8a1f1f",
        };
    }
    if delta <= threshold_hpa / 2.0 + COMPARISON_EPSILON {
        return DropStyle {
            background: "#ffe9b8",
            foreground: "#7f5900",
        };
    }
    DropStyle {
        background: "#d8f5d4",
        foreground: "#245d27",
    }
}

fn pressure_delta_3h(hours: &[HourlyPoint], absolute_index: Option<usize>) -> Option<f64> {
    let idx = absolute_index?;
    if idx < 3 || idx >= hours.len() {
        return None;
    }
    let current = hours[idx].pressure_msl?;
    let previous = hours[idx - 3].pressure_msl?;
    Some(current - previous)
}

fn normalize_start_index(start_index: Option<usize>, length: usize) -> usize {
    match start_index {
        Some(i) if i < length => i,
        _ => 0,
    }
}

fn normalize_threshold_hpa(value: Option<f64>) -> f64 {
    match value {
        Some(v) if v.is_finite() && v < 0.0 => v,
        _ => DEFAULT_THRESHOLD_HPA,
    }
}

fn format_fetched_time(fetched_at_local: Option<&str>) -> Option<String> {
    let value = fetched_at_local?.trim();
    if value.is_empty() {
        return None;
    }
    let re = regex::Regex::new(r"^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})").unwrap();
    let caps = re.captures(value)?;
    let month: i64 = caps.get(2)?.as_str().parse().ok()?;
    let day: i64 = caps.get(3)?.as_str().parse().ok()?;
    let hour = caps.get(4)?.as_str();
    let minute = caps.get(5)?.as_str();
    let hour_n: i64 = hour.parse().ok()?;
    let minute_n: i64 = minute.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour_n > 23 || minute_n > 59 {
        return None;
    }
    Some(format!("{month}/{day} {hour}:{minute}"))
}

fn format_location_label(location_name: Option<&str>) -> String {
    let name = location_name.unwrap_or("").trim();
    if name.is_empty() {
        "地点: 設定地点".to_string()
    } else {
        format!("地点: {name}")
    }
}

/// 省略記号付きで幅に収める (TS parity — grapheme 単位で削る。
/// Rust 側は char 単位だが、日本語地名では実用上同等)
fn truncate_text_to_width(text: &str, max_width: f32, size_px: f32, bold: bool) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    if Canvas::measure_text_ex(text, size_px, bold) <= max_width {
        return text.to_string();
    }
    let ellipsis = '…';
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let candidate: String = chars.iter().chain(std::iter::once(&ellipsis)).collect();
        if Canvas::measure_text_ex(&candidate, size_px, bold) <= max_width {
            return candidate;
        }
    }
    ellipsis.to_string()
}

fn format_column_time(column: &ForecastColumn) -> Option<String> {
    match (&column.day_label, column.hour) {
        (Some(d), Some(h)) => Some(format!("{d}{h}時")),
        _ => None,
    }
}

fn format_range_text(columns: &[ForecastColumn]) -> String {
    let labels: Vec<String> = columns.iter().filter_map(format_column_time).collect();
    if labels.is_empty() {
        return "—".to_string();
    }
    format!("{} - {}", labels[0], labels[labels.len() - 1])
}

pub fn render_kiatsu_image(forecast: &HourlyForecast, options: &RenderKiatsuOptions) -> Vec<u8> {
    let hours = &forecast.hours;
    let max_columns = options
        .max_columns
        .filter(|c| *c >= 1)
        .unwrap_or(DEFAULT_MAX_COLUMNS);
    let start_index = normalize_start_index(options.start_index, hours.len());
    let threshold_hpa = normalize_threshold_hpa(options.threshold_hpa);
    let now_parsed = options.now_local.as_deref().and_then(parse_hourly_time);
    let columns = build_forecast_columns(hours, max_columns, start_index, now_parsed.as_ref());

    let padding = 32.0f32;
    let panel_padding = 18.0f32;
    let title_area_height = 88.0f32;
    let left_label_width = 132.0f32;
    let col_width = 92.0f32;

    let rows: [(&str, &str, f32); 5] = [
        ("time", "時間", 58.0),
        ("weather", "天気", 76.0),
        ("temp", "気温", 60.0),
        ("pressure", "海面気圧(hPa)", 68.0),
        ("drop", "3時間変化", 74.0),
    ];

    let content_width = left_label_width + columns.len() as f32 * col_width;
    let stack_footer = content_width < 980.0;
    let footer_area_height = if stack_footer { 64.0 } else { 44.0 };

    let table_height: f32 = rows.iter().map(|r| r.2).sum();
    let width = (padding * 2.0 + panel_padding * 2.0 + content_width) as u32;
    let height = (padding * 2.0
        + panel_padding * 2.0
        + title_area_height
        + table_height
        + footer_area_height) as u32;

    let mut canvas = Canvas::with_background(width, height, "#f3f7fb");

    let panel_x = padding;
    let panel_y = padding;
    let panel_width = width as f32 - padding * 2.0;
    let panel_height = height as f32 - padding * 2.0;

    canvas.fill_rect(panel_x, panel_y, panel_width, panel_height, "#ffffff");
    canvas.stroke_rect(panel_x, panel_y, panel_width, panel_height, 2.0, "#d4dee9");

    let content_x = panel_x + panel_padding;
    let title_y = panel_y + panel_padding;

    // タイトル (textBaseline=middle 相当なのでベースライン補正)
    canvas.draw_text_ex(
        "気圧予報",
        content_x,
        title_y + 24.0 + 10.0,
        30.0,
        "#12324a",
        true,
    );

    let fetched_time = format_fetched_time(options.fetched_at_local.as_deref());
    let fetched_label = fetched_time.map(|t| format!("取得: {t}"));
    let mut fetched_width = 0.0f32;
    if let Some(label) = &fetched_label {
        fetched_width = Canvas::measure_text_ex(label, 16.0, false) + 16.0;
    }

    let raw_location_label = format_location_label(options.location_name.as_deref());
    let location_label = truncate_text_to_width(
        &raw_location_label,
        (content_width - fetched_width).max(80.0),
        18.0,
        false,
    );
    canvas.draw_text(
        &location_label,
        content_x,
        title_y + 62.0 + 7.0,
        18.0,
        "#4a6175",
    );

    if let Some(label) = &fetched_label {
        let location_width = Canvas::measure_text_ex(&location_label, 18.0, false);
        canvas.draw_text(
            label,
            content_x + location_width + 16.0,
            title_y + 62.0 + 6.0,
            16.0,
            "#5b7085",
        );
    }

    let table_x = content_x;
    let mut row_y = title_y + title_area_height;

    for (key, label, row_height) in rows {
        canvas.fill_rect(table_x, row_y, left_label_width, row_height, "#f8fbff");
        canvas.stroke_rect(table_x, row_y, left_label_width, row_height, 1.0, "#d7e1ec");
        canvas.draw_centered_text(
            label,
            table_x,
            row_y,
            left_label_width,
            row_height,
            18.0,
            "#27445c",
            true,
        );

        for (column_index, column) in columns.iter().enumerate() {
            let x = table_x + left_label_width + col_width * column_index as f32;
            let base_color = if column_index == 0 {
                "#e7f2ff"
            } else if column_index % 2 == 0 {
                "#ffffff"
            } else {
                "#f7fbff"
            };
            let fill = if column.is_missing {
                "#f2f4f7"
            } else {
                base_color
            };
            canvas.fill_rect(x, row_y, col_width, row_height, fill);
            canvas.stroke_rect(x, row_y, col_width, row_height, 1.0, "#d7e1ec");

            match key {
                "time" => {
                    if column.is_missing || column.day_label.is_none() {
                        canvas.draw_centered_text(
                            "—", x, row_y, col_width, row_height, 22.0, "#7c8796", true,
                        );
                    } else {
                        // 2 行表示: 相対日付 (上) + 時 (下)
                        let day_label = column.day_label.as_deref().unwrap_or("");
                        let cx = x + col_width / 2.0;
                        let dw = Canvas::measure_text(day_label, 15.0);
                        canvas.draw_text(
                            day_label,
                            cx - dw / 2.0,
                            row_y + row_height * 0.3 + 5.0,
                            15.0,
                            "#5b7085",
                        );
                        let hour_text = format!("{}", column.hour.unwrap_or(0));
                        let hw = Canvas::measure_text_ex(&hour_text, 24.0, true);
                        canvas.draw_text_ex(
                            &hour_text,
                            cx - hw / 2.0,
                            row_y + row_height * 0.68 + 8.0,
                            24.0,
                            "#163550",
                            true,
                        );
                    }
                }
                "weather" => {
                    let weather_code = column.point.as_ref().and_then(|p| p.weather_code);
                    let Some(code) = weather_code else {
                        canvas.draw_centered_text(
                            "—", x, row_y, col_width, row_height, 26.0, "#7c8796", true,
                        );
                        continue;
                    };
                    let weather = get_weather_display(code);
                    let tone = if column.is_missing {
                        "#7c8796"
                    } else {
                        "#223b53"
                    };
                    let cx = x + col_width / 2.0;

                    if weather.symbol == "thunder-vector" {
                        draw_thunder_bolt(&mut canvas, cx, row_y + row_height * 0.38, tone);
                    } else {
                        let sw = Canvas::measure_text_ex(weather.symbol, 26.0, true);
                        canvas.draw_text_ex(
                            weather.symbol,
                            cx - sw / 2.0,
                            row_y + row_height * 0.4 + 9.0,
                            26.0,
                            tone,
                            true,
                        );
                    }
                    let lw = Canvas::measure_text(weather.label, 16.0);
                    canvas.draw_text(
                        weather.label,
                        cx - lw / 2.0,
                        row_y + row_height * 0.77 + 6.0,
                        16.0,
                        tone,
                    );
                }
                "temp" => {
                    let temperature = column.point.as_ref().and_then(|p| p.temperature_c);
                    let (value, color) = match temperature {
                        None => ("—".to_string(), "#7c8796"),
                        Some(t) => (format!("{}°C", t.round() as i64), "#173a55"),
                    };
                    canvas.draw_centered_text(
                        &value, x, row_y, col_width, row_height, 20.0, color, true,
                    );
                }
                "pressure" => {
                    let pressure = column.point.as_ref().and_then(|p| p.pressure_msl);
                    let previous = if column_index > 0 {
                        columns[column_index - 1]
                            .point
                            .as_ref()
                            .and_then(|p| p.pressure_msl)
                    } else {
                        None
                    };
                    let (value, color) = match pressure {
                        None => ("—".to_string(), "#7c8796"),
                        Some(p) => {
                            let trend = pressure_trend(p, previous);
                            if trend.is_empty() {
                                (format!("{p:.1}"), "#0f3554")
                            } else {
                                (format!("{p:.1} {trend}"), "#0f3554")
                            }
                        }
                    };
                    canvas.draw_centered_text(
                        &value, x, row_y, col_width, row_height, 19.0, color, true,
                    );
                }
                "drop" => {
                    let delta = pressure_delta_3h(hours, column.absolute_index);
                    let style = drop_style(delta, threshold_hpa);
                    let badge_x = x + 9.0;
                    let badge_y = row_y + 12.0;
                    let badge_width = col_width - 18.0;
                    let badge_height = row_height - 24.0;
                    canvas.fill_rect(
                        badge_x,
                        badge_y,
                        badge_width,
                        badge_height,
                        style.background,
                    );
                    canvas.stroke_rect(badge_x, badge_y, badge_width, badge_height, 1.0, "#cfdae6");
                    let text = delta
                        .map(format_delta_hpa)
                        .unwrap_or_else(|| "—".to_string());
                    canvas.draw_centered_text(
                        &text,
                        badge_x,
                        badge_y,
                        badge_width,
                        badge_height,
                        18.0,
                        style.foreground,
                        true,
                    );
                }
                _ => {}
            }
        }

        row_y += row_height;
    }

    // フッター
    let range_text = format!("表示範囲: {}", format_range_text(&columns));
    let provider_url_text = "Open-Meteo (JMA MSM) https://open-meteo.com/";
    let license_url_text = "CC-BY 4.0 https://creativecommons.org/licenses/by/4.0/";
    let source_text = format!("source: {provider_url_text} / {license_url_text}");

    if stack_footer {
        canvas.draw_text(&range_text, content_x, row_y + 14.0 + 5.0, 13.0, "#5b7085");
        canvas.draw_text(
            &format!("source: {provider_url_text}"),
            content_x,
            row_y + 33.0 + 4.0,
            12.0,
            "#5b7085",
        );
        canvas.draw_text(
            license_url_text,
            content_x,
            row_y + 50.0 + 4.0,
            12.0,
            "#5b7085",
        );
    } else {
        canvas.draw_text(
            &range_text,
            content_x,
            row_y + footer_area_height / 2.0 + 5.0,
            14.0,
            "#5b7085",
        );
        let sw = Canvas::measure_text(&source_text, 14.0);
        canvas.draw_text(
            &source_text,
            panel_x + panel_width - panel_padding - sw,
            row_y + footer_area_height / 2.0 + 5.0,
            14.0,
            "#5b7085",
        );
    }

    canvas.to_png()
}

/// ⚡ はフォントにグリフが無いためベクターで稲妻を描く (TS parity)
fn draw_thunder_bolt(canvas: &mut Canvas, center_x: f32, center_y: f32, color: &str) {
    let points = [
        (center_x + 2.0, center_y - 12.0),
        (center_x - 8.0, center_y + 1.0),
        (center_x - 1.0, center_y + 1.0),
        (center_x - 4.0, center_y + 12.0),
        (center_x + 8.0, center_y - 2.0),
        (center_x + 1.0, center_y - 2.0),
    ];
    canvas.fill_poly(&points, color);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kiatsu::open_meteo::HourlyForecast;

    fn sample_forecast() -> HourlyForecast {
        let mut hours = Vec::new();
        for i in 0..24 {
            hours.push(HourlyPoint {
                time_local: format!("2026-01-10T{:02}:00", i % 24),
                pressure_msl: Some(1010.0 - i as f64 * 0.3),
                temperature_c: Some(5.0 + i as f64 * 0.2),
                weather_code: Some(if i % 5 == 0 { 95.0 } else { 1.0 }),
            });
        }
        HourlyForecast {
            latitude: 35.6,
            longitude: 139.7,
            elevation_m: Some(10.0),
            hours,
        }
    }

    #[test]
    fn render_produces_png() {
        let png = render_kiatsu_image(
            &sample_forecast(),
            &RenderKiatsuOptions {
                start_index: Some(4),
                now_local: Some("2026-01-10T04:00".to_string()),
                fetched_at_local: Some("2026-01-10T04:32".to_string()),
                location_name: Some("中央区".to_string()),
                ..Default::default()
            },
        );
        assert_eq!(&png[1..4], b"PNG");
        assert!(png.len() > 10_000);
        let _ = std::fs::write("/tmp/kiatsu-render-check.png", &png);
    }

    #[test]
    fn day_labels() {
        assert_eq!(format_day_label(0), "今日");
        assert_eq!(format_day_label(1), "明日");
        assert_eq!(format_day_label(2), "明後日");
        assert_eq!(format_day_label(-1), "昨日");
        assert_eq!(format_day_label(3), "3日後");
        assert_eq!(format_day_label(-2), "2日前");
    }

    #[test]
    fn drop_style_thresholds() {
        // threshold -2: -2.3 → 警報色、-1.2 → 注意色、0 → 通常色
        assert_eq!(drop_style(Some(-2.3), -2.0).background, "#ffc4c4");
        assert_eq!(drop_style(Some(-1.2), -2.0).background, "#ffe9b8");
        assert_eq!(drop_style(Some(0.5), -2.0).background, "#d8f5d4");
        assert_eq!(drop_style(None, -2.0).background, "#edf2f7");
    }

    #[test]
    fn delta_3h() {
        let f = sample_forecast();
        let d = pressure_delta_3h(&f.hours, Some(5));
        // 1010 - 5*0.3=1008.5, 3h前は 1010-2*0.3=1009.4 → -0.9 (浮動小数誤差あり)
        assert!((d.unwrap() - (-0.9)).abs() < 0.01);
        assert!(pressure_delta_3h(&f.hours, Some(2)).is_none());
    }
}
