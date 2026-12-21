//! @napi-rs/canvas の 2D コンテキストのうち、迷路・チャート描画で使う
//! 操作 (fillRect / 線分 stroke / 背景 fill) の最小抽象。
//! tiny-skia への薄いラッパで、TS 版の描画コードを構造的に移植しやすくする。

use tiny_skia::{Color, Paint, PathBuilder, Pixmap, PixmapPaint, Rect, Stroke, Transform};

pub struct Canvas {
    pixmap: Pixmap,
}

impl Canvas {
    /// 指定色で塗りつぶしたキャンバスを作る (utils/canvas.ts の
    /// createCanvasWithBackground 相当)
    pub fn with_background(width: u32, height: u32, hex: &str) -> Self {
        let mut pixmap = Pixmap::new(width, height).expect("pixmap alloc");
        pixmap.fill(parse_hex(hex));
        Self { pixmap }
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, hex: &str) {
        let Some(rect) = Rect::from_xywh(x, y, w, h) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(parse_hex(hex));
        paint.anti_alias = true;
        self.pixmap
            .fill_rect(rect, &paint, Transform::identity(), None);
    }

    /// lineCap='square' の線分。ctx.lineWidth 相当の太さを取る
    pub fn stroke_line(&mut self, ax: f32, ay: f32, bx: f32, by: f32, width: f32, hex: &str) {
        self.stroke_line_ex(ax, ay, bx, by, width, hex, 1.0, tiny_skia::LineCap::Square);
    }

