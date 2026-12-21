//! format.ts の移植。地震/津波メッセージの生成 (純粋関数)。
//! MFM の色バッジや出典フッター・抜粋注記まですべて TS parity。

use super::types::{
    P2PQuakeEarthquakeData, P2PQuakeTsunamiData, P2PTsunamiArea, WolfxEarthquakeData,
    WolfxEarthquakeListEntry, WolfxSpecialEqReport, WolfxTsunamiArea, WolfxTsunamiData,
};
use chrono::TimeZone;

pub const JMA_SOURCE_FOOTER: &str = "出典：気象庁防災情報XML（加工して表示 / 非公式Bot）";
pub const WOLFX_SOURCE_FOOTER: &str = "出典：気象庁（Wolfx API経由・加工して表示 / 非公式Bot）";
pub const P2P_SOURCE_FOOTER: &str = "出典：気象庁（P2P地震情報経由・加工して表示 / 非公式Bot）";

pub const EXCERPT_NOTE: &str = "（一部抜粋。全対象地域・全文は気象庁の公式情報を確認してください）";

pub fn append_source_footer(message: &str, footer: &str) -> String {
    format!("{}\n\n{}", message.trim_end(), footer)
}

pub fn convert_tsunami_grade(grade: &str) -> &'static str {
    match grade {
        "MajorWarning" => "大津波警報",
        "Warning" => "津波警報",
        "Watch" => "津波注意報",
        _ => "不明",
    }
}

/// `YYYY/MM/DD HH:mm:ss` (JST・TZなし) を +09:00 としてパース。
/// ISO/RFC3339 はそのまま。失敗時は None (TS の Invalid Date 相当)
pub fn parse_jst_date_time(value: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    if value.is_empty() {
        return None;
    }
    // TZ 付きならそのまま
    let tz_re = regex::Regex::new(r"[zZ]|[+-]\d{2}:?\d{2}$").unwrap();
    if tz_re.is_match(value) {
        return chrono::DateTime::parse_from_rfc3339(value).ok();
    }
    let re = regex::Regex::new(
        r"^(\d{4})[/-](\d{2})[/-](\d{2})[ T](\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,3}))?)?$",
    )
    .unwrap();
    let caps = re.captures(value)?;
    let year: i32 = caps.get(1)?.as_str().parse().ok()?;
    let month: u32 = caps.get(2)?.as_str().parse().ok()?;
    let day: u32 = caps.get(3)?.as_str().parse().ok()?;
    let hour: u32 = caps.get(4)?.as_str().parse().ok()?;
    let minute: u32 = caps.get(5)?.as_str().parse().ok()?;
    let second: u32 = caps
        .get(6)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    let fraction = caps.get(7).map(|m| m.as_str()).unwrap_or("");
    let millis: u32 = format!("{:0<3}", fraction).parse().unwrap_or(0);
    let naive = chrono::NaiveDate::from_ymd_opt(year, month, day)?
        .and_hms_milli_opt(hour, minute, second, millis)?;
    let jst = chrono::FixedOffset::east_opt(9 * 3600)?;
    jst.from_local_datetime(&naive).single()
}

/// `YYYY/MM/DD HH:mm:ss JST` 形式 (ja-JP locale 相当)
pub fn format_jst_date_time(dt: chrono::DateTime<chrono::FixedOffset>) -> String {
    let jst = dt.with_timezone(&chrono_tz::Asia::Tokyo);
    format!(
        "{}/{:02}/{:02} {:02}:{:02}:{:02} JST",
        jst.format("%Y"),
        jst.format("%m").to_string().parse::<u32>().unwrap_or(0),
        jst.format("%d").to_string().parse::<u32>().unwrap_or(0),
        jst.format("%H").to_string().parse::<u32>().unwrap_or(0),
        jst.format("%M").to_string().parse::<u32>().unwrap_or(0),
        jst.format("%S").to_string().parse::<u32>().unwrap_or(0),
    )
}

