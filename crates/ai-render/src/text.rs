//! cosmic-text によるテキスト描画。設計書 §8.1。
//! TS 版の ensureFont (utils/font.ts) に相当:
//! - ./font.ttf が存在すればそれを最優先で登録 (TS parity のユーザーオーバーライド)
//! - なければ BIZ UDPゴシック (OFL・モリサワの字幕/サイネージ向けフォント) を
//!   自動ダウンロードして使う
//! - ダウンロード失敗時のみシステムフォントにフォールバック
//! - 旧版が自動保存した font.ttf (Noto) はユーザー指定と区別して BIZ に移行
//!
//! 注意: システムに CJK フォントがある環境では fontdb のフォールバック順で
//! システムフォントが優先されてしまうため、generic sans-serif の解決先を
//! set_sans_serif_family で明示的に固定する。
//!
//! render スパイクで検証済みのグリフ合成パイプラインを使用。

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache};
use std::io::Read;
use std::sync::Mutex;
use tiny_skia::{Color, Pixmap};

static FONT_SYSTEM: Mutex<Option<FontSystem>> = Mutex::new(None);
static SWASH_CACHE: Mutex<Option<SwashCache>> = Mutex::new(None);

/// BIZ UDPゴシックのキャッシュパス (./fonts/)
fn biz_cache_files() -> Vec<std::path::PathBuf> {
    let dir = std::path::Path::new("./fonts");
    ["BIZUDPGothic-Regular.ttf", "BIZUDPGothic-Bold.ttf"]
        .iter()
        .map(|n| dir.join(n))
        .collect()
}

fn biz_cache_complete() -> bool {
    biz_cache_files().iter().all(|p| p.exists())
}

fn download_one_font(name: &'static str) -> Option<Vec<u8>> {
    const BASE: &str = "https://github.com/google/fonts/raw/main/ofl/bizudpgothic";
    // 初回描画を長時間ブロックしないよう短めに打ち切る (並列取得なので
    // 最悪でもこの時間で打ち切られる)
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(8)))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let url = format!("{BASE}/{name}");
    match agent.get(&url).call() {
        Ok(mut resp) => {
            let mut bytes = Vec::new();
            if resp.body_mut().as_reader().read_to_end(&mut bytes).is_ok()
                && bytes.len() > 1_000_000
            {
                Some(bytes)
            } else {
                tracing::warn!(file = name, "render: font download incomplete");
                None
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, file = name, "render: font download failed");
            None
        }
    }
}

