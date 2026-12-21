//! 気象庁 GIS データの埋め込みバイナリを使った日本地図描画。
//! 設計書 (docs/earthquake-renderer-design.md) §7.3。
//!
//! バイナリフォーマットは tools/build_jma_assets.py の docstring 参照。
//! 投影は正距円筒図法: x = (lon - lon0)·cos(lat0), y = lat (上下反転して描画)

use crate::canvas::Canvas;
use tiny_skia::{Color, Paint, PathBuilder, Stroke, Transform};

const Q: f64 = 100000.0;

/// ポリゴン区域 (都道府県 or 地震情報細分区域)
pub struct PolygonRegion {
    pub code: String,
    pub name: String,
    /// `parts[part][point]` = (lat, lon) — 描画時に投影する
    pub parts: Vec<Vec<(f32, f32)>>,
}

/// 震度観測点
#[derive(Debug, Clone)]
pub struct Station {
    pub name: String,
    pub region: String,
    pub lat: f32,
    pub lon: f32,
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Cursor<'_> {
    fn u8(&mut self) -> u8 {
        let v = self.data[self.pos];
        self.pos += 1;
        v
    }
    fn u16(&mut self) -> u16 {
        let v = u16::from_le_bytes([self.data[self.pos], self.data[self.pos + 1]]);
        self.pos += 2;
        v
    }
    fn u32(&mut self) -> u32 {
        let v = u32::from_le_bytes(self.data[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        v
    }
    fn i32(&mut self) -> i32 {
        let v = i32::from_le_bytes(self.data[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        v
    }
    fn f32(&mut self) -> f32 {
        let v = f32::from_le_bytes(self.data[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        v
    }
    fn str(&mut self) -> String {
        let len = self.u16() as usize;
        let v = String::from_utf8_lossy(&self.data[self.pos..self.pos + len]).into_owned();
        self.pos += len;
        v
    }
}

fn check_header(cur: &mut Cursor, expect_kind: u8) {
    let magic = cur.u32();
    assert_eq!(magic, 0x4A4D4150, "bad JMAP magic");
    let version = cur.u8();
    assert_eq!(version, 1, "unsupported JMAP version");
    let kind = cur.u8();
    assert_eq!(kind, expect_kind, "unexpected JMAP kind");
    let _reserved = cur.u16();
}

fn parse_polygons(data: &[u8], kind: u8) -> Vec<PolygonRegion> {
    let mut cur = Cursor { data, pos: 0 };
    check_header(&mut cur, kind);
    let count = cur.u32() as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let code = cur.str();
        let name = cur.str();
        let part_count = cur.u32() as usize;
        let mut parts = Vec::with_capacity(part_count);
        for _ in 0..part_count {
            let point_count = cur.u32() as usize;
            let mut pts = Vec::with_capacity(point_count);
            for _ in 0..point_count {
                let lat = f64::from(cur.i32()) / Q;
                let lon = f64::from(cur.i32()) / Q;
                pts.push((lat as f32, lon as f32));
            }
            parts.push(pts);
        }
        out.push(PolygonRegion { code, name, parts });
    }
    out
}

fn parse_stations(data: &[u8]) -> Vec<Station> {
    let mut cur = Cursor { data, pos: 0 };
    check_header(&mut cur, 3);
    let count = cur.u32() as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let name = cur.str();
        let region = cur.str();
        let lat = cur.f32();
        let lon = cur.f32();
        out.push(Station {
            name,
            region,
            lat,
            lon,
        });
    }
    out
}

/// 都道府県ポリゴン (47件)
pub fn prefectures() -> &'static [PolygonRegion] {
    static CACHE: std::sync::OnceLock<Vec<PolygonRegion>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| parse_polygons(include_bytes!("../assets/jma_pref.bin"), 1))
}

/// 地震情報細分区域ポリゴン (194件)
pub fn areas() -> &'static [PolygonRegion] {
    static CACHE: std::sync::OnceLock<Vec<PolygonRegion>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| parse_polygons(include_bytes!("../assets/jma_area.bin"), 2))
}

