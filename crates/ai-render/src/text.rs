//! cosmic-text によるテキスト描画。設計書 §8.1。
//! TS 版の ensureFont (utils/font.ts) に相当:
//! - ./font.ttf が存在すればそれを最優先で登録
//! - なければシステムフォント (Noto Sans CJK 等) にフォールバック
//!
//! render スパイクで検証済みのグリフ合成パイプラインを使用。

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache};
use std::io::Read;
use std::sync::Mutex;
use tiny_skia::{Color, Pixmap};

static FONT_SYSTEM: Mutex<Option<FontSystem>> = Mutex::new(None);
static SWASH_CACHE: Mutex<Option<SwashCache>> = Mutex::new(None);

/// 日本語グリフを持つフォントがシステムに存在するかの簡易判定
fn has_cjk_font(db: &fontdb::Database) -> bool {
    db.faces().any(|f| {
        f.families.iter().any(|(fam, _)| {
            fam.contains("CJK")
                || fam.contains("Noto Sans JP")
                || fam.contains("Hiragino")
                || fam.contains("Yu Gothic")
                || fam.contains("Meiryo")
                || fam.contains("IPA")
                || fam.contains("Takao")
                || fam.contains("VL Gothic")
        })
    })
}

/// font.ttf がなくシステムにも CJK フォントがない場合、Noto Sans JP を
/// ピン留め URL からダウンロードして ./font.ttf にキャッシュする (OFL ライセンス)。
/// TS 版はユーザー配置前提だったが、フォント未配置環境では日本語が豆腐になる
/// ため自動取得で品質を保証する。失敗時はシステムフォントのまま続行。
fn ensure_cjk_font(db: &mut fontdb::Database) {
    const FONT_URL: &str =
        "https://github.com/google/fonts/raw/main/ofl/notosansjp/NotoSansJP%5Bwght%5D.ttf";
    if std::path::Path::new("./font.ttf").exists() {
        return;
    }
    if has_cjk_font(db) {
        return;
    }
    tracing::info!("render: no CJK font found, downloading Noto Sans JP");
    let agent = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(60))
        .build();
    match agent.get(FONT_URL).call() {
        Ok(resp) => {
            let mut bytes = Vec::new();
            if resp.into_reader().read_to_end(&mut bytes).is_ok() && bytes.len() > 1_000_000 {
                // 登録はキャッシュ成否に関わらず行う (書き込み不可環境でも使える)
                db.load_font_data(bytes.clone());
                if std::fs::write("./font.ttf", &bytes).is_ok() {
                    tracing::info!("render: font.ttf downloaded and cached");
                } else {
                    tracing::info!("render: font downloaded (cache write failed, memory only)");
                }
            } else {
                tracing::warn!("render: font download incomplete");
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "render: font download failed");
        }
    }
}

fn with_font_system<R>(f: impl FnOnce(&mut FontSystem) -> R) -> R {
    let mut guard = FONT_SYSTEM.lock().unwrap();
    if guard.is_none() {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        // font.ttf がなくシステムにも CJK がなければ自動ダウンロード
        ensure_cjk_font(&mut db);
        // TS 版: ./font.ttf を優先登録 (存在すれば — ダウンロードで配置された場合も含む)
        if std::path::Path::new("./font.ttf").exists() {
            let _ = db.load_font_file("./font.ttf");
        }
        *guard = Some(FontSystem::new_with_locale_and_db("ja-JP".to_string(), db));
    }
    f(guard.as_mut().unwrap())
}

fn with_swash<R>(f: impl FnOnce(&mut SwashCache) -> R) -> R {
    let mut guard = SWASH_CACHE.lock().unwrap();
    if guard.is_none() {
        *guard = Some(SwashCache::new());
    }
    f(guard.as_mut().unwrap())
}

/// measureText 相当: テキストのレイアウト幅 (px) を返す
pub fn measure_text(text: &str, size_px: f32) -> f32 {
    measure_text_ex(text, size_px, false)
}

