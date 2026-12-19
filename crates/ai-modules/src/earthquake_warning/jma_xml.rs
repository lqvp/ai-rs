//! jma_xml.ts の移植。気象庁防災情報 XML フィードのパース。
//! fast-xml-parser の removeNSPrefix + 緩い構造歩行を xmltree で再現する。

use super::format::{append_source_footer, format_jst_date_time, EXCERPT_NOTE, JMA_SOURCE_FOOTER};

#[derive(Debug, Clone)]
pub struct JmaXmlFeedEntry {
    pub id: String,
    pub title: String,
    pub updated: String,
    pub url: String,
    pub product: String,
}

#[derive(Debug, Clone, Default)]
pub struct JmaXmlReport {
    pub id: String,
    pub url: String,
    pub product: String,
    pub title: String,
    pub control_status: Option<String>,
    pub report_date_time: Option<String>,
    pub event_id: Option<String>,
    pub info_type: Option<String>,
    pub serial: Option<String>,
    pub origin_time: Option<String>,
    pub hypocenter_name: Option<String>,
    pub magnitude: Option<String>,
    pub max_intensity: Option<String>,
    pub max_long_period: Option<String>,
    pub long_period_areas: Vec<String>,
    pub long_period_area_count: usize,
    pub comments: Vec<String>,
    pub headline_text: Option<String>,
    pub body_text: Option<String>,
}

/// 名前空間プレフィックスを除いたタグ名 (fast-xml-parser の removeNSPrefix 相当)
fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn find_child<'a>(elem: &'a xmltree::Element, name: &str) -> Option<&'a xmltree::Element> {
    elem.children
        .iter()
        .find_map(|c| c.as_element().filter(|e| local_name(&e.name) == name))
}

fn child_text(elem: &xmltree::Element, name: &str) -> Option<String> {
    find_child(elem, name).and_then(element_text)
}