/// 震度観測点マスタ (1139件)
pub fn stations() -> &'static [Station] {
    static CACHE: std::sync::OnceLock<Vec<Station>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| parse_stations(include_bytes!("../assets/jma_stations.bin")))
}

/// 観測点名で検索 (完全一致)
pub fn find_station(name: &str) -> Option<&'static Station> {
    stations().iter().find(|s| s.name == name)
}

/// ビューポート (表示する緯度経度の範囲)
#[derive(Debug, Clone, Copy)]
pub struct Viewport {
    pub min_lat: f64,
    pub max_lat: f64,
    pub min_lon: f64,
    pub max_lon: f64,
}

impl Viewport {
    /// 日本全国 (離島含む): 緯度 20-46.5, 経度 122-154
    pub fn japan() -> Self {
        Self {
            min_lat: 20.0,
            max_lat: 46.5,
            min_lon: 122.0,
            max_lon: 154.0,
        }
    }

    /// 関心点群から自動ズームのビューポートを計算する (設計書 §7.2)。
    /// - 全点を含むバウンディングボックスに 25% の余白
    /// - 最小スパン: 緯度 2.5° (離島などで極端に小さくならないよう)
    /// - 最大スパン: 日本全国 (それ以上は広がらない)
    pub fn auto_zoom(points: &[(f32, f32)]) -> Self {
        if points.is_empty() {
            return Self::japan();
        }
        let mut min_lat = f64::MAX;
        let mut max_lat = f64::MIN;
        let mut min_lon = f64::MAX;
        let mut max_lon = f64::MIN;
        for (lat, lon) in points {
            min_lat = min_lat.min(f64::from(*lat));
            max_lat = max_lat.max(f64::from(*lat));
            min_lon = min_lon.min(f64::from(*lon));
            max_lon = max_lon.max(f64::from(*lon));
        }
        // 余白 25% (片側 12.5%)
        let lat_span = (max_lat - min_lat).max(0.5);
        let lon_span = (max_lon - min_lon).max(0.5);
        min_lat -= lat_span * 0.18;
        max_lat += lat_span * 0.18;
        min_lon -= lon_span * 0.18;
        max_lon += lon_span * 0.18;
        // 最小スパンの保証 (中心を維持して拡大)
        let ensure_span = |min: &mut f64, max: &mut f64, min_span: f64| {
            if *max - *min < min_span {
                let c = f64::midpoint(*max, *min);
                *min = c - min_span / 2.0;
                *max = c + min_span / 2.0;
            }
        };
        ensure_span(&mut min_lat, &mut max_lat, 2.5);
        ensure_span(&mut min_lon, &mut max_lon, 3.0);
        // 全国範囲にクランプ
        let jp = Self::japan();
        Self {
            min_lat: min_lat.max(jp.min_lat - 2.0),
            max_lat: max_lat.min(jp.max_lat + 2.0),
            min_lon: min_lon.max(jp.min_lon - 2.0),
            max_lon: max_lon.min(jp.max_lon + 2.0),
        }
    }

    pub fn center_lat(&self) -> f64 {
        f64::midpoint(self.min_lat, self.max_lat)
    }
}

/// 投影器: 緯度経度 → ピクセル座標
pub struct Projection {
    vp: Viewport,
    cos_lat0: f64,
    scale: f64, // px per projected-degree (アスペクト比を保って統一)
    x0: f64,    // 中央寄せオフセット (px)
    y0: f64,
}