/// 太字対応版
pub fn measure_text_ex(text: &str, size_px: f32, bold: bool) -> f32 {
    with_font_system(|fs| {
        let metrics = Metrics::new(size_px, size_px * 1.3);
        let mut buffer = Buffer::new(fs, metrics);
        let mut attrs = Attrs::new().family(Family::SansSerif);
        if bold {
            attrs = attrs.weight(cosmic_text::Weight::BOLD);
        }
        buffer.set_text(fs, text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(fs, false);
        let mut width = 0f32;
        for run in buffer.layout_runs() {
            width += run.glyphs.iter().map(|g| g.w).sum::<f32>();
        }
        width
    })
}

/// fillText 相当: pixmap の (x, y) をベースライン起点として描画。
/// ctx.font = '{size}px family' + fillText(text, x, y) のセマンティクスに合わせ、
/// y はベースライン位置として扱う (@napi-rs/canvas と同じ)。
pub fn draw_text(pixmap: &mut Pixmap, text: &str, x: f32, y: f32, size_px: f32, color: Color) {
    draw_text_ex(pixmap, text, x, y, size_px, color, false);
}

/// 太字対応版
#[allow(clippy::too_many_arguments)]
pub fn draw_text_ex(
    pixmap: &mut Pixmap,
    text: &str,
    x: f32,
    y: f32,
    size_px: f32,
    color: Color,
    bold: bool,
) {
    let (w, h) = (pixmap.width() as i32, pixmap.height() as i32);
    with_font_system(|fs| {
        let metrics = Metrics::new(size_px, size_px * 1.3);
        let mut buffer = Buffer::new(fs, metrics);
        let mut attrs = Attrs::new().family(Family::SansSerif);
        if bold {
            attrs = attrs.weight(cosmic_text::Weight::BOLD);
        }
        buffer.set_text(fs, text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(fs, false);

        // layout run の y オフセットを考慮するため run.line_y を使う
        let runs: Vec<(f32, Vec<cosmic_text::LayoutGlyph>)> = buffer
            .layout_runs()
            .map(|run| (run.line_y, run.glyphs.to_vec()))
            .collect();

        with_swash(|cache| {
            for (line_y, glyphs) in runs {
                // cosmic-text の glyph 座標は line_y がベースライン相当。
                // fillText の y をベースラインに合わせるため、run 先頭行の
                // line_y (= ascent 相当のオフセット) との差分で調整する。
                // ここでは単一行前提で glyph.physical に (x, y) をそのまま足す。
                let _ = line_y;
                for glyph in glyphs {
                    let physical = glyph.physical((x, y), 1.0);
                    let Some(image) = cache.get_image(fs, physical.cache_key) else {
                        continue;
                    };
                    let ox = physical.x + image.placement.left;
                    let oy = physical.y - image.placement.top;
                    match image.content {
                        cosmic_text::SwashContent::Mask => {
                            blend_mask(
                                pixmap,
                                &image.data,
                                image.placement.width,
                                ox,
                                oy,
                                w,
                                h,
                                color,
                            );
                        }
                        cosmic_text::SwashContent::Color => {
                            blend_color(pixmap, &image.data, image.placement.width, ox, oy, w, h);
                        }
                        cosmic_text::SwashContent::SubpixelMask => {}
                    }
                }
            }
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn blend_mask(
    pixmap: &mut Pixmap,
    data: &[u8],
    stride: u32,
    ox: i32,
    oy: i32,
    w: i32,
    h: i32,
    color: Color,
) {
    let ph = data.len() as u32 / stride.max(1);
    let (cr, cg, cb, ca) = (
        color.red() * 255.0,
        color.green() * 255.0,
        color.blue() * 255.0,
        color.alpha(),
    );
    for gy in 0..ph {
        for gx in 0..stride {
            let alpha = data[(gy * stride + gx) as usize];
            if alpha == 0 {
                continue;
            }
            let px = ox + gx as i32;
            let py = oy + gy as i32;
            if px < 0 || py < 0 || px >= w || py >= h {
                continue;
            }
            let idx = (py as u32 * w as u32 + px as u32) as usize;
            let a = (alpha as f32 / 255.0) * ca;
            let dst = pixmap.pixels_mut()[idx];
            let inv = 1.0 - a;
            let r = (cr * a + dst.red() as f32 * inv) as u8;
            let g = (cg * a + dst.green() as f32 * inv) as u8;
            let b = (cb * a + dst.blue() as f32 * inv) as u8;
            let out_a = (a + dst.alpha() as f32 / 255.0 * inv).min(1.0);
            pixmap.pixels_mut()[idx] =
                tiny_skia::ColorU8::from_rgba(r, g, b, (out_a * 255.0) as u8).premultiply();
        }
    }
}

fn blend_color(pixmap: &mut Pixmap, data: &[u8], stride: u32, ox: i32, oy: i32, w: i32, h: i32) {
    // BGRA 並びのカラービットマップ (絵文字等)
    let ph = data.len() as u32 / (stride.max(1) * 4);
    for gy in 0..ph {
        for gx in 0..stride {
            let base = ((gy * stride + gx) * 4) as usize;
            if base + 3 >= data.len() {
                break;
            }
            let (b, g, r, a) = (data[base], data[base + 1], data[base + 2], data[base + 3]);
            if a == 0 {
                continue;
            }
            let px = ox + gx as i32;
            let py = oy + gy as i32;
            if px < 0 || py < 0 || px >= w || py >= h {
                continue;
            }
            let idx = (py as u32 * w as u32 + px as u32) as usize;
            pixmap.pixels_mut()[idx] = tiny_skia::ColorU8::from_rgba(r, g, b, a).premultiply();
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::Canvas;

    #[test]
    fn text_renders() {
        let mut c = Canvas::with_background(400, 100, "#434343");
        c.draw_text("テスト ABC123", 10.0, 60.0, 35.0, "#e0e4cc");
        let png = c.to_png();
        assert!(png.len() > 500);
        let w = crate::text::measure_text("テスト ABC123", 35.0);
        assert!(w > 100.0, "width {w}");
    }
}
