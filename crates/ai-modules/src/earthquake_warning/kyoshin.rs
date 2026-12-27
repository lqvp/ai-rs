//! 強震モニタ (NIED) のリアルタイム震度画像から観測点震度を抽出する。
//!
//! ⚠️ 利用上の注意: 強震モニタの観測値は NIED の利用条件で公開ツールへの
//! 転載が禁じられている。本機能は「連合を切断した個人利用の bot」という
//! 運用前提でのみ有効化すること (`kyoshinEnabled`、デフォルト false)。
//!
//! 手法は KyoshinMonitorLib (ingen084, JQuake 作者・MIT) と同じ:
//! RealTimeImg GIF (352x400・1秒毎更新) を取得し、観測点のピクセル色を
//! HSV 空間の多項式でスケール値に変換する。観測点マスタは
//! ingen084/kyoshin-monitor-observation-points (MIT) の intensity-points-v1.json
//! 由来で、ピクセル座標は重複回避の手調整済みスキャン位置が入っている。

use serde::Deserialize;
use std::sync::OnceLock;

#[derive(Debug, Clone, Deserialize)]
pub struct KyoshinPoint {
    pub x: u16,
    pub y: u16,
    pub lat: f32,
    pub lon: f32,
    pub region: String,
    pub name: String,
    #[serde(default)]
    pub suspended: bool,
}

/// 観測点ごとの抽出結果
#[derive(Debug, Clone)]
pub struct KyoshinSample {
    pub lat: f32,
    pub lon: f32,
    /// リアルタイム震度 (-3..7 程度の連続値)
    pub intensity: f64,
    pub region: String,
    pub name: String,
}

static POINTS: OnceLock<Vec<KyoshinPoint>> = OnceLock::new();

/// 埋め込み観測点マスタ (kyoshin_points.json — MIT ライセンスの上流データを縮約)
pub fn observation_points() -> &'static [KyoshinPoint] {
    POINTS.get_or_init(|| {
        serde_json::from_str(include_str!("kyoshin_points.json"))
            .expect("kyoshin_points.json is valid")
    })
}

fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
    let (r, g, b) = (f64::from(r), f64::from(g), f64::from(b));
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    if (min - max).abs() < f64::EPSILON {
        return (0.0, 0.0, max / 255.0);
    }
    let w = max - min;
    let mut h = if (r - max).abs() < f64::EPSILON {
        (g - b) / w
    } else if (g - max).abs() < f64::EPSILON {
        (b - r) / w + 2.0
    } else {
        (r - g) / w + 4.0
    };
    h *= 60.0;
    if h < 0.0 {
        h += 360.0;
    }
    (h, (max - min) / max, max / 255.0)
}

/// 色をリアルタイム震度に変換する。
/// KyoshinMonitorLib ColorConverter.ConvertToScaleAtPolynomialInterpolation の移植
/// (多項式は Qiita NoneType1 の解析に由来)。scale = intensity+3 を 0..10 に正規化したもの
pub fn color_to_intensity(r: u8, g: u8, b: u8) -> f64 {
    let (h, s, v) = rgb_to_hsv(r, g, b);
    let h = h / 360.0;
    // スケールに属さない色 (地図背景等の低彩度・低輝度) は 0 扱い
    let scale = if v <= 0.1 || s <= 0.75 {
        0.0
    } else if h > 0.1476 {
        ((((((280.31 * h - 916.05) * h + 1142.6) * h - 709.95) * h + 234.65) * h - 40.27) * h)
            + 3.2217
    } else if h > 0.001 {
        ((((151.4 * h - 49.32) * h + 6.753) * h - 2.481) * h) + 0.9033
    } else {
        ((-0.005171 * v - 0.3282) * v) + 1.2236
    };
    let scale = scale.max(0.0);
    (scale * 10.0 - 3.0).clamp(-3.0, 7.0)
}

