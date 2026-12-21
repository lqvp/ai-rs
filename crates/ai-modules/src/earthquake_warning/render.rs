//! 震源・震度情報マップ (画像A) の描画。設計書 §7.2。
//!
//! P2P DetailScale / ScaleAndDestination の points を震度ドットとして描き、
//! 震央 ×・サイドパネル情報・出典をレイアウトする。

use ai_render::intensity::Intensity;
use ai_render::japan_map::{draw_base_map_at, find_station, MapStyle, Projection, Viewport};
use ai_render::Canvas;

use super::types::P2PQuakeEarthquakeData;

pub const IMAGE_WIDTH: u32 = 1200;
pub const IMAGE_HEIGHT: u32 = 675;

/// 観測点の解決結果
#[derive(Debug, Clone)]
pub struct ResolvedPoint {
    pub addr: String,
    pub pref: String,
    pub intensity: Intensity,
    pub lat: Option<f32>,
    pub lon: Option<f32>,
}

/// P2P points を観測点マスタに引く (設計書 §7.3 の3段フォールバック)
/// 1. 観測点名の完全一致 → 2. 市区町村プレフィックス一致 → 3. 座標なし (地図には出さない)
pub fn resolve_points(data: &P2PQuakeEarthquakeData) -> Vec<ResolvedPoint> {
    let mut out = Vec::new();
    let Some(points) = &data.points else {
        return out;
    };
    for p in points {
        if p.is_area {
            // 区域ポイントは画像A (観測点マップ) では扱わない (画像Bの対象)
            continue;
        }
        let intensity = Intensity::from_scale(p.scale);
        if intensity == Intensity::Unknown {
            continue;
        }
        if let Some(st) = find_station(&p.addr) {
            out.push(ResolvedPoint {
                addr: p.addr.clone(),
                pref: p.pref.clone(),
                intensity,
                lat: Some(st.lat),
                lon: Some(st.lon),
            });
            continue;
        }
        // プレフィックス一致 (観測点名は市区町村名で始まることが多い)。
        // ただし region (細分区域名) が P2P の pref を含む場合に限定 —
        // これがないと「長野」→ 群馬の長野原町のような誤配置になる (review 指摘)
        let prefix_hit = ai_render::japan_map::stations().iter().find(|s| {
            (s.name.starts_with(p.addr.as_str()) || p.addr.starts_with(s.name.as_str()))
                && (s.region.starts_with(p.pref.as_str())
                    || p.pref.starts_with(s.region.as_str())
                    || s.region.contains(p.pref.as_str()))
        });
        if let Some(st) = prefix_hit {
            out.push(ResolvedPoint {
                addr: p.addr.clone(),
                pref: p.pref.clone(),
                intensity,
                lat: Some(st.lat),
                lon: Some(st.lon),
            });
            continue;
        }
        tracing::warn!(addr = %p.addr, "quake-render: unknown observation point");
        out.push(ResolvedPoint {
            addr: p.addr.clone(),
            pref: p.pref.clone(),
            intensity,
            lat: None,
            lon: None,
        });
    }
    out
}

/// 自動ズームのビューポート計算: 震央 + 震度上位の観測点を含む (設計書 §7.2)
fn compute_viewport(data: &P2PQuakeEarthquakeData, points: &[ResolvedPoint]) -> Viewport {
    let mut interest: Vec<(f32, f32)> = Vec::new();
    if let Some(eq) = &data.earthquake {
        if let Some(hypo) = &eq.hypocenter {
            interest.push((hypo.latitude as f32, hypo.longitude as f32));
        }
    }
    // フレーミング: 震央 + 震央から 3° 以内の観測点群。
    // 揺れは震央周辺に集中するため、広域有感の遠方低震度点は
    // 自然にフレーム外へ落ちる (情報量も薄い)。震央不明時は全点。
    let located: Vec<(f32, f32)> = points.iter().filter_map(|p| p.lat.zip(p.lon)).collect();
    let epi = data
        .earthquake
        .as_ref()
        .and_then(|e| e.hypocenter.as_ref())
        .map(|h| (h.latitude as f32, h.longitude as f32));
    let core: Vec<(f32, f32)> = match epi {
        Some((elat, elon)) => {
            let near: Vec<(f32, f32)> = located
                .iter()
                .filter(|p| (p.0 - elat).abs() <= 3.0 && (p.1 - elon).abs() <= 3.0)
                .copied()
                .collect();
            if near.is_empty() {
                located.clone()
            } else {
                near
            }
        }
        None => located,
    };
    interest.extend(core);
    Viewport::auto_zoom(&interest)
}