pub fn format_p2p_date_time(value: &str) -> String {
    match parse_jst_date_time(value) {
        Some(dt) => format_jst_date_time(dt),
        None => format!("{value} JST"),
    }
}

/// 震度文字列を数値に (TS parity — includes 判定の順序が意味を持つ)
pub fn convert_intensity_to_number(intensity: &str) -> i64 {
    if intensity.is_empty() {
        return 0;
    }
    if intensity.contains('7') {
        return 7;
    }
    if intensity.contains("6+") || intensity.contains("6強") {
        return 6;
    }
    if intensity.contains("6-") || intensity.contains("6弱") {
        return 6;
    }
    if intensity.contains("5+") || intensity.contains("5強") {
        return 5;
    }
    if intensity.contains("5-") || intensity.contains("5弱") {
        return 5;
    }
    if intensity.contains('4') {
        return 4;
    }
    if intensity.contains('3') {
        return 3;
    }
    if intensity.contains('2') {
        return 2;
    }
    if intensity.contains('1') {
        return 1;
    }
    0
}

pub fn convert_intensity_display(intensity: &str) -> String {
    intensity
        .replace("5-", "5弱")
        .replace("5+", "5強")
        .replace("6-", "6弱")
        .replace("6+", "6強")
}

fn jma_intensity_color(display: &str) -> Option<&'static str> {
    Some(match display {
        "7" => "b40068",
        "6強" => "a50021",
        "6弱" => "ff2800",
        "5強" => "ff9900",
        "5弱" => "ffe600",
        "4" => "fae696",
        "3" => "0041ff",
        "2" => "00aaff",
        "1" => "f2f2ff",
        _ => return None,
    })
}

/// 震度バッジ (MFM 色付き太字 — TS parity)
pub fn format_intensity_badge(intensity: &str) -> String {
    let display = convert_intensity_display(intensity);
    let Some(color) = jma_intensity_color(&display) else {
        return format!("**震度{display}**");
    };
    let text_color = if matches!(display.as_str(), "7" | "6強" | "3") {
        "ffffff"
    } else {
        "000000"
    };
    format!("$[bg.color={color} $[fg.color={text_color} **震度{display}**]]")
}

pub fn random_choice(items: &[&str]) -> String {
    use rand::RngExt;
    let mut rng = rand::rng();
    items[rng.random_range(0..items.len())].to_string()
}

pub fn get_earthquake_magnitude(data: &WolfxEarthquakeData) -> f64 {
    data.magnitude.or(data.magunitude).unwrap_or(f64::NAN)
}

pub fn format_earthquake_magnitude(data: &WolfxEarthquakeData) -> String {
    let magnitude = get_earthquake_magnitude(data);
    if magnitude.is_nan() || magnitude == 0.0 {
        return "不明".to_string();
    }
    if data.is_assumption && magnitude == 1.0 {
        return "1.0（仮定値）".to_string();
    }
    // TS の String(number) — 整数は小数点なし
    if magnitude.fract() == 0.0 {
        format!("{}", magnitude as i64)
    } else {
        format!("{magnitude}")
    }
}

fn is_plum_only_report(data: &WolfxEarthquakeData) -> bool {
    data.code_type.contains("最大予測震度のみ")
}

pub fn format_earthquake_depth(data: &WolfxEarthquakeData) -> String {
    if data.depth == 0.0 {
        return "不明".to_string();
    }
    if (data.is_assumption || is_plum_only_report(data)) && data.depth == 10.0 {
        return "約10km（仮定値）".to_string();
    }
    let depth = if data.depth.fract() == 0.0 {
        format!("{}", data.depth as i64)
    } else {
        format!("{}", data.depth)
    };
    format!("約{depth}km")
}