/// 表示用の色: リアルタイム震度を強震モニタのスケール色に戻す。
/// 公式カラーテーブルのアンカー間を線形補間する
pub fn intensity_color(intensity: f64) -> String {
    // (intensity, r, g, b) — 公式スケールの代表色
    const ANCHORS: [(f64, u8, u8, u8); 8] = [
        (-3.0, 0, 0, 205),
        (-1.0, 0, 208, 139),
        (0.0, 63, 250, 54),
        (1.0, 189, 255, 12),
        (2.0, 255, 255, 0),
        (3.0, 255, 221, 0),
        (5.0, 255, 84, 0),
        (7.0, 190, 0, 0),
    ];
    let i = intensity.clamp(-3.0, 7.0);
    let mut idx = 0;
    while idx + 1 < ANCHORS.len() && ANCHORS[idx + 1].0 < i {
        idx += 1;
    }
    let a = ANCHORS[idx];
    let b = ANCHORS[(idx + 1).min(ANCHORS.len() - 1)];
    let t = if (b.0 - a.0).abs() < f64::EPSILON {
        0.0
    } else {
        ((i - a.0) / (b.0 - a.0)).clamp(0.0, 1.0)
    };
    let lerp = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t).round() as u8;
    format!(
        "#{:02X}{:02X}{:02X}",
        lerp(a.1, b.1),
        lerp(a.2, b.2),
        lerp(a.3, b.3)
    )
}

/// GIF を観測点マスタと同じ順序の震度マップにデコードする。
/// 欠測 (透明・休止・範囲外) は None
fn gif_bytes_to_intensity_map(gif_bytes: &[u8]) -> Option<Vec<Option<f64>>> {
    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::Indexed);
    let mut decoder = opts.read_info(gif_bytes).ok()?;
    let palette = decoder.global_palette().map(<[u8]>::to_vec)?;
    let frame = decoder.read_next_frame().ok()??;
    let width = frame.width as usize;
    let height = frame.height as usize;
    // 透明パレットインデックス — 未観測・休止の観測点は透明で配信される。
    // これを背景色として震度変換すると「静穏」と区別がつかないので除外する
    let transparent = frame.transparent;

    let mut out: Vec<Option<f64>> = vec![None; observation_points().len()];
    for (i, p) in observation_points().iter().enumerate() {
        if p.suspended || p.x as usize >= width || p.y as usize >= height {
            continue;
        }
        let raw = frame.buffer[p.y as usize * width + p.x as usize];
        if Some(raw) == transparent {
            continue;
        }
        let idx = raw as usize;
        if idx * 3 + 2 >= palette.len() {
            continue;
        }
        let (r, g, b) = (palette[idx * 3], palette[idx * 3 + 1], palette[idx * 3 + 2]);
        out[i] = Some(color_to_intensity(r, g, b));
    }
    Some(out)
}

fn gif_bytes_to_intensities(gif_bytes: &[u8]) -> Option<Vec<KyoshinSample>> {
    let map = gif_bytes_to_intensity_map(gif_bytes)?;
    let mut out = Vec::new();
    for (i, intensity) in map.iter().enumerate() {
        let Some(intensity) = intensity else {
            continue;
        };
        let p = &observation_points()[i];
        out.push(KyoshinSample {
            lat: p.lat,
            lon: p.lon,
            intensity: *intensity,
            region: p.region.clone(),
            name: p.name.clone(),
        });
    }
    Some(out)
}

// 長周期地震動モニタが HTTPS で配信する強震モニタ画像。
const OBSERVATION_BASE_URL: &str = "https://www.lmoni.bosai.go.jp/img_svr";

pub(super) struct ObservationClient(reqwest::Client);

impl ObservationClient {
    pub(super) fn new() -> reqwest::Result<Self> {
        ai_misskey::bundled_roots_client_builder()
            .https_only(true)
            .timeout(std::time::Duration::from_millis(2500))
            .build()
            .map(Self)
    }

