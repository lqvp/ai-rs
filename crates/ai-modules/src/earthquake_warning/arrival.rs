//! EEW 波到達予測マップ (画像C) の描画。
//!
//! 緊急地震速報の震源・発生時刻から P波/S波 の到達範囲を物理計算 (P: 7.0km/s,
//! S: 3.9km/s の一定速度モデル) で推定し、震央中心の同心円として描画する。
//! 基本の公開出力は EEW 由来データのみで構成する。`kyoshinEnabled` が有効な
//! 個人利用環境では強震モニタ観測値をオーバーレイできるが、その画像は
//! 公開転載しない運用が前提。あくまで概算であり、実際の地動の到達・
//! 揺れの強さを保証するものではない。

use ai_render::japan_map::{
    draw_base_map_at, fill_region_at, find_area_by_name, MapStyle, Projection, Viewport,
};
use ai_render::Canvas;

use super::types::WolfxEarthquakeData;

pub const IMAGE_WIDTH: u32 = 1200;
pub const IMAGE_HEIGHT: u32 = 675;

/// 地殻内の代表速度 (概算用の固定値)
pub const P_WAVE_KM_S: f64 = 7.0;
pub const S_WAVE_KM_S: f64 = 3.9;

/// 到達圏の描画先読み秒数
pub const RING_OFFSETS_S: [f64; 3] = [10.0, 20.0, 30.0];

/// 1度あたりの距離 (km)。緯度方向はほぼ一定
const KM_PER_DEG_LAT: f64 = 111.1;

/// 波の震央からの到達半径 (km)。負の経過は 0 にクランプする
pub fn wave_radius_km(speed_km_s: f64, elapsed_s: f64) -> f64 {
    speed_km_s * elapsed_s.max(0.0)
}

/// 円を lat/lon 空間の折れ線として生成する。
/// 経度方向は cos(lat) で縮むため補正する (等距離円の近似)。
pub fn circle_points(lat: f64, lon: f64, radius_km: f64, segments: usize) -> Vec<(f32, f32)> {
    let dlat = radius_km / KM_PER_DEG_LAT;
    let cos_lat = lat.to_radians().cos().max(0.05);
    let dlon = radius_km / (KM_PER_DEG_LAT * cos_lat);
    let mut out = Vec::with_capacity(segments + 1);
    for i in 0..=segments {
        let theta = (i as f64 / segments as f64) * std::f64::consts::TAU;
        let y = lat + dlat * theta.cos();
        let x = lon + dlon * theta.sin();
        out.push((y as f32, x as f32));
    }
    out
}

fn project_ring(
    canvas: &mut Canvas,
    proj: &Projection,
    lat: f64,
    lon: f64,
    radius_km: f64,
    width: f32,
    color: &str,
) {
    if radius_km < 1.0 {
        return;
    }
    let pts = circle_points(lat, lon, radius_km, 72);
    let mut prev: Option<(f32, f32)> = None;
    for (plat, plon) in pts {
        let (x, y) = proj.project(plat, plon);
        if let Some((px, py)) = prev {
            canvas.stroke_line(px, py, x, y, width, color);
        }
        prev = Some((x, y));
    }
}

/// 円領域を半透明で塗りつぶす (S波到達済みゾーン等)。
/// 投影後の座標でパスを組むため、等距円筒投影による歪みも自然に反映される
fn fill_ring_alpha(
    canvas: &mut Canvas,
    proj: &Projection,
    lat: f64,
    lon: f64,
    radius_km: f64,
    color: &str,
    alpha: u8,
) {
    if radius_km < 1.0 {
        return;
    }
    let pts: Vec<(f32, f32)> = circle_points(lat, lon, radius_km, 72)
        .iter()
        .map(|(plat, plon)| proj.project(*plat, *plon))
        .collect();
    canvas.fill_poly_alpha(&pts, color, alpha);
}