/// 緊急地震速報メッセージ (TS generateEarthquakeMessage parity)
pub fn generate_earthquake_message(data: &WolfxEarthquakeData, is_initial: bool) -> String {
    let mut message = String::new();
    let intensity_value = convert_intensity_to_number(&data.max_intensity);

    if is_initial {
        if intensity_value < 4 {
            message += &random_choice(&[
                "ゆれ……",
                "ゆれ?",
                "地震ですかね？",
                "揺れそうな気がします！",
                "ゆ……？",
                "ゆ？",
                "ぽよん！",
                ":blobbounce:",
            ]);
        } else if intensity_value == 4 {
            message += &random_choice(&["ゆれ……！", "地震です！！", "結構揺れます！"]);
        } else if intensity_value == 5 {
            message += &random_choice(&["ゆれます……！　おおきいです！！", "かなり揺れます！"]);
        } else if intensity_value == 6 {
            message += &random_choice(&["大地震です！！", "めちゃくちゃ揺れます！"]);
        } else if intensity_value >= 7 {
            message += &random_choice(&["！！　大地震です！！"]);
        }
        message += "\n\n──────────\n";
    }

    let announced = parse_jst_date_time(&data.announced_time)
        .map(format_jst_date_time)
        .unwrap_or_else(|| format!("{} JST", data.announced_time));
    let eew_kind = if data.is_warn {
        "緊急地震速報（警報）"
    } else {
        "緊急地震速報（予報）"
    };
    message += &format!("**{announced}、気象庁 {eew_kind}を受信しました**\n\n");
    message += &format!("**震源地** {}付近\n", data.hypocenter);
    message += &format!(
        "**最大予測震度** {}\n",
        format_intensity_badge(&data.max_intensity)
    );
    message += &format!("**マグニチュード** {}\n", format_earthquake_magnitude(data));
    message += &format!("**震源の深さ** {}\n", format_earthquake_depth(data));

    if data.is_warn {
        message += "\n⚠️ 警報対象地域では強い揺れに警戒してください ⚠️\n";
    }

    if let Some(accuracy) = &data.accuracy {
        let mut info: Vec<String> = Vec::new();
        if !accuracy.epicenter.is_empty() && accuracy.epicenter != "不明" {
            info.push(format!("震源: {}", accuracy.epicenter));
        }
        if !accuracy.magnitude.is_empty() && accuracy.magnitude != "不明" {
            info.push(format!("M: {}", accuracy.magnitude));
        }
        if !accuracy.depth.is_empty() && accuracy.depth != "不明" {
            info.push(format!("深さ: {}", accuracy.depth));
        }
        if !info.is_empty() {
            message += &format!("\n精度情報: {}\n", info.join("、"));
        }
    }

    if let Some(warn_areas) = &data.warn_area {
        if !warn_areas.is_empty() {
            message += "\n警戒地域:\n";
            for area in warn_areas.iter().take(5) {
                let lower = convert_intensity_display(&area.shindo2);
                let upper = convert_intensity_display(&area.shindo1);
                let range = if lower == upper {
                    upper
                } else {
                    format!("{lower}～{upper}")
                };
                let details = [area.r#type.as_str(), area.arrive.as_str()]
                    .iter()
                    .filter(|s| !s.is_empty())
                    .copied()
                    .collect::<Vec<_>>()
                    .join("・");
                message += &format!("- {}: 震度{range} ({details})\n", area.chiiki);
            }
            if warn_areas.len() > 5 {
                message += &format!("他{}地域...\n", warn_areas.len() - 5);
                message += &format!("{EXCERPT_NOTE}\n");
            }
        }
    }

    append_source_footer(&message, WOLFX_SOURCE_FOOTER)
}

/// 確定地震情報メッセージ (TS generateEarthquakeInfoMessage parity)
pub fn generate_earthquake_info_message(entry: &WolfxEarthquakeListEntry) -> String {
    let time_str = if entry.time_full.is_empty() {
        &entry.time
    } else {
        &entry.time_full
    };
    let event_time = parse_jst_date_time(time_str)
        .map(format_jst_date_time)
        .unwrap_or_else(|| format!("{time_str} JST"));
    let mut lines = vec![
        format!("**【地震情報】{}**", entry.title),
        String::new(),
        format!("**発生時刻** {event_time}"),
        format!("**震源地** {}", entry.location),
        format!("**最大震度** {}", format_intensity_badge(&entry.shindo)),
        format!("**マグニチュード** {}", entry.magnitude),
        format!("**震源の深さ** {}", entry.depth),
    ];
    if !entry.info.is_empty() {
        lines.push(String::new());
        lines.push(entry.info.clone());
    }
    append_source_footer(&lines.join("\n"), WOLFX_SOURCE_FOOTER)
}

fn tsunami_kind_label(value: Option<&str>) -> String {
    match value {
        Some("None") => "津波の心配なし".to_string(),
        Some("Unknown") | None => "不明".to_string(),
        Some("Checking") => "調査中".to_string(),
        Some("NonEffective") => "若干の海面変動".to_string(),
        Some("Watch") => "津波注意報".to_string(),
        Some("Warning") => "津波予報（種類不明）".to_string(),
        Some(v) => v.to_string(),
    }
}

pub fn convert_p2p_scale(scale: i64) -> String {
    match scale {
        10 => "1",
        20 => "2",
        30 => "3",
        40 => "4",
        45 => "5弱",
        50 => "5強",
        55 => "6弱",
        60 => "6強",
        70 => "7",
        _ => "不明",
    }
    .to_string()
}

/// P2P 地震情報メッセージ (TS parity)
pub fn generate_p2p_quake_earthquake_info_message(data: &P2PQuakeEarthquakeData) -> String {
    let Some(earthquake) = &data.earthquake else {
        return String::new();
    };
    let Some(hypocenter) = &earthquake.hypocenter else {
        return String::new();
    };
    let event_time = parse_jst_date_time(&earthquake.time)
        .map(format_jst_date_time)
        .unwrap_or_else(|| format!("{} JST", earthquake.time));
    let max_scale = convert_p2p_scale(earthquake.max_scale);
    let issue_type = data.issue.as_ref().map(|i| i.r#type.as_str()).unwrap_or("");
    let depth_str = if hypocenter.depth < 0.0 {
        "不明".to_string()
    } else if hypocenter.depth == 0.0 {
        "ごく浅い".to_string()
    } else {
        format!("約{}km", hypocenter.depth)
    };
    let magnitude_str = if hypocenter.magnitude < 0.0 {
        "不明".to_string()
    } else if hypocenter.magnitude.fract() == 0.0 {
        format!("{}", hypocenter.magnitude as i64)
    } else {
        format!("{}", hypocenter.magnitude)
    };

    let mut lines = vec![
        format!(
            "**【地震情報】{}**",
            if issue_type == "DetailScale" {
                "震源・各地の震度"
            } else {
                "震源・震度情報"
            }
        ),
        String::new(),
        format!("**発生時刻** {event_time}"),
        format!("**震源地** {}", hypocenter.name),
        format!("**最大震度** {}", format_intensity_badge(&max_scale)),
        format!("**マグニチュード** {magnitude_str}"),
        format!("**震源の深さ** {depth_str}"),
        format!(
            "**津波** {}",
            tsunami_kind_label(earthquake.domestic_tsunami.as_deref())
        ),
    ];

    let mut points: Vec<_> = data.points.clone().unwrap_or_default();
    points.sort_by_key(|p| std::cmp::Reverse(p.scale));
    if !points.is_empty() {
        lines.push(String::new());
        lines.push("**主な観測点**".to_string());
        for point in points.iter().take(8) {
            lines.push(format!(
                "- {} {}: 震度{}",
                point.pref,
                point.addr,
                convert_p2p_scale(point.scale)
            ));
        }
        if points.len() > 8 {
            lines.push(format!("- ほか{}地点", points.len() - 8));
            lines.push(EXCERPT_NOTE.to_string());
        }
    }

    if let Some(comments) = &data.comments {
        if let Some(comment) = &comments.free_form_comment {
            let trimmed = comment.trim();
            if !trimmed.is_empty() {
                lines.push(String::new());
                lines.push(trimmed.to_string());
            }
        }
    }

    if let Some(issue) = &data.issue {
        if let Some(correct) = &issue.correct {
            if correct != "None" {
                lines.push(String::new());
                lines.push(format!("訂正情報: {correct}"));
            }
        }
    }

    append_source_footer(&lines.join("\n"), P2P_SOURCE_FOOTER)
}

fn highest_tsunami_grade(areas: &[P2PTsunamiArea]) -> &'static str {
    let grades: Vec<&str> = areas
        .iter()
        .map(|a| convert_tsunami_grade(&a.grade))
        .collect();
    if grades.contains(&"大津波警報") {
        return "大津波警報";
    }
    if grades.contains(&"津波警報") {
        return "津波警報";
    }
    if grades.contains(&"津波注意報") {
        return "津波注意報";
    }
    "津波予報"
}

pub fn format_tsunami_area(area: &P2PTsunamiArea) -> String {
    let name = if area.name.is_empty() {
        "名称不明"
    } else {
        &area.name
    };
    let grade = convert_tsunami_grade(&area.grade);
    let mut details: Vec<String> = Vec::new();

    if area.immediate {
        details.push("直ちに津波来襲と予測".to_string());
    }
    if let Some(fh) = &area.first_height {
        if !fh.condition.is_empty() {
            details.push(fh.condition.clone());
        } else if let Some(at) = &fh.arrival_time {
            details.push(format!("第1波: {at}"));
        }
    }
    if let Some(mh) = &area.max_height {
        if let Some(desc) = &mh.description {
            details.push(format!("予想高さ: {desc}"));
        } else if let Some(value) = mh.value {
            details.push(format!("予想高さ: {value}m"));
        }
    }
    if details.is_empty() {
        return format!("{name} ({grade})");
    }
    format!("{name} ({grade}): {}", details.join(" / "))
}

/// P2P 津波メッセージ (TS parity)
pub fn generate_tsunami_message(data: &P2PQuakeTsunamiData) -> String {
    let issue_time_raw = data
        .issue
        .as_ref()
        .map(|i| i.time.clone())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| data.time.clone());
    let issue_time = format_p2p_date_time(&issue_time_raw);
    let issue_source = data
        .issue
        .as_ref()
        .map(|i| i.source.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "気象庁".to_string());

    if data.cancelled {
        return append_source_footer(
            &format!(
                "🌊 津波情報\n\n{issue_time}、{issue_source}の津波警報・注意報等は解除されました。\n念のため沿岸部では安全確認を続けてください。"
            ),
            P2P_SOURCE_FOOTER,
        );
    }

    let areas = data.areas.clone().unwrap_or_default();
    let mut grade_counts: Vec<(String, usize)> = Vec::new();
    for area in &areas {
        let grade = convert_tsunami_grade(&area.grade).to_string();
        if let Some(entry) = grade_counts.iter_mut().find(|(g, _)| *g == grade) {
            entry.1 += 1;
        } else {
            grade_counts.push((grade, 1));
        }
    }
    let grade_summary = grade_counts
        .iter()
        .map(|(g, c)| format!("{g} {c}地域"))
        .collect::<Vec<_>>()
        .join(" / ");

    let mut message = String::from("🌊 津波情報を受信しました\n\n");
    message += &format!(
        "{issue_time}、{issue_source}から{}が発表されました。\n",
        highest_tsunami_grade(&areas)
    );
    if !grade_summary.is_empty() {
        message += &format!("区分: {grade_summary}\n");
    }

    if areas.is_empty() {
        message += "\n対象地域の詳細は確認できませんでした。";
        return append_source_footer(&message, P2P_SOURCE_FOOTER);
    }

    message += "\n対象地域:\n";
    let display_areas: Vec<_> = areas.iter().take(6).collect();
    for area in &display_areas {
        message += &format!("・{}\n", format_tsunami_area(area));
    }
    if areas.len() > display_areas.len() {
        message += &format!("・他{}地域\n", areas.len() - display_areas.len());
        message += &format!("{EXCERPT_NOTE}\n");
    }

    message += "\n海岸や河口付近から離れ、自治体の避難情報に従ってください。";
    append_source_footer(&message, P2P_SOURCE_FOOTER)
}