impl Projection {
    pub fn new(vp: Viewport, width: f32, height: f32) -> Self {
        let lat0 = vp.center_lat();
        let cos_lat0 = lat0.to_radians().cos();
        // 投影空間での範囲
        let proj_w = (vp.max_lon - vp.min_lon) * cos_lat0;
        let proj_h = vp.max_lat - vp.min_lat;
        let scale = (f64::from(width) / proj_w).min(f64::from(height) / proj_h);
        // 中央寄せ
        let x0 = (f64::from(width) - proj_w * scale) / 2.0;
        let y0 = (f64::from(height) - proj_h * scale) / 2.0;
        Self {
            vp,
            cos_lat0,
            scale,
            x0,
            y0,
        }
    }

    /// (lat, lon) → (x, y) px。y は上向き正の緯度を画面の下向きに反転
    pub fn project(&self, lat: f32, lon: f32) -> (f32, f32) {
        let px = (f64::from(lon) - self.vp.min_lon) * self.cos_lat0 * self.scale + self.x0;
        let py = (self.vp.max_lat - f64::from(lat)) * self.scale + self.y0;
        (px as f32, py as f32)
    }
}

fn parse_hex_color(hex: &str) -> Color {
    let h = hex.trim_start_matches('#');
    if !h.is_ascii() || h.len() < 6 {
        return Color::from_rgba8(0, 0, 0, 255);
    }
    let r = u8::from_str_radix(&h[0..2], 16).unwrap_or(0);
    let g = u8::from_str_radix(&h[2..4], 16).unwrap_or(0);
    let b = u8::from_str_radix(&h[4..6], 16).unwrap_or(0);
    Color::from_rgba8(r, g, b, 255)
}

/// 地図スタイル (気象庁配色指針ベース — 設計書 §4.2)
pub struct MapStyle {
    pub sea: &'static str,    // 海: 濃い青
    pub land: &'static str,   // 陸地: 灰色系
    pub border: &'static str, // 県界線
    pub border_width: f32,
}

impl Default for MapStyle {
    fn default() -> Self {
        Self {
            sea: "#3B4580",
            land: "#3A3F4A",
            border: "#5A6070",
            border_width: 0.8,
        }
    }
}

/// ベース地図をキャンバスに描画する: 陸地ポリゴン + 県界
/// (海は呼び出し側で背景色として塗るか fill_rect で先に塗る)
pub fn draw_base_map(canvas: &mut Canvas, proj: &Projection, style: &MapStyle) {
    draw_base_map_at(canvas, proj, style, 0.0, 0.0);
}

/// オフセット指定版 — (ox, oy) だけ平行移動して描画する
pub fn draw_base_map_at(
    canvas: &mut Canvas,
    proj: &Projection,
    style: &MapStyle,
    ox: f32,
    oy: f32,
) {
    // 陸地 fill (県ごとのポリゴン)
    let mut paint = Paint::default();
    paint.set_color(parse_hex_color(style.land));
    paint.anti_alias = true;
    let transform = Transform::from_translate(ox, oy);
    let land_path = build_regions_path(prefectures(), proj);
    if let Some(path) = land_path {
        canvas
            .pixmap_mut()
            .fill_path(&path, &paint, tiny_skia::FillRule::Winding, transform, None);
    }
    // 県界 stroke
    let mut spaint = Paint::default();
    spaint.set_color(parse_hex_color(style.border));
    spaint.anti_alias = true;
    let stroke = Stroke {
        width: style.border_width,
        ..Default::default()
    };
    for region in prefectures() {
        for part in &region.parts {
            let mut pb = PathBuilder::new();
            if part.is_empty() {
                continue;
            }
            let (x, y) = proj.project(part[0].0, part[0].1);
            pb.move_to(x, y);
            for (lat, lon) in &part[1..] {
                let (x, y) = proj.project(*lat, *lon);
                pb.line_to(x, y);
            }
            pb.close();
            if let Some(path) = pb.finish() {
                canvas
                    .pixmap_mut()
                    .stroke_path(&path, &spaint, &stroke, transform, None);
            }
        }
    }
}