    /// alpha (globalAlpha 相当) と lineCap を指定できる版
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_line_ex(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        width: f32,
        hex: &str,
        alpha: f32,
        cap: tiny_skia::LineCap,
    ) {
        let mut pb = PathBuilder::new();
        pb.move_to(ax, ay);
        pb.line_to(bx, by);
        let Some(path) = pb.finish() else { return };
        let mut paint = Paint::default();
        let mut color = parse_hex(hex);
        color.set_alpha(color.alpha() * alpha.clamp(0.0, 1.0));
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            line_cap: cap,
            ..Default::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    /// fillText 相当 (y はベースライン)。フォントは ./font.ttf 優先、
    /// なければシステム (Noto Sans CJK 等) にフォールバック
    pub fn draw_text(&mut self, text: &str, x: f32, y: f32, size_px: f32, hex: &str) {
        crate::text::draw_text(&mut self.pixmap, text, x, y, size_px, parse_hex(hex));
    }

    /// measureText 相当
    pub fn measure_text(text: &str, size_px: f32) -> f32 {
        crate::text::measure_text(text, size_px)
    }

    /// 太字指定の measureText
    pub fn measure_text_ex(text: &str, size_px: f32, bold: bool) -> f32 {
        crate::text::measure_text_ex(text, size_px, bold)
    }

    /// 太字指定の fillText
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_ex(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        size_px: f32,
        hex: &str,
        bold: bool,
    ) {
        crate::text::draw_text_ex(&mut self.pixmap, text, x, y, size_px, parse_hex(hex), bold);
    }

    /// textAlign=center + textBaseline=middle 相当のセンタリング描画。
    /// (x, y, w, h) の矩形中央に配置する
    #[allow(clippy::too_many_arguments)]
    pub fn draw_centered_text(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        size_px: f32,
        hex: &str,
        bold: bool,
    ) {
        let tw = crate::text::measure_text_ex(text, size_px, bold);
        let tx = x + w / 2.0 - tw / 2.0;
        // textBaseline=middle の近似: CJK フォントでは視覚的中央が
        // ベースラインから約 0.35em 上なのでその分補正する
        let ty = y + h / 2.0 + size_px * 0.35;
        crate::text::draw_text_ex(
            &mut self.pixmap,
            text,
            tx,
            ty,
            size_px,
            parse_hex(hex),
            bold,
        );
    }

    /// 多角形の塗りつぶし (雷ベクターなど)
    pub fn fill_poly(&mut self, points: &[(f32, f32)], hex: &str) {
        if points.len() < 3 {
            return;
        }
        let mut pb = PathBuilder::new();
        pb.move_to(points[0].0, points[0].1);
        for (x, y) in &points[1..] {
            pb.line_to(*x, *y);
        }
        pb.close();
        let Some(path) = pb.finish() else { return };
        let mut paint = Paint::default();
        paint.set_color(parse_hex(hex));
        paint.anti_alias = true;
        self.pixmap.fill_path(
            &path,
            &paint,
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    /// 多角形の半透明塗りつぶし (波到達ゾーンなど)
    pub fn fill_poly_alpha(&mut self, points: &[(f32, f32)], hex: &str, alpha: u8) {
        if points.len() < 3 {
            return;
        }
        let mut pb = PathBuilder::new();
        pb.move_to(points[0].0, points[0].1);
        for (x, y) in &points[1..] {
            pb.line_to(*x, *y);
        }
        pb.close();
        let Some(path) = pb.finish() else { return };
        let mut color = parse_hex(hex);
        color.set_alpha(f32::from(alpha) / 255.0);
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        self.pixmap.fill_path(
            &path,
            &paint,
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    /// 矩形の枠線 (strokeRect 相当)
    pub fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32, width: f32, hex: &str) {
        let Some(rect) = Rect::from_xywh(x, y, w, h) else {
            return;
        };
        let path = PathBuilder::from_rect(rect);
        let mut paint = Paint::default();
        paint.set_color(parse_hex(hex));
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            ..Default::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    /// 円の塗りつぶし (震度ドット等)
    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, hex: &str) {
        let mut pb = PathBuilder::new();
        pb.push_circle(cx, cy, radius);
        let Some(path) = pb.finish() else { return };
        let mut paint = Paint::default();
        paint.set_color(parse_hex(hex));
        paint.anti_alias = true;
        self.pixmap.fill_path(
            &path,
            &paint,
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    /// 円の縁取り
    pub fn stroke_circle(&mut self, cx: f32, cy: f32, radius: f32, width: f32, hex: &str) {
        let mut pb = PathBuilder::new();
        pb.push_circle(cx, cy, radius);
        let Some(path) = pb.finish() else { return };
        let mut paint = Paint::default();
        paint.set_color(parse_hex(hex));
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            ..Default::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    /// 別キャンバスの内容を (x, y) に転写する (地図等のオフスクリーン描画用)
    pub fn blit(&mut self, src: &Canvas, x: i32, y: i32) {
        let paint = PixmapPaint::default();
        self.pixmap.draw_pixmap(
            x,
            y,
            src.pixmap.as_ref(),
            &paint,
            Transform::identity(),
            None,
        );
    }

    /// 幅 (blit レイアウト用)
    pub fn width(&self) -> u32 {
        self.pixmap.width()
    }

    /// 高さ
    pub fn height(&self) -> u32 {
        self.pixmap.height()
    }

    /// 高度な描画 (ポリゴン結合 fill 等) のための生アクセス
    pub fn pixmap_mut(&mut self) -> &mut Pixmap {
        &mut self.pixmap
    }

    /// PNG バイト列にエンコード (canvas.toBuffer('image/png') 相当)
    pub fn to_png(&self) -> Vec<u8> {
        self.pixmap.encode_png().expect("png encode")
    }
}

/// '#RRGGBB' / '#RGB' をパース
pub fn parse_hex(hex: &str) -> Color {
    let h = hex.trim_start_matches('#');
    // 非 ASCII や長さ不足の文字列でバイト境界スライスが panic しないよう先に弾く。
    if !h.is_ascii() {
        return Color::from_rgba8(0, 0, 0, 255);
    }
    let (r, g, b) = if h.len() == 6 {
        (
            u8::from_str_radix(&h[0..2], 16).unwrap_or(0),
            u8::from_str_radix(&h[2..4], 16).unwrap_or(0),
            u8::from_str_radix(&h[4..6], 16).unwrap_or(0),
        )
    } else if h.len() == 3 {
        (
            u8::from_str_radix(&h[0..1].repeat(2), 16).unwrap_or(0),
            u8::from_str_radix(&h[1..2].repeat(2), 16).unwrap_or(0),
            u8::from_str_radix(&h[2..3].repeat(2), 16).unwrap_or(0),
        )
    } else {
        (0, 0, 0)
    };
    Color::from_rgba8(r, g, b, 255)
}

#[cfg(test)]
mod tests {
    use super::Canvas;

    #[test]
    fn parse_hex_short_or_unicode_does_not_panic() {
        let _ = super::parse_hex("");
        let _ = super::parse_hex("#12");
        let _ = super::parse_hex("ああ");
        let _ = super::parse_hex("#ああ");
        let _ = super::parse_hex("#FF0000");
    }

    #[test]
    fn render_something() {
        let mut c = Canvas::with_background(64, 64, "#ffffff");
        c.fill_rect(4.0, 4.0, 20.0, 20.0, "#ff0000");
        c.stroke_line(0.0, 0.0, 64.0, 64.0, 2.0, "#0000ff");
        let png = c.to_png();
        assert!(png.len() > 100);
        assert_eq!(&png[1..4], b"PNG");
    }
}