struct TsunamiLevelMeta {
    label: &'static str,
    color: &'static str,
    text_color: &'static str,
    rank: i64,
}

fn tsunami_level_meta(level: &str) -> TsunamiLevelMeta {
    match level {
        "major_warning" => TsunamiLevelMeta {
            label: "大津波警報",
            color: "b40068",
            text_color: "ffffff",
            rank: 5,
        },
        "warning" => TsunamiLevelMeta {
            label: "津波警報",
            color: "ff2800",
            text_color: "000000",
            rank: 4,
        },
        "advisory" => TsunamiLevelMeta {
            label: "津波注意報",
            color: "ff9900",
            text_color: "000000",
            rank: 3,
        },
        "forecast" => TsunamiLevelMeta {
            label: "津波予報",
            color: "00aaff",
            text_color: "000000",
            rank: 2,
        },
        "cleared" => TsunamiLevelMeta {
            label: "解除",
            color: "f2f2ff",
            text_color: "000000",
            rank: 1,
        },
        "none" => TsunamiLevelMeta {
            label: "津波なし",
            color: "f2f2ff",
            text_color: "000000",
            rank: 0,
        },
        _ => TsunamiLevelMeta {
            label: "不明",
            color: "f2f2ff",
            text_color: "000000",
            rank: 0,
        },
    }
}