fn build_regions_path(regions: &[PolygonRegion], proj: &Projection) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    for region in regions {
        for part in &region.parts {
            if part.is_empty() {
                continue;
            }
            let (x, y) = proj.project(part[0].0, part[0].1);
            pb.move_to(x, y);
            for (lat, lon) in &part[1..] {
                let (x, y) = proj.project(*lat, *lon);
                pb.line_to(x, y);
            }
            pb.close();
        }
    }
    pb.finish()
}

/// 区域ポリゴンの塗りつぶし (オフセット付き、震度速報の区域塗り分け用)。
/// alpha 255 未満を指定すると県界が透けて見える。
pub fn fill_region_at(
    canvas: &mut Canvas,
    proj: &Projection,
    region: &PolygonRegion,
    hex: &str,
    alpha: u8,
    ox: f32,
    oy: f32,
) {
    let h = hex.trim_start_matches('#');
    if !h.is_ascii() || h.len() < 6 {
        return;
    }
    let color = Color::from_rgba8(
        u8::from_str_radix(&h[0..2], 16).unwrap_or(0),
        u8::from_str_radix(&h[2..4], 16).unwrap_or(0),
        u8::from_str_radix(&h[4..6], 16).unwrap_or(0),
        alpha,
    );
    let mut pb = PathBuilder::new();
    for part in &region.parts {
        if part.is_empty() {
            continue;
        }
        let (x, y) = proj.project(part[0].0, part[0].1);
        pb.move_to(x, y);
        for (lat, lon) in &part[1..] {
            let (x, y) = proj.project(*lat, *lon);
            pb.line_to(x, y);
        }
        pb.close();
    }
    let Some(path) = pb.finish() else { return };
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    canvas.pixmap_mut().fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        Transform::from_translate(ox, oy),
        None,
    );
}

/// 区域名で検索 (完全一致)
pub fn find_area_by_name(name: &str) -> Option<&'static PolygonRegion> {
    areas().iter().find(|a| a.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_prefectures() {
        let prefs = prefectures();
        assert_eq!(prefs.len(), 47);
        let hokkaido = prefs.iter().find(|p| p.name == "北海道").unwrap();
        assert_ne!(hokkaido.parts, [] as [std::vec::Vec<(f32, f32)>; 0]);
        let total: usize = hokkaido.parts.iter().map(std::vec::Vec::len).sum();
        assert!(total > 100, "total={total}");
    }

    #[test]
    fn parse_areas() {
        let areas = areas();
        assert_eq!(areas.len(), 194);
        assert!(areas.iter().any(|a| a.name == "石狩地方北部"));
    }

    #[test]
    fn parse_stations() {
        let stations = stations();
        assert!(stations.len() > 1000);
        let s = find_station("札幌中央区北２条").expect("station exists");
        assert!((s.lat - 43.06).abs() < 0.01);
        assert!((s.lon - 141.328).abs() < 0.01);
    }

    #[test]
    fn viewport_auto_zoom_minimal_span() {
        // 単一の点でも最小スパンが保証される
        let vp = Viewport::auto_zoom(&[(35.0, 140.0)]);
        assert!(vp.max_lat - vp.min_lat >= 2.5);
        assert!(vp.max_lon - vp.min_lon >= 3.0);
    }

    #[test]
    fn projection_center() {
        let vp = Viewport::auto_zoom(&[(35.0, 140.0), (36.0, 141.0)]);
        let proj = Projection::new(vp, 800.0, 600.0);
        let (x, y) = proj.project(35.5, 140.5);
        // 中心付近に投影される
        assert!((x - 400.0).abs() < 80.0, "x={x}");
        assert!((y - 300.0).abs() < 60.0, "y={y}");
        // 北 (緯度大) は y が小さい
        let (_, y_north) = proj.project(36.0, 140.5);
        let (_, y_south) = proj.project(35.0, 140.5);
        assert!(y_north < y_south);
    }
}