fn element_text(elem: &xmltree::Element) -> Option<String> {
    // fast-xml-parser の parseTagValue:false + trimValues 相当
    let mut out = String::new();
    for child in &elem.children {
        if let xmltree::XMLNode::Text(t) = child {
            out.push_str(t);
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// キー名パターンに一致するテキストを再帰収集 (TS collectTextByKey parity)
fn collect_text_by_key(elem: &xmltree::Element, pattern: &regex::Regex, output: &mut Vec<String>) {
    for child in elem.children.iter().filter_map(|c| c.as_element()) {
        if pattern.is_match(local_name(&child.name)) {
            if let Some(t) = element_text(child) {
                output.push(t);
            }
        }
        collect_text_by_key(child, pattern, output);
    }
}

/// 長周期地震動の観測地域を再帰収集 (TS parity — Name + LgInt 系の組)
fn collect_long_period_areas(elem: &xmltree::Element, output: &mut Vec<String>) {
    let name = child_text(elem, "Name");
    let lg = child_text(elem, "MaxLgInt")
        .or_else(|| child_text(elem, "LgInt"))
        .or_else(|| child_text(elem, "MaxLongPeriod"))
        .or_else(|| child_text(elem, "LongPeriod"));
    if let (Some(name), Some(lg)) = (name, lg) {
        let row = format!("{name}: 長周期地震動階級{lg}");
        if !output.contains(&row) {
            output.push(row);
        }
    }
    for child in elem.children.iter().filter_map(|c| c.as_element()) {
        collect_long_period_areas(child, output);
    }
}

fn product_re() -> regex::Regex {
    regex::Regex::new(r"_(VXSE\d+|VTSE\d+|VYSE\d+)_").unwrap()
}

pub fn parse_jma_xml_feed(xml: &str) -> Vec<JmaXmlFeedEntry> {
    let Ok(root) = xmltree::Element::parse(xml.as_bytes()) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for entry in root
        .children
        .iter()
        .filter_map(|c| c.as_element())
        .filter(|e| local_name(&e.name) == "entry")
    {
        // link[type=application/xml] の href
        let mut url = String::new();
        for link in entry
            .children
            .iter()
            .filter_map(|c| c.as_element())
            .filter(|e| local_name(&e.name) == "link")
        {
            let is_xml_link = link
                .attributes
                .get("type")
                .map(|t| t == "application/xml")
                .unwrap_or(true);
            if is_xml_link {
                if let Some(href) = link.attributes.get("href") {
                    url = href.clone();
                    break;
                }
            }
        }
        let product = product_re()
            .captures(&url)
            .and_then(|c| c.get(1).map(|m| m.as_str().to_string()))
            .unwrap_or_default();
        if url.is_empty() || product.is_empty() {
            continue;
        }
        entries.push(JmaXmlFeedEntry {
            id: child_text(entry, "id").unwrap_or_else(|| url.clone()),
            title: child_text(entry, "title").unwrap_or_default(),
            updated: child_text(entry, "updated").unwrap_or_default(),
            url,
            product,
        });
    }
    entries
}

fn magnitude_text(elem: Option<&xmltree::Element>) -> Option<String> {
    let elem = elem?;
    let raw = element_text(elem);
    if raw.as_deref() != Some("NaN") {
        return raw;
    }
    // NaN の場合は description 属性 (TS parity)
    elem.attributes
        .get("description")
        .cloned()
        .or_else(|| Some("不明".to_string()))
}

pub fn parse_jma_xml_report(xml: &str, entry: &JmaXmlFeedEntry) -> JmaXmlReport {
    let mut report = JmaXmlReport {
        id: entry.id.clone(),
        url: entry.url.clone(),
        product: entry.product.clone(),
        title: entry.title.clone(),
        ..Default::default()
    };
    let Ok(root) = xmltree::Element::parse(xml.as_bytes()) else {
        return report;
    };

    let empty = xmltree::Element::new("empty");
    let control = find_child(&root, "Control").unwrap_or(&empty);
    let head = find_child(&root, "Head").unwrap_or(&empty);
    let body = find_child(&root, "Body").unwrap_or(&empty);
    let headline = find_child(head, "Headline").unwrap_or(&empty);
    let earthquake = find_child(body, "Earthquake").unwrap_or(&empty);
    let hypocenter = find_child(earthquake, "Hypocenter").unwrap_or(&empty);
    let hypocenter_area = find_child(hypocenter, "Area").unwrap_or(&empty);
    let intensity = find_child(body, "Intensity").unwrap_or(&empty);
    let observation = find_child(intensity, "Observation").unwrap_or(&empty);
    let comments_root = find_child(body, "Comments");

    let mut long_periods = Vec::new();
    let pattern = regex::Regex::new(r"(?i)^(MaxLgInt|LgInt|MaxLongPeriod|LongPeriod)$").unwrap();
    if observation.name != "empty" {
        collect_text_by_key(observation, &pattern, &mut long_periods);
    }
    let mut long_period_areas = Vec::new();
    if observation.name != "empty" {
        collect_long_period_areas(observation, &mut long_period_areas);
    }

    let mut comments: Vec<String> = Vec::new();
    if let Some(cr) = comments_root {
        for key in ["ForecastComment", "WarningComment", "VarComment"] {
            for comment in cr
                .children
                .iter()
                .filter_map(|c| c.as_element())
                .filter(|e| local_name(&e.name) == key)
            {
                let value = child_text(comment, "Text").or_else(|| element_text(comment));
                if let Some(v) = value {
                    if !comments.contains(&v) {
                        comments.push(v);
                    }
                }
            }
        }
    }

    report.title = child_text(control, "Title").unwrap_or_else(|| entry.title.clone());
    report.control_status = child_text(control, "Status");
    report.report_date_time =
        child_text(head, "ReportDateTime").or_else(|| child_text(control, "DateTime"));
    report.event_id = child_text(head, "EventID");
    report.info_type = child_text(head, "InfoType");
    report.serial = child_text(head, "Serial");
    report.origin_time = child_text(earthquake, "OriginTime");
    report.hypocenter_name = child_text(hypocenter_area, "Name");
    report.magnitude = magnitude_text(find_child(earthquake, "Magnitude"));
    report.max_intensity = child_text(observation, "MaxInt");
    report.max_long_period = long_periods.first().cloned();
    report.long_period_area_count = long_period_areas.len();
    report.long_period_areas = long_period_areas.into_iter().take(8).collect();
    report.comments = comments;
    report.headline_text = child_text(headline, "Text");
    report.body_text = child_text(body, "Text");
    report
}

pub fn jma_xml_report_signature(report: &JmaXmlReport) -> String {
    // TS parity: JSON.stringify(report) — フィールド順は固定
    serde_json::json!({
        "id": report.id,
        "url": report.url,
        "product": report.product,
        "title": report.title,
        "controlStatus": report.control_status,
        "reportDateTime": report.report_date_time,
        "eventId": report.event_id,
        "infoType": report.info_type,
        "serial": report.serial,
        "originTime": report.origin_time,
        "hypocenterName": report.hypocenter_name,
        "magnitude": report.magnitude,
        "maxIntensity": report.max_intensity,
        "maxLongPeriod": report.max_long_period,
        "longPeriodAreas": report.long_period_areas,
        "longPeriodAreaCount": report.long_period_area_count,
        "comments": report.comments,
        "headlineText": report.headline_text,
        "bodyText": report.body_text,
    })
    .to_string()
}

pub fn is_jma_xml_supplemental_report(report: &JmaXmlReport) -> bool {
    if report.control_status.as_deref() != Some("通常") {
        return false;
    }
    ["VXSE61", "VXSE62"].contains(&report.product.as_str())
        || report.max_long_period.is_some()
        || !report.long_period_areas.is_empty()
        || report.info_type.as_deref() == Some("訂正")
        || report.info_type.as_deref() == Some("取消")
}

/// 補足メッセージの生成 (TS parity — 訂正/取消で見出しが変わる)
pub fn format_jma_xml_supplement_message(report: &JmaXmlReport) -> String {
    let mut heading = "**【地震情報】気象庁XML補足**";
    if report.info_type.as_deref() == Some("訂正") {
        heading = "**【地震情報】訂正**";
    }
    if report.info_type.as_deref() == Some("取消") {
        heading = "**【地震情報】取消**";
    }
    let mut lines = vec![heading.to_string()];

    let parse_iso = |v: &str| chrono::DateTime::parse_from_rfc3339(v).ok();

    if let Some(dt) = &report.report_date_time {
        if let Some(parsed) = parse_iso(dt) {
            lines.push(String::new());
            lines.push(format!("**発表時刻** {}", format_jst_date_time(parsed)));
        }
    }
    if let Some(dt) = &report.origin_time {
        if let Some(parsed) = parse_iso(dt) {
            lines.push(format!("**発生時刻** {}", format_jst_date_time(parsed)));
        }
    }
    if let Some(v) = &report.hypocenter_name {
        lines.push(format!("**震源地** {v}"));
    }
    if let Some(v) = &report.magnitude {
        lines.push(format!("**マグニチュード** {v}"));
    }
    if let Some(v) = &report.max_intensity {
        lines.push(format!("**最大震度** {v}"));
    }
    if let Some(v) = &report.max_long_period {
        lines.push(format!("**最大長周期地震動階級** {v}"));
    }

    if !report.long_period_areas.is_empty() {
        lines.push(String::new());
        lines.push("**長周期地震動の観測地域**".to_string());
        for row in &report.long_period_areas {
            lines.push(format!("- {row}"));
        }
        let omitted = report
            .long_period_area_count
            .saturating_sub(report.long_period_areas.len());
        if omitted > 0 {
            lines.push(format!("- ほか{omitted}地域"));
            lines.push(EXCERPT_NOTE.to_string());
        }
    }

    if !report.comments.is_empty() {
        lines.push(String::new());
        for comment in report.comments.iter().take(3) {
            lines.push(comment.clone());
        }
        if report.comments.len() > 3 {
            lines.push(EXCERPT_NOTE.to_string());
        }
    } else if let Some(text) = &report.headline_text {
        lines.push(String::new());
        lines.push(text.clone());
    } else if let Some(text) = &report.body_text {
        lines.push(String::new());
        lines.push(text.clone());
    }

    append_source_footer(&lines.join("\n"), JMA_SOURCE_FOOTER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_parse() {
        let xml = r#"<?xml version="1.0"?>
        <feed xmlns="http://www.w3.org/2005/Atom">
          <entry>
            <id>test-id</id>
            <title>長周期地震動に関する観測情報</title>
            <updated>2024-01-01T00:00:00Z</updated>
            <link type="application/xml" href="https://www.data.jma.go.jp/developer/xml/data/test_VXSE61_test.xml"/>
          </entry>
        </feed>"#;
        let entries = parse_jma_xml_feed(xml);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].product, "VXSE61");
        assert!(entries[0].url.contains("test_VXSE61"));
    }
}