fn tsunami_level_badge(level: &str) -> String {
    let meta = tsunami_level_meta(level);
    format!(
        "$[bg.color={} $[fg.color={} **{}**]]",
        meta.color, meta.text_color, meta.label
    )
}

fn format_wave_time(value: Option<&str>) -> Option<String> {
    let value = value?;
    let dt =
        parse_jst_date_time(value).or_else(|| chrono::DateTime::parse_from_rfc3339(value).ok())?;
    Some(format_jst_date_time(dt).replace(" JST", ""))
}

fn format_tsunami_wave(area: &WolfxTsunamiArea) -> String {
    let mut details: Vec<String> = Vec::new();
    if let Some(max_wave) = &area.max_wave {
        if let Some(text) = &max_wave.text {
            details.push(format!("予想高さ {text}"));
        } else if let Some(height) = max_wave.height {
            details.push(format!("予想高さ {height}m"));
        }
    }
    if let Some(first_wave) = &area.first_wave {
        if let Some(condition) = &first_wave.condition {
            details.push(condition.clone());
        } else if let Some(time) = format_wave_time(first_wave.time.as_deref()) {
            details.push(format!("第1波 {time}頃"));
        }
    }
    details.join(" / ")
}

fn compact_official_comment(text: Option<&str>, max_length: usize) -> String {
    let Some(text) = text else {
        return String::new();
    };
    let source_lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    let mut compact = source_lines
        .iter()
        .take(8)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    let truncated = source_lines.len() > 8 || compact.chars().count() > max_length;
    if compact.chars().count() > max_length {
        compact = format!("{}…", compact.chars().take(max_length).collect::<String>());
    }
    if !truncated {
        return compact;
    }
    format!("{compact}\n{EXCERPT_NOTE}")
}