/// BIZ UDPゴシックのフォントバイトを取得する。キャッシュがあればファイルから、
/// なければ並列ダウンロード (最悪でもタイムアウト時間で打ち切り)。
/// ダウンロードした場合はメモリ上のバイトを返すので、キャッシュへ書けない
/// 環境でもその場の描画には使える。書き込みはベストエフォート。
fn biz_font_data() -> Option<Vec<(String, Vec<u8>)>> {
    let files = biz_cache_files();
    if biz_cache_complete() {
        let mut out = Vec::new();
        for path in &files {
            match std::fs::read(path) {
                Ok(bytes) if bytes.len() > 1_000_000 => {
                    let name = path.file_name()?.to_string_lossy().to_string();
                    out.push((name, bytes));
                }
                _ => return None,
            }
        }
        return Some(out);
    }
    tracing::info!("render: downloading BIZ UDPGothic");
    let handles: Vec<_> = ["BIZUDPGothic-Regular.ttf", "BIZUDPGothic-Bold.ttf"]
        .iter()
        .map(|n| std::thread::spawn(move || download_one_font(n)))
        .collect();
    let mut out = Vec::new();
    for h in handles {
        out.push(h.join().ok().flatten()?);
    }
    // ベストエフォートでキャッシュ — 書けなくてもメモリ上のバイトで描画する。
    // 書き込み途中のファイルを他スレッドの初回描画が読まないよう、
    // 一意な一時ファイルに書いてからリネームで原子化する (レビュー指摘)
    if std::fs::create_dir_all("./fonts").is_ok() {
        for (path, bytes) in files.iter().zip(out.iter()) {
            // 同一プロセス内で warmup スレッドと初回描画が同時に書きうるため
            // プロセスID+カウンタで一意にする
            static TMP_COUNTER: std::sync::atomic::AtomicUsize =
                std::sync::atomic::AtomicUsize::new(0);
            let uniq = TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tmp = path.with_extension(format!("tmp{}{}", std::process::id(), uniq));
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            } else {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }
    let names = ["BIZUDPGothic-Regular.ttf", "BIZUDPGothic-Bold.ttf"];
    Some(
        out.into_iter()
            .enumerate()
            .map(|(i, b)| (names[i].to_string(), b))
            .collect(),
    )
}

/// 起動時にバックグラウンドスレッドから呼び、フォントキャッシュを温める。
/// これにより初回描画時にネットワーク取得でブロックされることを防ぐ
/// (緊急地震速報の初報遅延対策)
pub fn warm_font_cache() {
    let _ = biz_font_data();
}

/// 日本語グリフを持つフォントがシステムに存在するかの簡易判定
fn has_cjk_font(db: &cosmic_text::fontdb::Database) -> bool {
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

/// fontdb の face から最初のファミリ名を取り出す
fn first_family_of_new_faces(db: &cosmic_text::fontdb::Database, before: usize) -> Option<String> {
    db.faces()
        .nth(before)
        .and_then(|f| f.families.first().map(|(name, _)| name.clone()))
}

fn with_font_system<R>(f: impl FnOnce(&mut FontSystem) -> R) -> R {
    let mut guard = FONT_SYSTEM.lock().unwrap();
    if guard.is_none() {
        let mut db = cosmic_text::fontdb::Database::new();
        db.load_system_fonts();
        // 優先フォントの解決。システムフォントはフォールバック用途にとどめ、
        // generic sans-serif の解決先を明示的に固定しないとシステムの
        // CJK フォントに描画が奪われる (フォールバックはロード順のため)
        let mut resolved = false;
        let custom = std::path::Path::new("./font.ttf");
        if custom.exists() {
            // TS parity: ユーザー配置の font.ttf が最優先。
            // ただし旧バージョンが自動ダウンロードで残した Noto Sans JP の
            // キャッシュはユーザー指定ではないので BIZ への移行を優先する
            let before = db.faces().count();
            if db.load_font_file(custom).is_ok() {
                if let Some(fam) = first_family_of_new_faces(&db, before) {
                    if fam == "Noto Sans JP" {
                        tracing::warn!(
                            "render: ./font.ttf is the old auto-downloaded Noto cache —                              using BIZ UDPGothic instead (remove font.ttf or replace it                              with a different font to override)"
                        );
                    } else {
                        tracing::info!(family = %fam, "render: using ./font.ttf");
                        db.set_sans_serif_family(fam);
                        resolved = true;
                    }
                }
            }
        }
        if !resolved {
            if let Some(data) = biz_font_data() {
                let before = db.faces().count();
                for (_, bytes) in &data {
                    db.load_font_data(bytes.clone());
                }
                if let Some(fam) = first_family_of_new_faces(&db, before) {
                    tracing::info!(family = %fam, "render: using BIZ UDPGothic");
                    db.set_sans_serif_family(fam);
                    resolved = true;
                }
            }
        }
        if !resolved {
            if has_cjk_font(&db) {
                tracing::warn!("render: falling back to system CJK fonts");
            } else {
                tracing::warn!("render: no CJK font available; Japanese text will not render");
            }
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
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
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
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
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
            let a = (f32::from(alpha) / 255.0) * ca;
            let dst = pixmap.pixels_mut()[idx];
            let inv = 1.0 - a;
            let r = (cr * a + f32::from(dst.red()) * inv) as u8;
            let g = (cg * a + f32::from(dst.green()) * inv) as u8;
            let b = (cb * a + f32::from(dst.blue()) * inv) as u8;
            let out_a = (a + f32::from(dst.alpha()) / 255.0 * inv).min(1.0);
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