/// テキストを幅制限で折り返す (書記素ではなく char 単位の簡易版)
fn wrap_text(text: &str, max_width: f32, size_px: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        let candidate = format!("{current}{ch}");
        if Canvas::measure_text(&candidate, size_px) > max_width && !current.is_empty() {
            lines.push(current);
            current = ch.to_string();
        } else {
            current = candidate;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// 震源・震度情報マップ (画像A) を描画して PNG を返す。
/// 描画対象がなければ None。
pub fn render_quake_map(data: &P2PQuakeEarthquakeData) -> Option<Vec<u8>> {
    let eq = data.earthquake.as_ref()?;
    let points = resolve_points(data);
    if points.is_empty() {
        return None;
    }
    let max_intensity = Intensity::from_scale(eq.max_scale);
    let style = MapStyle::default();

    let mut canvas = Canvas::with_background(IMAGE_WIDTH, IMAGE_HEIGHT, "#1B1E28");

    // ---- レイアウト定数
    let header_h = 56.0f32;
    let footer_h = 28.0f32;
    let map_x = 0.0f32;
    let map_y = header_h;
    let map_w = IMAGE_WIDTH as f32 * 0.65;
    // マップのコンテンツはフッタ帯の手前まで — 下端まで伸ばすと
    // 南端の観測点がフッタに隠れる。帯は不透明なので境界のシームは見えない
    let map_h = IMAGE_HEIGHT as f32 - header_h - footer_h;
    let side_x = map_w + 16.0;
    let side_w = IMAGE_WIDTH as f32 - side_x - 16.0;

    // ---- ヘッダ
    let info_type = data.issue.as_ref().map_or("", |i| i.r#type.as_str());
    let title = match info_type {
        "ScalePrompt" => "震度速報",
        "DetailScale" | "ScaleAndDestination" => "震源・震度情報",
        "Destination" => "震源に関する情報",
        _ => "地震情報",
    };
    canvas.draw_text_ex(title, 16.0, 38.0, 26.0, "#FFFFFF", true);
    if let Some(issue) = &data.issue {
        let t = super::format::format_p2p_date_time(&issue.time);
        let title_w = Canvas::measure_text_ex(title, 26.0, true);
        canvas.draw_text(&format!("{t} 発表"), 56.0 + title_w, 38.0, 18.0, "#9AA0B0");
    }
    if let Some(tsunami) = &eq.domestic_tsunami {
        if tsunami != "None" {
            let label = match tsunami.as_str() {
                "Warning" => "津波予報",
                "Watch" => "津波注意報",
                _ => "津波情報",
            };
            canvas.fill_rect(IMAGE_WIDTH as f32 - 160.0, 12.0, 144.0, 32.0, "#FF2800");
            canvas.draw_centered_text(
                label,
                IMAGE_WIDTH as f32 - 160.0,
                12.0,
                144.0,
                32.0,
                17.0,
                "#FFFFFF",
                true,
            );
        }
    }

    // ---- 地図 (オフスクリーンに描いてから転写 — 投影範囲外の陸地が
    // ヘッダ等に はみ出さないよう、マップ矩形で自然にクリップされる)
    let vp = compute_viewport(data, &points);
    let proj = Projection::new(vp, map_w, map_h);
    let mut map_canvas = Canvas::with_background(map_w as u32, map_h as u32, style.sea);
    draw_base_map_at(&mut map_canvas, &proj, &style, 0.0, 0.0);

    // 震度ドット (昇順ソート — 強い震度ほど後から描いて上に乗せる)
    let mut sorted: Vec<&ResolvedPoint> = points.iter().collect();
    sorted.sort_by_key(|p| p.intensity.rank());
    let lat_span = vp.max_lat - vp.min_lat;
    let dot_r = if lat_span > 10.0 {
        4.0
    } else if lat_span > 5.0 {
        5.5
    } else {
        7.0
    };
    for p in &sorted {
        let (Some(lat), Some(lon)) = (p.lat, p.lon) else {
            continue;
        };
        let (x, y) = proj.project(lat, lon);
        if x < 0.0 || x > map_w || y < 0.0 || y > map_h {
            continue;
        }
        if p.intensity == Intensity::Estimated5LowerOrMore {
            map_canvas.fill_circle(x, y, dot_r, "#FFFFFF");
            map_canvas.fill_circle(x, y, dot_r - 1.5, p.intensity.color());
        } else {
            map_canvas.fill_circle(x, y, dot_r, p.intensity.color());
        }
        if p.intensity.rank() >= 5 {
            map_canvas.stroke_circle(x, y, dot_r, 1.2, "#FFFFFF");
        }
    }

    // 震央 × マーク (最前面)
    if let Some(hypo) = &eq.hypocenter {
        let (hx, hy) = proj.project(hypo.latitude as f32, hypo.longitude as f32);
        let s = 9.0f32;
        map_canvas.stroke_line(hx - s, hy - s, hx + s, hy + s, 5.0, "#FFFFFF");
        map_canvas.stroke_line(hx - s, hy + s, hx + s, hy - s, 5.0, "#FFFFFF");
        map_canvas.stroke_line(hx - s, hy - s, hx + s, hy + s, 2.5, "#FF2020");
        map_canvas.stroke_line(hx - s, hy + s, hx + s, hy - s, 2.5, "#FF2020");
    }
    // オフスクリーンの地図を本キャンバスへ転写 (クリップ済み)
    canvas.blit(&map_canvas, map_x as i32, map_y as i32);

    // ---- サイドパネル
    let mut sy = header_h + 16.0;
    canvas.fill_rect(side_x, sy, side_w, 64.0, max_intensity.color());
    canvas.draw_centered_text(
        &format!("最大震度 {}", max_intensity.label()),
        side_x,
        sy,
        side_w,
        64.0,
        26.0,
        max_intensity.text_color(),
        true,
    );
    sy += 80.0;
    if let Some(hypo) = &eq.hypocenter {
        for (i, line) in wrap_text(&hypo.name, side_w, 20.0).iter().enumerate() {
            canvas.draw_text_ex(
                line,
                side_x,
                sy + 8.0 + i as f32 * 26.0,
                20.0,
                "#FFFFFF",
                true,
            );
        }
        sy += 34.0;
        let depth_str = if hypo.depth == 0.0 {
            "ごく浅い".to_string()
        } else {
            format!("深さ 約{}km", hypo.depth as i64)
        };
        canvas.draw_text(
            &format!("M{:.1}  {}", hypo.magnitude, depth_str),
            side_x,
            sy + 8.0,
            18.0,
            "#C8CCD8",
        );
        sy += 30.0;
    }
    let ot = super::format::format_p2p_date_time(&eq.time);
    canvas.draw_text(&format!("発生: {ot}"), side_x, sy + 8.0, 15.0, "#9AA0B0");
    sy += 42.0;

    // 震度別リスト (大きい順)
    canvas.draw_text_ex("主な観測点", side_x, sy + 8.0, 16.0, "#C8CCD8", true);
    sy += 26.0;
    // 震度ごとのグルーピングは階級 (enum) 単位で行う — 震度5弱 (45 確定) と
    // 5弱以上推定 (46 未入電) は rank が同じだが意味が違うため混在させない
    let mut by_intensity: std::collections::BTreeMap<Intensity, Vec<&ResolvedPoint>> =
        std::collections::BTreeMap::new();
    for p in &points {
        by_intensity.entry(p.intensity).or_default().push(p);
    }
    let line_h = 24.0f32;
    let max_y = IMAGE_HEIGHT as f32 - footer_h - 8.0;
    // まず全グループの行を組み立て、収まる分だけ描画する
    struct GroupLines<'a> {
        inten: Intensity,
        lines: Vec<String>,
        count: usize,
        _marker: std::marker::PhantomData<&'a ()>,
    }
    const MAX_NAMES_IN_GROUP: usize = 12;
    let mut sorted_groups: Vec<(&Intensity, &Vec<&ResolvedPoint>)> = by_intensity.iter().collect();
    sorted_groups.sort_by_key(|(i, _)| std::cmp::Reverse(i.rank()));
    let mut groups: Vec<GroupLines> = Vec::new();
    for (_inten, group) in sorted_groups {
        let joined = if group.len() > MAX_NAMES_IN_GROUP {
            let head = group[..MAX_NAMES_IN_GROUP]
                .iter()
                .map(|p| p.addr.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            format!("{head} ほか{}か所", group.len() - MAX_NAMES_IN_GROUP)
        } else {
            group
                .iter()
                .map(|p| p.addr.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        groups.push(GroupLines {
            inten: group[0].intensity,
            lines: wrap_text(&joined, side_w - 66.0, 14.0),
            count: group.len(),
            _marker: std::marker::PhantomData,
        });
    }
    let total_points: usize = groups.iter().map(|g| g.count).sum();
    let mut drawn_points = 0usize;
    let mut truncated = false;
    for g in &groups {
        // グループの行が全て収まる場合だけ描画 (中途半端に切らない)
        let needed = line_h * g.lines.len() as f32 + 4.0;
        if sy + needed > max_y {
            truncated = true;
            break;
        }
        for (li, line) in g.lines.iter().enumerate() {
            if li == 0 {
                canvas.fill_rect(side_x, sy - 14.0, 52.0, 20.0, g.inten.color());
                canvas.draw_centered_text(
                    g.inten.label(),
                    side_x,
                    sy - 14.0,
                    52.0,
                    20.0,
                    13.0,
                    g.inten.text_color(),
                    true,
                );
            }
            canvas.draw_text(line, side_x + 62.0, sy + 4.0, 14.0, "#E8EAF0");
            sy += line_h;
        }
        sy += 4.0;
        drawn_points += g.count;
    }
    let overflow_count = total_points - drawn_points;
    if truncated && overflow_count == 0 {
        // 一部グループが描かれていないのに overflow 0 はありえないが防御
    }
    if overflow_count > 0 {
        canvas.draw_text(
            &format!("ほか{overflow_count}地点"),
            side_x,
            sy + 4.0,
            13.0,
            "#9AA0B0",
        );
    }

    // ---- フッタ (海の上に重なるため半透明の暗帯を敷く)
    canvas.fill_rect(
        0.0,
        IMAGE_HEIGHT as f32 - footer_h,
        IMAGE_WIDTH as f32,
        footer_h,
        "#1B1E28",
    );
    canvas.draw_text(
        "出典: 気象庁 (P2P地震情報経由) / 地図: 地球地図日本・気象庁GISデータ",
        16.0,
        IMAGE_HEIGHT as f32 - 9.0,
        12.0,
        "#707A8C",
    );

    Some(canvas.to_png())
}

// ===== 画像B: 震度速報マップ (ScalePrompt の細分区域塗り分け) =====

use ai_render::japan_map::{fill_region_at, find_area_by_name};

/// 震度速報マップ (画像B) を描画して PNG を返す。
/// ScalePrompt は震源未確定の速報であり、細分区域の塗り分けで表現する。
pub fn render_scaleprompt_map(data: &P2PQuakeEarthquakeData) -> Option<Vec<u8>> {
    let eq = data.earthquake.as_ref()?;
    let points = data.points.as_ref()?;
    // 区域ごとの最大震度を集約
    let mut area_intensity: Vec<(String, Intensity)> = Vec::new();
    for p in points {
        if !p.is_area {
            continue;
        }
        let inten = Intensity::from_scale(p.scale);
        if inten == Intensity::Unknown {
            continue;
        }
        if let Some(existing) = area_intensity.iter_mut().find(|(n, _)| n == &p.addr) {
            if inten.rank() > existing.1.rank() {
                existing.1 = inten;
            }
        } else {
            area_intensity.push((p.addr.clone(), inten));
        }
    }
    if area_intensity.is_empty() {
        return None;
    }
    let max_intensity = Intensity::from_scale(eq.max_scale);
    let style = MapStyle::default();
    let mut canvas = Canvas::with_background(IMAGE_WIDTH, IMAGE_HEIGHT, "#1B1E28");

    let header_h = 56.0f32;
    let footer_h = 28.0f32;
    let map_x = 0.0f32;
    let map_y = header_h;
    let map_w = IMAGE_WIDTH as f32 * 0.65;
    let map_h = IMAGE_HEIGHT as f32 - header_h - footer_h;
    let side_x = map_w + 16.0;
    let side_w = IMAGE_WIDTH as f32 - side_x - 16.0;

    // ---- ヘッダ
    canvas.draw_text_ex("震度速報", 16.0, 38.0, 26.0, "#FFFFFF", true);
    if let Some(issue) = &data.issue {
        let t = super::format::format_p2p_date_time(&issue.time);
        let title_w = Canvas::measure_text_ex("震度速報", 26.0, true);
        canvas.draw_text(&format!("{t} 発表"), 56.0 + title_w, 38.0, 18.0, "#9AA0B0");
    }
    // 速報バッジ
    canvas.fill_rect(IMAGE_WIDTH as f32 - 160.0, 12.0, 144.0, 32.0, "#FF9900");
    canvas.draw_centered_text(
        "震源調査中",
        IMAGE_WIDTH as f32 - 160.0,
        12.0,
        144.0,
        32.0,
        17.0,
        "#1A1A1A",
        true,
    );

    // ---- 地図 (塗り分け対象区域の bbox で自動ズーム)
    let mut interest: Vec<(f32, f32)> = Vec::new();
    let mut colored: Vec<(&ai_render::japan_map::PolygonRegion, Intensity)> = Vec::new();
    for (name, inten) in &area_intensity {
        if let Some(region) = find_area_by_name(name) {
            for part in &region.parts {
                for (lat, lon) in part {
                    interest.push((*lat, *lon));
                }
            }
            colored.push((region, *inten));
        } else {
            tracing::warn!(area = %name, "quake-render: unknown area for scaleprompt");
        }
    }
    // ポリゴン全点だと過剰なので代表として bbox を手計算しつつ全点は使わない
    // (点数が多いが auto_zoom は min/max のみ見るので問題ない)
    let vp = Viewport::auto_zoom(&interest);
    let proj = Projection::new(vp, map_w, map_h);
    let mut map_canvas = Canvas::with_background(map_w as u32, map_h as u32, style.sea);
    draw_base_map_at(&mut map_canvas, &proj, &style, 0.0, 0.0);

    // 区域の塗り分け (震度昇順 — 強い震度を上に)
    colored.sort_by_key(|(_, i)| i.rank());
    for (region, inten) in &colored {
        fill_region_at(&mut map_canvas, &proj, region, inten.color(), 200, 0.0, 0.0);
    }
    canvas.blit(&map_canvas, map_x as i32, map_y as i32);

    // ---- サイドパネル
    let mut sy = header_h + 16.0;
    canvas.fill_rect(side_x, sy, side_w, 64.0, max_intensity.color());
    canvas.draw_centered_text(
        &format!("最大震度 {}", max_intensity.label()),
        side_x,
        sy,
        side_w,
        64.0,
        26.0,
        max_intensity.text_color(),
        true,
    );
    sy += 84.0;
    canvas.draw_text("震源については現在調査中です", side_x, sy, 15.0, "#C8CCD8");
    sy += 34.0;
    canvas.draw_text_ex("震度分布", side_x, sy, 16.0, "#C8CCD8", true);
    sy += 18.0;

    // 区域リスト (震度降順)
    let line_h = 24.0f32;
    let max_y = IMAGE_HEIGHT as f32 - footer_h - 8.0;
    let mut sorted_areas = area_intensity.clone();
    sorted_areas.sort_by_key(|(_, i)| std::cmp::Reverse(i.rank()));
    // 45/46 の分離のため enum 単位でグルーピング (image A と同じ理由)
    let mut grouped: std::collections::BTreeMap<Intensity, Vec<String>> =
        std::collections::BTreeMap::new();
    for (name, inten) in &sorted_areas {
        grouped.entry(*inten).or_default().push(name.clone());
    }
    let mut grouped_sorted: Vec<(Intensity, Vec<String>)> = grouped.into_iter().collect();
    grouped_sorted.sort_by_key(|(i, _)| std::cmp::Reverse(i.rank()));
    for (inten, names) in &grouped_sorted {
        let joined = names.join(" ");
        let lines = wrap_text(&joined, side_w - 66.0, 14.0);
        let needed = line_h * lines.len() as f32 + 4.0;
        if sy + needed > max_y {
            break;
        }
        for (li, line) in lines.iter().enumerate() {
            if li == 0 {
                canvas.fill_rect(side_x, sy - 14.0, 52.0, 20.0, inten.color());
                canvas.draw_centered_text(
                    inten.label(),
                    side_x,
                    sy - 14.0,
                    52.0,
                    20.0,
                    13.0,
                    inten.text_color(),
                    true,
                );
            }
            canvas.draw_text(line, side_x + 62.0, sy + 4.0, 14.0, "#E8EAF0");
            sy += line_h;
        }
        sy += 4.0;
    }

    // ---- フッタ
    canvas.fill_rect(
        0.0,
        IMAGE_HEIGHT as f32 - footer_h,
        IMAGE_WIDTH as f32,
        footer_h,
        "#1B1E28",
    );
    canvas.draw_text(
        "出典: 気象庁 (P2P地震情報経由) / 地図: 地球地図日本・気象庁GISデータ",
        16.0,
        IMAGE_HEIGHT as f32 - 9.0,
        12.0,
        "#707A8C",
    );

    Some(canvas.to_png())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_fixture(name: &str) -> P2PQuakeEarthquakeData {
        let path = format!("{}/testdata/quakes/{name}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(path).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn resolve_detail_scale50() {
        let data = load_fixture("detail_scale50_hokkaido.json");
        let points = resolve_points(&data);
        assert!(points.len() > 1000, "points={}", points.len());
        // ほぼ全点が座標解決できる (公式マスタなので)
        let located = points.iter().filter(|p| p.lat.is_some()).count();
        let ratio = located as f64 / points.len() as f64;
        assert!(ratio > 0.95, "located ratio={ratio}");
    }

    #[test]
    fn render_produces_png() {
        let data = load_fixture("detail_scale50_hokkaido.json");
        let png = render_quake_map(&data).expect("renders");
        assert!(png.len() > 10000, "png too small: {}", png.len());
        assert_eq!(&png[1..4], b"PNG");
        std::fs::write("/tmp/quake_scale50.png", &png).unwrap();
    }

    #[test]
    fn render_small_quake() {
        let data = load_fixture("detail_small.json");
        let png = render_quake_map(&data).expect("renders");
        std::fs::write("/tmp/quake_small.png", &png).unwrap();
    }

    #[test]
    fn render_scaleprompt_produces_png() {
        let data = load_fixture("scaleprompt.json");
        let png = render_scaleprompt_map(&data).expect("renders scaleprompt");
        assert!(png.len() > 10000);
        std::fs::write("/tmp/quake_scaleprompt.png", &png).unwrap();
    }

    #[test]
    fn render_chiba_scaleprompt_real_payload() {
        let data = load_fixture("scaleprompt_chiba_20261221.json");
        let png = render_scaleprompt_map(&data).expect("renders real scaleprompt");
        assert!(png.len() > 10000);
        assert_eq!(png[0], 0x89);
        assert_eq!(&png[1..4], b"PNG");
    }

    #[test]
    fn render_chiba_detailscale_real_payload() {
        let data = load_fixture("detailscale_chiba_20261221.json");
        let points = resolve_points(&data);
        assert_eq!(points.len(), 78);
        let located = points.iter().filter(|p| p.lat.is_some()).count();
        let ratio = located as f64 / points.len() as f64;
        assert!(ratio > 0.95, "located ratio={ratio}");
        let png = render_quake_map(&data).expect("renders real detailscale");
        assert!(png.len() > 10000);
        assert_eq!(png[0], 0x89);
        assert_eq!(&png[1..4], b"PNG");
    }
}
