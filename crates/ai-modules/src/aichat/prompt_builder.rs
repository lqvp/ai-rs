//! prompt-builder.ts の時間関連ヘルパー (formatTemporalContext) の移植。
//! 完全な prompt 構築は chat パイプライン実装時に追加する。

/// TS daypartForHour parity
pub fn daypart_for_hour(hour: u32) -> &'static str {
    if (5..9).contains(&hour) {
        return "morning";
    }
    if (9..17).contains(&hour) {
        return "daytime";
    }
    if (17..19).contains(&hour) {
        return "evening";
    }
    if (19..23).contains(&hour) {
        return "night";
    }
    "late_night"
}

fn daypart_ja(daypart: &str) -> &str {
    match daypart {
        "morning" => "朝",
        "daytime" => "昼",
        "evening" => "夕方",
        "night" => "夜",
        _ => "深夜",
    }
}

/// システム時刻コンテキスト (TS formatTemporalContext parity)
pub fn format_temporal_context(now: chrono::DateTime<chrono_tz::Tz>) -> String {
    let weekday_en = now.format("%A").to_string();
    let weekday_ja = match weekday_en.as_str() {
        "Sunday" => "日曜日",
        "Monday" => "月曜日",
        "Tuesday" => "火曜日",
        "Wednesday" => "水曜日",
        "Thursday" => "木曜日",
        "Friday" => "金曜日",
        "Saturday" => "土曜日",
        _ => &weekday_en,
    };
    let hour: u32 = now.format("%H").to_string().parse().unwrap_or(0);
    let daypart = daypart_for_hour(hour);
    let tz_name = "Asia/Tokyo";
    let offset = "+09:00";

    [
        "[システム時刻]".to_string(),
        format!(
            "iso: {}",
            now.format("%Y-%m-%dT%H:%M:%S").to_string() + offset
        ),
        format!("timezone: {tz_name}"),
        format!("weekday: {weekday_en}"),
        format!("weekday_ja: {weekday_ja}"),
        format!("date: {}", now.format("%Y-%m-%d")),
        format!("time: {}", now.format("%H:%M")),
        format!("daypart: {daypart}"),
        format!("daypart_ja: {}", daypart_ja(daypart)),
    ]
    .join("\n")
}