/// EEW 波到達予測マップを描画して PNG を返す。
/// 震源座標が未確定 (0,0) なら None。`now_ms` は描画時刻 (到達計算の基準)。
pub fn render_eew_arrival_map(
    data: &WolfxEarthquakeData,
    now_ms: i64,
    kyoshin: Option<&[super::kyoshin::KyoshinSample]>,
) -> Option<Vec<u8>> {
    if data.latitude == 0.0 && data.longitude == 0.0 {
        return None;
    }
    let origin = super::format::parse_jst_date_time(&data.origin_time)?;
    let elapsed_s = (now_ms - origin.timestamp_millis()) as f64 / 1000.0;
    let elapsed_s = elapsed_s.max(0.0);

    let lat = data.latitude;
    let lon = data.longitude;
    let s_now = wave_radius_km(S_WAVE_KM_S, elapsed_s);
    let p_now = wave_radius_km(P_WAVE_KM_S, elapsed_s);
    let s_rings: Vec<f64> = RING_OFFSETS_S
        .iter()
        .map(|ahead| wave_radius_km(S_WAVE_KM_S, elapsed_s + ahead))
        .collect();
    let outermost = s_rings.last().copied().unwrap_or(0.0).max(p_now).max(80.0);

    let style = MapStyle::default();
    let mut canvas = Canvas::with_background(IMAGE_WIDTH, IMAGE_HEIGHT, "#1B1E28");

    let header_h = 56.0f32;
    let footer_h = 40.0f32;
    let map_x = 0.0f32;
    let map_y = header_h;
    let map_w = IMAGE_WIDTH as f32 * 0.65;
    let map_h = IMAGE_HEIGHT as f32 - header_h - footer_h;
    let side_x = map_w + 16.0;
    let side_w = IMAGE_WIDTH as f32 - side_x - 16.0;

    // ---- ヘッダ
    canvas.draw_text_ex("緊急地震速報", 16.0, 38.0, 26.0, "#FFFFFF", true);
    let title_w = Canvas::measure_text_ex("緊急地震速報", 26.0, true);
    canvas.draw_text("波到達予測 (概算)", 56.0 + title_w, 38.0, 18.0, "#FFB020");
    // 警報バッジ
    canvas.fill_rect(IMAGE_WIDTH as f32 - 160.0, 12.0, 144.0, 32.0, "#FF2800");
    canvas.draw_centered_text(
        "予測・概算",
        IMAGE_WIDTH as f32 - 160.0,
        12.0,
        144.0,
        32.0,
        17.0,
        "#FFFFFF",
        true,
    );

    // 警報対象地域の解決 — wolfx EEW の WarnArea は細分区域名 (Chiiki) を
    // 持つので区域ポリゴンに引ける。これも EEW 由来の情報なので公開出力してよい
    let mut warned_regions: Vec<&ai_render::japan_map::PolygonRegion> = Vec::new();
    let mut warned_total = 0usize;
    if let Some(warn_areas) = &data.warn_area {
        for wa in warn_areas {
            if wa.chiiki.is_empty() {
                continue;
            }
            warned_total += 1;
            if let Some(region) = find_area_by_name(&wa.chiiki) {
                warned_regions.push(region);
            } else {
                tracing::warn!(chiiki = %wa.chiiki, "eew-arrival: unknown warn area");
            }
        }
    }

    // ---- 地図: 最外リングと警報地域が収まるビューポート
    let cos_lat = lat.to_radians().cos().max(0.05);
    let pad_deg = outermost / KM_PER_DEG_LAT * 1.15;
    let dlon = outermost / (KM_PER_DEG_LAT * cos_lat) * 1.15;
    let mut interest: Vec<(f32, f32)> = vec![
        ((lat + pad_deg) as f32, (lon - dlon) as f32),
        ((lat - pad_deg) as f32, (lon + dlon) as f32),
        ((lat + pad_deg) as f32, (lon + dlon) as f32),
        ((lat - pad_deg) as f32, (lon - dlon) as f32),
    ];
    // 警報地域の範囲もフレームに含める (auto_zoom は min/max のみ見る)
    for region in &warned_regions {
        for part in &region.parts {
            for (plat, plon) in part.iter().step_by(8) {
                interest.push((*plat, *plon));
            }
        }
    }
    let vp = Viewport::auto_zoom(&interest);
    let proj = Projection::new(vp, map_w, map_h);
    let mut map_canvas = Canvas::with_background(map_w as u32, map_h as u32, style.sea);
    draw_base_map_at(&mut map_canvas, &proj, &style, 0.0, 0.0);

    // 警報地域を橙の半透明で塗る — 波の円より先に敷いて背景レイヤにする
    let warned_resolved = warned_regions.len();
    for region in &warned_regions {
        fill_region_at(&mut map_canvas, &proj, region, "#FF6800", 44, 0.0, 0.0);
    }

    // 波の到達済みゾーンを半透明で塗る (輪郭だけでなく「既に揺れている」
    // 領域を面で示す)。P波ゾーンを先に敷き、その上に小さい S波ゾーンを重ねる
    fill_ring_alpha(&mut map_canvas, &proj, lat, lon, p_now, "#40C8FF", 28);
    fill_ring_alpha(&mut map_canvas, &proj, lat, lon, s_now, "#FF2020", 55);

    // S波の未来リング (外側から描いて現在圏を最前面に)
    let ring_colors = ["#FFD040", "#FF9020", "#FF5040"];
    for (i, radius) in s_rings.iter().enumerate().rev() {
        project_ring(
            &mut map_canvas,
            &proj,
            lat,
            lon,
            *radius,
            2.0,
            ring_colors[i],
        );
    }
    // P波の現在位置 (細線)
    project_ring(&mut map_canvas, &proj, lat, lon, p_now, 1.5, "#40C8FF");
    // S波の現在位置 (太線)
    project_ring(&mut map_canvas, &proj, lat, lon, s_now, 3.0, "#FF2020");

    // リングラベル: 円の真上に小さく秒数を置く
    let (ex, ey) = proj.project(lat as f32, lon as f32);
    let km_per_px_y = {
        // ビューポートの緯度スパンから縮尺を推定
        let lat_span = vp.max_lat - vp.min_lat;
        (lat_span * KM_PER_DEG_LAT) / f64::from(map_h)
    };
    for (i, radius) in s_rings.iter().enumerate() {
        if *radius < 1.0 {
            continue;
        }
        let dy = (*radius / km_per_px_y) as f32;
        let ly = ey - dy;
        if ly > 10.0 && ly < map_h - 6.0 {
            map_canvas.draw_centered_text(
                &format!("+{}s", RING_OFFSETS_S[i] as i64),
                ex - 20.0,
                ly - 8.0,
                40.0,
                12.0,
                11.0,
                ring_colors[i],
                true,
            );
        }
    }

    // 強震モニタの観測点オーバーレイ (個人利用ゲート時のみ渡される)。
    // 静穏点は小さく、揺れている点ほど大きく前面に
    if let Some(samples) = kyoshin {
        let mut sorted: Vec<&super::kyoshin::KyoshinSample> = samples.iter().collect();
        sorted.sort_by(|a, b| {
            a.intensity
                .partial_cmp(&b.intensity)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for s in &sorted {
            let (x, y) = proj.project(s.lat, s.lon);
            if x < 0.0 || x > map_w || y < 0.0 || y > map_h {
                continue;
            }
            let color = super::kyoshin::intensity_color(s.intensity);
            if s.intensity >= 0.5 {
                map_canvas.fill_circle(x, y, 3.5, "#FFFFFF");
                map_canvas.fill_circle(x, y, 2.5, &color);
            } else {
                map_canvas.fill_circle(x, y, 1.8, &color);
            }
        }
    }

    // 震央 × マーク
    let s = 9.0f32;
    map_canvas.stroke_line(ex - s, ey - s, ex + s, ey + s, 5.0, "#FFFFFF");
    map_canvas.stroke_line(ex - s, ey + s, ex + s, ey - s, 5.0, "#FFFFFF");
    map_canvas.stroke_line(ex - s, ey - s, ex + s, ey + s, 2.5, "#FF2020");
    map_canvas.stroke_line(ex - s, ey + s, ex + s, ey - s, 2.5, "#FF2020");

    canvas.blit(&map_canvas, map_x as i32, map_y as i32);

    // ---- サイドパネル
    let mut sy = header_h + 16.0;
    canvas.fill_rect(side_x, sy, side_w, 64.0, "#B40068");
    canvas.draw_centered_text(
        &format!("最大震度(予想) {}", data.max_intensity),
        side_x,
        sy,
        side_w,
        64.0,
        22.0,
        "#FFFFFF",
        true,
    );
    sy += 84.0;
    canvas.draw_text_ex(&data.hypocenter, side_x, sy + 8.0, 20.0, "#FFFFFF", true);
    sy += 36.0;
    // 本文と同じ TS parity ヘルパを使う — 深さ0/M0 を「不明」とする扱いや
    // 仮定値の明示が本文と画像で食い違わないようにする (レビュー指摘)
    let depth_str = super::format::format_earthquake_depth(data);
    let mag_str = super::format::format_earthquake_magnitude(data);
    canvas.draw_text(
        &format!("M{mag_str}  深さ {depth_str}"),
        side_x,
        sy + 8.0,
        18.0,
        "#C8CCD8",
    );
    sy += 32.0;
    canvas.draw_text(
        &format!("発生: {} / 経過 約{}秒", data.origin_time, elapsed_s as i64),
        side_x,
        sy + 8.0,
        15.0,
        "#9AA0B0",
    );
    sy += 44.0;

    // 凡例
    canvas.draw_text_ex("円の意味", side_x, sy + 8.0, 16.0, "#C8CCD8", true);
    sy += 26.0;
    let legend: [(f64, &str, &str); 5] = [
        (p_now, "#40C8FF", "P波 現在 (微動)"),
        (s_now, "#FF2020", "S波 現在 (強い揺れ)"),
        (s_rings[0], ring_colors[0], "S波 10秒後"),
        (s_rings[1], ring_colors[1], "S波 20秒後"),
        (s_rings[2], ring_colors[2], "S波 30秒後"),
    ];
    for (radius, color, label) in legend {
        canvas.fill_rect(side_x, sy - 12.0, 20.0, 14.0, color);
        canvas.draw_text(
            &format!("{label}  半径約{}km", radius as i64),
            side_x + 30.0,
            sy,
            14.0,
            "#E8EAF0",
        );
        sy += 24.0;
    }
    if warned_total > 0 {
        canvas.fill_rect(side_x, sy - 12.0, 20.0, 14.0, "#FF6800");
        let label = if warned_resolved == warned_total {
            format!("警報対象地域 ({warned_total}区域)")
        } else {
            format!("警報対象地域 ({warned_total}区域・うち{warned_resolved}描画)")
        };
        canvas.draw_text(&label, side_x + 30.0, sy, 14.0, "#E8EAF0");
        sy += 24.0;
    }
    sy += 14.0;
    // 揺れ検知リスト: 強震モニタで震度0.5以上の観測点がある地域 (最大4件)
    if let Some(samples) = kyoshin {
        let mut by_region: std::collections::HashMap<&str, f64> = std::collections::HashMap::new();
        for s in samples {
            if s.intensity >= 0.5 {
                let e = by_region.entry(s.region.as_str()).or_insert(0.0);
                if s.intensity > *e {
                    *e = s.intensity;
                }
            }
        }
        let mut regions: Vec<(&&str, &f64)> = by_region.iter().collect();
        regions.sort_by(|a, b| b.1.partial_cmp(a.1).unwrap_or(std::cmp::Ordering::Equal));
        if !regions.is_empty() {
            canvas.draw_text_ex(
                "揺れを検知 (強震モニタ)",
                side_x,
                sy + 8.0,
                15.0,
                "#FFB020",
                true,
            );
            sy += 26.0;
            let max_y = IMAGE_HEIGHT as f32 - footer_h - 30.0;
            for (region, inten) in regions.iter().take(4) {
                if sy > max_y {
                    break;
                }
                canvas.draw_text(
                    &format!("{region}  震度{inten:.1}程度"),
                    side_x,
                    sy + 4.0,
                    13.0,
                    "#E8EAF0",
                );
                sy += 20.0;
            }
            sy += 8.0;
        }
    }
    for line in [
        "赤い円の内側は既に強い揺れの",
        "到達した概算範囲です",
        "黄・橙の円はこれからの予測です",
    ] {
        canvas.draw_text(line, side_x, sy + 4.0, 13.0, "#FFB0A0");
        sy += 22.0;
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
        "予測は概算 (P波7.0km/s・S波3.9km/s の一定速度・震源深さの補正なし)。実際の到達・揺れとは異なります",
        16.0,
        IMAGE_HEIGHT as f32 - 24.0,
        12.0,
        "#9098A8",
    );
    canvas.draw_text(
        "出典: 気象庁 緊急地震速報 (wolfx経由) / 地図: 地球地図日本・気象庁GISデータ",
        16.0,
        IMAGE_HEIGHT as f32 - 8.0,
        12.0,
        "#707A8C",
    );

    Some(canvas.to_png())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_radius_scales_linearly() {
        assert_eq!(wave_radius_km(S_WAVE_KM_S, 10.0), 39.0);
        assert_eq!(wave_radius_km(P_WAVE_KM_S, 10.0), 70.0);
        assert_eq!(wave_radius_km(S_WAVE_KM_S, -5.0), 0.0);
    }

    #[test]
    fn circle_is_closed_and_offsets_north() {
        let pts = circle_points(35.0, 140.0, 100.0, 36);
        assert_eq!(pts.len(), 37);
        let first = pts[0];
        let last = *pts.last().unwrap();
        assert!((first.0 - last.0).abs() < 1e-4 && (first.1 - last.1).abs() < 1e-4);
        // 半径100kmなら北側は約+0.9度
        let north = pts.iter().map(|p| p.0).fold(f32::MIN, f32::max);
        assert!((north - 35.0 - 100.0 / 111.1).abs() < 0.05);
    }

    fn sample_eew() -> WolfxEarthquakeData {
        serde_json::from_value(serde_json::json!({
            "EventID": "20240101161000",
            "Serial": 1,
            "OriginTime": "2024/01/01 16:09:45",
            "AnnouncedTime": "2024/01/01 16:10:00",
            "Hypocenter": "能登半島沖",
            "Latitude": 37.5,
            "Longitude": 137.2,
            "Depth": 10,
            "Magnitude": 7.6,
            "MaxIntensity": "7"
        }))
        .unwrap()
    }

    #[test]
    fn renders_png_at_origin_plus_15s() {
        let data = sample_eew();
        let origin = super::super::format::parse_jst_date_time(&data.origin_time).unwrap();
        let now = origin.timestamp_millis() + 15_000;
        let png = render_eew_arrival_map(&data, now, None).expect("renders");
        assert!(png.len() > 10000, "png too small: {}", png.len());
        assert_eq!(&png[1..4], b"PNG");
        std::fs::write("/tmp/eew_arrival_test.png", &png).unwrap();
    }

    #[test]
    fn none_when_hypocenter_unknown() {
        let mut data = sample_eew();
        data.latitude = 0.0;
        data.longitude = 0.0;
        let now = 0;
        assert!(render_eew_arrival_map(&data, now, None).is_none());
    }

    #[test]
    fn clamps_future_origin() {
        let data = sample_eew();
        // now が発生時刻より前 (クロックスキュー) でも panic せず描ける
        let png = render_eew_arrival_map(&data, 0, None).expect("renders");
        assert_eq!(&png[1..4], b"PNG");
    }
}

#[cfg(test)]
mod warn_area_tests {
    use super::*;

    #[test]
    fn renders_with_warn_areas() {
        let mut data: WolfxEarthquakeData = serde_json::from_value(serde_json::json!({
            "EventID": "20240101161000",
            "Serial": 3,
            "OriginTime": "2024/01/01 16:09:45",
            "AnnouncedTime": "2024/01/01 16:10:00",
            "Hypocenter": "能登半島沖",
            "Latitude": 37.5,
            "Longitude": 137.2,
            "Depth": 10,
            "Magnitude": 7.6,
            "MaxIntensity": "7",
            "isWarn": true,
            "WarnArea": [
                {"Chiiki": "石川県能登", "Shindo1": "6強", "Shindo2": "7"},
                {"Chiiki": "石川県加賀", "Shindo1": "5強", "Shindo2": "6弱"},
                {"Chiiki": "富山県西部", "Shindo1": "5弱", "Shindo2": "5強"}
            ]
        }))
        .unwrap();
        data.serial = 3.0;
        let origin = super::super::format::parse_jst_date_time(&data.origin_time).unwrap();
        let now = origin.timestamp_millis() + 15_000;
        let png = render_eew_arrival_map(&data, now, None).expect("renders");
        assert_eq!(&png[1..4], b"PNG");
        std::fs::write("/tmp/eew_arrival_warn.png", &png).unwrap();
        // 警報区域名が区域マスタに存在すること (名前空間の互換確認)
        assert!(ai_render::japan_map::find_area_by_name("石川県能登").is_some());
        assert!(ai_render::japan_map::find_area_by_name("富山県西部").is_some());
    }

    #[test]
    fn renders_with_kyoshin_shaking() {
        // 強震モニタの揺れ検知表示の検証 — 実データが静穏だと出ないので
        // 合成の揺れサンプルで描画パス (強調ドット・検知リスト) を通す
        let mut data: WolfxEarthquakeData = serde_json::from_value(serde_json::json!({
            "EventID": "20240101161000",
            "Serial": 1,
            "OriginTime": "2024/01/01 16:09:45",
            "AnnouncedTime": "2024/01/01 16:10:00",
            "Hypocenter": "石川県能登地方",
            "Latitude": 37.5,
            "Longitude": 137.2,
            "Depth": 16,
            "Magnitude": 7.6,
            "MaxIntensity": "7",
            "isWarn": true,
            "WarnArea": [{"Chiiki": "石川県能登", "Shindo1": "6強", "Shindo2": "7"}]
        }))
        .unwrap();
        data.serial = 1.0;
        let mut samples = Vec::new();
        // 震源近傍に強い揺れ、周辺に中程度、遠方は静穏
        for (lat, lon, intensity, region) in [
            (37.4, 137.1, 5.2, "石川県"),
            (37.6, 137.0, 4.6, "石川県"),
            (37.2, 136.9, 3.8, "石川県"),
            (36.9, 137.0, 2.1, "富山県"),
            (36.6, 137.2, 1.2, "富山県"),
            (35.5, 139.7, 0.2, "東京都"),
            (34.7, 135.5, -0.5, "大阪府"),
        ] {
            samples.push(crate::earthquake_warning::kyoshin::KyoshinSample {
                lat,
                lon,
                intensity,
                region: region.to_string(),
                name: "合成".to_string(),
            });
        }
        let origin = super::super::format::parse_jst_date_time(&data.origin_time).unwrap();
        let now = origin.timestamp_millis() + 9_000;
        let png = render_eew_arrival_map(&data, now, Some(&samples)).expect("renders with kyoshin");
        assert_eq!(&png[1..4], b"PNG");
        std::fs::write("/tmp/eew_arrival_kyoshin_demo.png", &png).unwrap();
    }
}