fn observation_rows(data: &WolfxTsunamiData) -> (Vec<String>, usize) {
    let mut rows: Vec<String> = Vec::new();
    for observation in data.observations.iter().flatten() {
        for area in observation.areas.iter().flatten() {
            for station in area.stations.iter().flatten() {
                let height = station.max_wave.as_ref().and_then(|wave| {
                    wave.text
                        .clone()
                        .or_else(|| wave.height.map(|h| format!("{h}m")))
                });
                if let (Some(name), Some(h)) = (&station.name, height) {
                    rows.push(format!("{name}: {h}"));
                } else if let (Some(name), Some(fw)) = (&station.name, &station.first_wave) {
                    if let Some(condition) = &fw.condition {
                        rows.push(format!("{name}: {condition}"));
                    }
                }
            }
        }
    }
    let total = rows.len();
    rows.truncate(5);
    (rows, total)
}

/// Wolfx 津波メッセージ (TS parity)
pub fn generate_wolfx_tsunami_message(data: &WolfxTsunamiData) -> String {
    let title = data
        .report
        .as_ref()
        .and_then(|r| r.title.clone())
        .unwrap_or_else(|| "津波情報".to_string());
    let heading = match data.status.as_str() {
        "cleared" => "🌊 津波警報・注意報は解除されました".to_string(),
        "forecast_only" => "🌊 津波予報（若干の海面変動）".to_string(),
        _ => format!("🌊 {title}"),
    };
    let mut lines = vec![format!("**{heading}**")];

    let issued_raw = data
        .report
        .as_ref()
        .and_then(|r| r.issued_at.clone().or(r.time.clone()));
    if let Some(raw) = issued_raw {
        if let Some(dt) =
            parse_jst_date_time(&raw).or_else(|| chrono::DateTime::parse_from_rfc3339(&raw).ok())
        {
            lines.push(String::new());
            lines.push(format!("**発表時刻** {}", format_jst_date_time(dt)));
        }
    }

    // level ごとにグルーピング (TS parity — ランク降順)
    let mut groups: Vec<(String, Vec<&WolfxTsunamiArea>)> = Vec::new();
    for area in data.areas.iter().flatten() {
        if let Some(entry) = groups.iter_mut().find(|(l, _)| *l == area.level) {
            entry.1.push(area);
        } else {
            groups.push((area.level.clone(), vec![area]));
        }
    }
    groups.sort_by_key(|(level, _)| -tsunami_level_meta(level).rank);

    if !groups.is_empty() {
        lines.push(String::new());
        lines.push("**区分**".to_string());
        for (level, areas) in &groups {
            lines.push(format!(
                "{} {}地域",
                tsunami_level_badge(level),
                areas.len()
            ));
        }
    }

    let detail_areas: Vec<&WolfxTsunamiArea> = groups
        .iter()
        .filter(|(level, _)| level != "cleared")
        .flat_map(|(_, areas)| areas.iter().copied())
        .take(8)
        .collect();
    if !detail_areas.is_empty() {
        lines.push(String::new());
        lines.push("**沿岸地域**".to_string());
        for area in &detail_areas {
            let wave = format_tsunami_wave(area);
            if wave.is_empty() {
                lines.push(format!("- {}", area.name));
            } else {
                lines.push(format!("- {}: {}", area.name, wave));
            }
        }
        let total: usize = groups
            .iter()
            .filter(|(level, _)| level != "cleared")
            .map(|(_, areas)| areas.len())
            .sum();
        if total > detail_areas.len() {
            lines.push(format!("- ほか{}地域", total - detail_areas.len()));
            lines.push(EXCERPT_NOTE.to_string());
        }
    }

    let (rows, total) = observation_rows(data);
    if !rows.is_empty() {
        lines.push(String::new());
        lines.push("**観測**".to_string());
        for row in &rows {
            lines.push(format!("- {row}"));
        }
        if total > rows.len() {
            lines.push(format!("- ほか{}観測点", total - rows.len()));
            lines.push(EXCERPT_NOTE.to_string());
        }
    }

    let comment_text = data
        .comments
        .as_ref()
        .and_then(|c| c.warning.clone().or(c.forecast.clone()))
        .or_else(|| data.text.clone());
    let comment = compact_official_comment(comment_text.as_deref(), 420);
    if !comment.is_empty() {
        lines.push(String::new());
        lines.push(comment);
    }

    append_source_footer(&lines.join("\n"), WOLFX_SOURCE_FOOTER)
}

