//! operational-log.ts の移植。機械可読な運用ログの1行JSON整形。

/// 1行JSONイベントの整形 (TS parity — 長い文字列は160文字で切り詰め)
pub fn format_operational_event(
    event: &str,
    fields: &serde_json::Map<String, serde_json::Value>,
) -> String {
    let mut safe = serde_json::Map::new();
    safe.insert("event".to_string(), serde_json::json!(event));
    for (key, value) in fields {
        let v = match value {
            serde_json::Value::String(s) if s.chars().count() > 160 => {
                serde_json::json!(format!("{}…", crate::util::truncate_chars(s, 160)))
            }
            other => other.clone(),
        };
        safe.insert(key.clone(), v);
    }
    serde_json::to_string(&serde_json::Value::Object(safe)).unwrap_or_default()
}