    async fn fetch_frame(
        &self,
        base: &str,
        t: chrono::DateTime<chrono::Utc>,
    ) -> Option<impl AsRef<[u8]> + use<>> {
        let url = format!(
            "{base}/data/map_img/RealTimeImg/jma_s/{date}/{ts}.jma_s.gif",
            date = t.format("%Y%m%d"),
            ts = t.format("%Y%m%d%H%M%S"),
        );
        let resp = self.0.get(url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.bytes().await.ok()
    }

    /// 指定した JST 時刻のフレームを観測点順の震度マップで取得する。
    pub(super) async fn fetch_intensity_map_at(
        &self,
        t: chrono::DateTime<chrono::Utc>,
    ) -> Option<Vec<Option<f64>>> {
        // E2E の合成フレームも HTTPS で取得する。
        let base = std::env::var("KYOSHIN_BASE_URL");
        let bytes = self
            .fetch_frame(base.as_deref().unwrap_or(OBSERVATION_BASE_URL), t)
            .await?;
        gif_bytes_to_intensity_map(bytes.as_ref())
    }
}

/// 最新のリアルタイム震度を取得する。GIF は 1-2 秒遅延で公開されるため
/// 現在時刻 (JST) から遡りながら最大 `max_back_seconds` まで試す。
/// 失敗時は None (呼び出し側は画像なしではなくオーバーレイなしで続行する)
pub async fn fetch_realtime_intensities(max_back_seconds: i64) -> Option<Vec<KyoshinSample>> {
    let now_jst = chrono::Utc::now() + chrono::Duration::hours(9);
    let client = ObservationClient::new().ok()?;
    // 反映遅延を考慮して 2 秒前から遡る
    for back in 2..(2 + max_back_seconds) {
        let t = now_jst - chrono::Duration::seconds(back);
        let Some(bytes) = client.fetch_frame(OBSERVATION_BASE_URL, t).await else {
            continue;
        };
        if let Some(samples) = gif_bytes_to_intensities(bytes.as_ref()) {
            tracing::info!(
                back_seconds = back,
                points = samples.len(),
                "kyoshin: frame parsed"
            );
            return Some(samples);
        }
    }
    tracing::warn!("kyoshin: no frame available");
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn observation_client_rejects_plaintext_requests() {
        let client = ObservationClient::new().expect("observation client");
        let error = client
            .0
            .get("http://localhost")
            .send()
            .await
            .expect_err("plaintext observation URL must be rejected");
        assert!(error.is_builder(), "{error}");
    }

    #[test]
    fn points_loaded() {
        let pts = observation_points();
        assert!(pts.len() > 1500, "points={}", pts.len());
        assert!(pts.iter().any(|p| p.region == "北海道"));
    }

    #[test]
    fn color_conversion_anchors() {
        // 公式スケールの代表色で検証
        // 青 (-3 付近)
        let i = color_to_intensity(0, 0, 205);
        assert!(i < -2.0, "blue -> {i}");
        // 緑 (0 付近)
        let i = color_to_intensity(63, 250, 54);
        assert!((i - 0.0).abs() < 0.6, "green -> {i}");
        // 黄 (2 付近)
        let i = color_to_intensity(255, 255, 0);
        assert!((i - 2.0).abs() < 0.6, "yellow -> {i}");
        // 赤 (高位)
        let i = color_to_intensity(255, 30, 0);
        assert!(i > 4.0, "red -> {i}");
        // 地図背景のような低彩度色は静穏扱い
        let i = color_to_intensity(40, 44, 52);
        assert!(i <= -2.9, "dark gray -> {i}");
    }

    #[test]
    fn intensity_color_roundtrip_hue() {
        assert_eq!(intensity_color(2.0), "#FFFF00");
        assert_eq!(intensity_color(-3.0), "#0000CD");
        // 範囲外はクランプ
        assert_eq!(intensity_color(9.0), "#BE0000");
    }

    #[test]
    fn parses_real_gif() {
        // 実際に取得したフレームでパースを検証 (ネットワーク不要・同梱なし)
        // /tmp/kmoni_test.gif は E2E 環境でのみ存在するため、なければスキップ
        let Ok(bytes) = std::fs::read("/tmp/kmoni_test.gif") else {
            return;
        };
        let samples = gif_bytes_to_intensities(&bytes).expect("parses");
        assert!(samples.len() > 1500, "samples={}", samples.len());
        // 静穏時なので大半は低震度のはず
        let quiet = samples.iter().filter(|s| s.intensity < 0.0).count();
        assert!(quiet as f64 / samples.len() as f64 > 0.5);
    }
}