fn special_eq_product_label(product: Option<&str>) -> &'static str {
    match product {
        Some("VYSE50") => "南海トラフ地震臨時情報",
        Some("VYSE51") => "南海トラフ地震臨時情報（解説）",
        Some("VYSE52") => "南海トラフ地震関連解説情報",
        Some("VYSE60") => "北海道・三陸沖後発地震注意情報",
        _ => "特別地震情報",
    }
}

/// 特別地震情報 (南海トラフ等) メッセージ (TS parity)
pub fn generate_wolfx_special_eq_message(
    report: &WolfxSpecialEqReport,
    appendix: Option<&str>,
) -> String {
    let product_label = special_eq_product_label(report.product.as_deref());
    let title = report
        .title
        .clone()
        .or_else(|| report.label.clone())
        .unwrap_or_else(|| product_label.to_string());
    let mut lines = vec![format!("**⚠️ {title}**")];

    if let Some(time) = &report.time {
        if let Some(dt) =
            parse_jst_date_time(time).or_else(|| chrono::DateTime::parse_from_rfc3339(time).ok())
        {
            lines.push(String::new());
            lines.push(format!("**発表時刻** {}", format_jst_date_time(dt)));
        }
    }
    if report.kind.is_some() || report.code.is_some() {
        let kind_code = [report.kind.as_deref(), report.code.as_deref()]
            .iter()
            .filter_map(|s| *s)
            .collect::<Vec<_>>()
            .join(" / ");
        lines.push(format!("**種別** {kind_code}"));
    }
    if report.status.as_deref() == Some("corrected") {
        lines.push("**訂正報**".to_string());
    }
    if report.status.as_deref() == Some("cancelled") {
        lines.push("**取消報**".to_string());
    }

    let body_source = [
        report.text.as_deref().unwrap_or(""),
        report.notice.as_deref().unwrap_or(""),
        appendix.unwrap_or(""),
        report.next.as_deref().unwrap_or(""),
    ]
    .iter()
    .filter(|s| !s.is_empty())
    .copied()
    .collect::<Vec<_>>()
    .join("\n\n");
    let body = compact_official_comment(
        if body_source.is_empty() {
            None
        } else {
            Some(&body_source)
        },
        900,
    );
    if !body.is_empty() {
        lines.push(String::new());
        lines.push(body);
    }
    append_source_footer(&lines.join("\n"), WOLFX_SOURCE_FOOTER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intensity_conversion() {
        assert_eq!(convert_intensity_to_number("7"), 7);
        assert_eq!(convert_intensity_to_number("6強"), 6);
        assert_eq!(convert_intensity_to_number("5-"), 5);
        assert_eq!(convert_intensity_to_number("5弱"), 5);
        assert_eq!(convert_intensity_to_number("4"), 4);
        assert_eq!(convert_intensity_to_number("不明"), 0);
    }

    #[test]
    fn intensity_badge_mfm() {
        let badge = format_intensity_badge("5-");
        assert!(badge.contains("$[bg.color=ffe600"));
        assert!(badge.contains("震度5弱"));
        // 不明は色なし
        assert_eq!(format_intensity_badge("不明"), "**震度不明**");
    }

    #[test]
    fn parse_jst() {
        let dt = parse_jst_date_time("2024/01/01 12:34:56").unwrap();
        let s = format_jst_date_time(dt);
        assert!(s.contains("2024/01/01 12:34:56"), "got: {s}");
    }

    #[test]
    fn p2p_scale() {
        assert_eq!(convert_p2p_scale(45), "5弱");
        assert_eq!(convert_p2p_scale(70), "7");
        assert_eq!(convert_p2p_scale(0), "不明");
    }
}
