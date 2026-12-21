//! chart モジュール。TS 版 `src/modules/chart/` の移植。
//! - 23 時台にインスタンス投稿数チャートを日次投稿
//! - 「チャート」メンションで生成 (フォロワー/投稿指定、それ以外はランダムダミー)
//! - render-chart: 積み上げ棒 + Y 軸 nice-scale

use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use ai_render::Canvas;
use async_trait::async_trait;
use serde::Deserialize;
use std::sync::Arc;

// ---------------- render-chart.ts ----------------

const WIDTH: u32 = 1024 + 256;
const HEIGHT: u32 = 512 + 256;
const MARGIN: f32 = 128.0;
const TITLE_TEXT_SIZE: f32 = 35.0;
const LINE_WIDTH: f32 = 16.0;
const Y_AXIS_THICKNESS: f32 = 2.0;

const BG: &str = "#434343";
const TEXT: &str = "#e0e4cc";
const Y_AXIS: &str = "#5a5a5a";
const DATASET_COLORS: &[&str] = &["#ff4e50", "#c2f725", "#69d2e7", "#f38630", "#f9d423"];

const Y_AXIS_TICKS: i32 = 4;

pub struct Chart {
    pub title: Option<String>,
    pub datasets: Vec<Vec<f64>>,
}

#[allow(clippy::needless_range_loop)]
pub fn render_chart(chart: &Chart) -> Vec<u8> {
    let mut canvas = Canvas::with_background(WIDTH, HEIGHT, BG);

    let chart_area_x = MARGIN;
    let mut chart_area_y = MARGIN;
    let chart_area_width = WIDTH as f32 - MARGIN * 2.0;
    let mut chart_area_height = HEIGHT as f32 - MARGIN * 2.0;

    // タイトル描画
    if let Some(title) = &chart.title {
        let t = Canvas::measure_text(title, TITLE_TEXT_SIZE);
        canvas.draw_text(
            title,
            WIDTH as f32 / 2.0 - t / 2.0,
            128.0,
            TITLE_TEXT_SIZE,
            TEXT,
        );
        chart_area_y += TITLE_TEXT_SIZE;
        chart_area_height -= TITLE_TEXT_SIZE;
    }

    // データが空だと以降の計算が 0 除算/Infinity になるため背景のみ返す (TS parity)
    if chart.datasets.is_empty() || chart.datasets[0].is_empty() {
        return canvas.to_png();
    }

    let x_axis_count = chart.datasets[0].len();
    let serieses = chart.datasets.len();
    // 系列ごとに長さが違うと chart.datasets[series][x] が範囲外 panic する。
    if chart.datasets.iter().any(|d| d.len() != x_axis_count) {
        return canvas.to_png();
    }

    let mut lower_bound = f64::INFINITY;
    let mut upper_bound = f64::NEG_INFINITY;
    for x in 0..x_axis_count {
        let mut v = 0.0;
        for series in 0..serieses {
            v += chart.datasets[series][x];
        }
        if v > upper_bound {
            upper_bound = v;
        }
        if v < lower_bound {
            lower_bound = v;
        }
    }

    let y_axis_steps = nice_scale(lower_bound, upper_bound, Y_AXIS_TICKS);
    let y_axis_steps_min = y_axis_steps[0];
    let y_axis_steps_max = y_axis_steps[y_axis_steps.len() - 1];
    let y_axis_range = y_axis_steps_max - y_axis_steps_min;

    // 全データ 0 のとき 0 除算になるため早期リターン (TS parity)
    if !y_axis_range.is_finite() || y_axis_range == 0.0 {
        return canvas.to_png();
    }

    // Y 軸
    for i in 0..y_axis_steps.len() {
        let step = y_axis_steps[y_axis_steps.len() - i - 1];
        let y = i as f32 * (chart_area_height / (y_axis_steps.len() - 1) as f32);
        canvas.stroke_line_ex(
            chart_area_x,
            chart_area_y + y,
            chart_area_x + chart_area_width,
            chart_area_y + y,
            Y_AXIS_THICKNESS,
            Y_AXIS,
            1.0,
            ai_render::LineCap::Round,
        );
        // ステップ値: TS は step.toString() — 整数値が多いが小数もあり得る
        let label = format_step(step);
        canvas.draw_text(&label, chart_area_x, chart_area_y + y - 8.0, 20.0, TEXT);
    }

    // 正規化
    let mut new_datasets: Vec<Vec<f64>> = vec![Vec::new(); serieses];
    for x in 0..x_axis_count {
        for series in 0..serieses {
            new_datasets[series].push(chart.datasets[series][x] / y_axis_range);
        }
    }

    let per_x_axis_width = chart_area_width / x_axis_count as f32;

    let mut new_upper_bound = f64::NEG_INFINITY;
    for x in 0..x_axis_count {
        let mut v = 0.0;
        for series in 0..serieses {
            v += new_datasets[series][x];
        }
        if v > new_upper_bound {
            new_upper_bound = v;
        }
    }
    if !new_upper_bound.is_finite() || new_upper_bound == 0.0 || y_axis_steps_max == 0.0 {
        return canvas.to_png();
    }

    // X 軸 (積み上げ棒、古いほど薄く)
    for x in 0..x_axis_count {
        let mut heights = Vec::with_capacity(serieses);
        for series in 0..serieses {
            let v = new_datasets[series][x];
            let v_height = (v / new_upper_bound) as f32
                * (chart_area_height
                    - ((y_axis_steps_max - upper_bound) / y_axis_steps_max) as f32
                        * chart_area_height);
            heights.push(v_height);
        }

        for series in (0..serieses).rev() {
            let color = DATASET_COLORS[series % DATASET_COLORS.len()];
            let mut total = 0.0f32;
            for h in heights.iter().take(series) {
                total += h;
            }
            let height = heights[series];
            let x_pos = chart_area_x
                + per_x_axis_width * (x_axis_count - 1 - x) as f32
                + per_x_axis_width / 2.0;
            let y_top = chart_area_y + chart_area_height - (total + height);
            let y_bottom = chart_area_y + chart_area_height - total;
            let alpha = 1.0 - x as f32 / x_axis_count as f32;
            canvas.stroke_line_ex(
                x_pos,
                y_top,
                x_pos,
                y_bottom,
                LINE_WIDTH,
                color,
                alpha,
                ai_render::LineCap::Round,
            );
        }
    }

    canvas.to_png()
}

/// JS の number → string に近い整形 (整数なら小数点なし)
fn format_step(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// TS 版 calcChartStepSize
pub fn calc_chart_step_size(range: f64, tiks: i32) -> f64 {
    let temp_step = range / f64::from(tiks);
    if temp_step <= 0.0 || !temp_step.is_finite() {
        return f64::NAN;
    }
    let mag = temp_step.log10().floor();
    let mag_pow = 10f64.powf(mag);
    let mag_msd = (temp_step / mag_pow).trunc();
    mag_msd * mag_pow
}

fn nice_scale(lower_bound: f64, upper_bound: f64, ticks: i32) -> Vec<f64> {
    if lower_bound == 0.0 && upper_bound == 0.0 {
        return vec![0.0];
    }
    let range = upper_bound - lower_bound;
    let mut tiks = ticks + 1;
    if tiks < 2 {
        tiks = 2;
    } else if tiks > 2 {
        tiks -= 2;
    }
    let step_size = calc_chart_step_size(range, tiks);
    // 定数データだと range == 0 で NaN/0 になり while が終わらない (TS parity)
    if !step_size.is_finite() || step_size <= 0.0 {
        return vec![lower_bound];
    }
    let lb = step_size * (lower_bound / step_size).floor();
    let ub = step_size * (upper_bound / step_size).ceil();
    let mut steps = Vec::new();
    let mut val = lb;
    while val <= ub {
        steps.push(val);
        val += step_size;
    }
    steps
}

// ---------------- index.ts ----------------

#[derive(Deserialize)]
struct Diffs {
    normal: Vec<f64>,
    reply: Vec<f64>,
    renote: Vec<f64>,
}

#[derive(Deserialize)]
struct UserNotesChartResponse {
    diffs: Diffs,
}

#[derive(Deserialize)]
struct FollowersTotal {
    total: Vec<f64>,
}

#[derive(Deserialize)]
struct UserFollowingChartResponse {
    local: FollowersTotalWrap,
    remote: FollowersTotalWrap,
}

#[derive(Deserialize)]
struct FollowersTotalWrap {
    followers: FollowersTotal,
}

#[derive(Deserialize)]
struct InstanceNotesChartResponse {
    local: InstanceLocal,
}

#[derive(Deserialize)]
struct InstanceLocal {
    diffs: Diffs,
}

pub struct ChartModule;

impl ChartModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    async fn gen_chart(
        ctx: &ModuleContext,
        kind: &str,
        user: Option<(&str, &str)>, // (user_id, username)
    ) -> anyhow::Result<ai_misskey::DriveFile> {
        let chart = if kind == "userNotes" {
            let (user_id, username) = user.expect("userNotes requires user");
            let data: UserNotesChartResponse = ctx
                .runtime
                .api
                .api(
                    "charts/user/notes",
                    &serde_json::json!({ "span": "day", "limit": 30, "userId": user_id }),
                    true,
                )
                .await?;
            Chart {
                title: Some(format!("@{username}さんの投稿数")),
                datasets: vec![data.diffs.normal, data.diffs.reply, data.diffs.renote],
            }
        } else if kind == "followers" {
            let (user_id, username) = user.expect("followers requires user");
            let data: UserFollowingChartResponse = ctx
                .runtime
                .api
                .api(
                    "charts/user/following",
                    &serde_json::json!({ "span": "day", "limit": 30, "userId": user_id }),
                    true,
                )
                .await?;
            Chart {
                title: Some(format!("@{username}さんのフォロワー数")),
                datasets: vec![data.local.followers.total, data.remote.followers.total],
            }
        } else if kind == "notes" {
            let data: InstanceNotesChartResponse = ctx
                .runtime
                .api
                .api(
                    "charts/notes",
                    &serde_json::json!({ "span": "day", "limit": 30 }),
                    true,
                )
                .await?;
            Chart {
                title: None,
                datasets: vec![
                    data.local.diffs.normal,
                    data.local.diffs.reply,
                    data.local.diffs.renote,
                ],
            }
        } else {
            // random ダミーデータ (TS parity — Math.random ベースで再現不要)
            use rand::RngExt;
            let mut rng = rand::rng();
            let suffixes = ["の売り上げ", "の消費", "の生産"];
            let limit = 30;
            let diff_range = 150.0f64;
            let dataset_count = 1 + rng.random_range(0..3);
            let mut datasets = Vec::new();
            for _ in 0..dataset_count {
                let mut values = vec![rng.random::<f64>() * 1000.0];
                for i in 1..limit {
                    let prev = values[i - 1];
                    values.push(prev + rng.random::<f64>() * (diff_range * 2.0) - diff_range);
                }
                datasets.push(values);
            }
            let item =
                crate::vocabulary::ITEMS[rng.random_range(0..crate::vocabulary::ITEMS.len())];
            let suffix = suffixes[rng.random_range(0..suffixes.len())];
            Chart {
                title: Some(format!("{item}{suffix}")),
                datasets,
            }
        };

        let img = render_chart(&chart);
        let file = ctx
            .runtime
            .api
            .upload_drive_file(img, "chart.png", "image/png")
            .await?;
        Ok(file)
    }

    async fn post(ctx: &ModuleContext) {
        let now = chrono::Utc::now().with_timezone(&chrono_tz::Asia::Tokyo);
        if chrono::Timelike::hour(&now) != 23 {
            return;
        }
        let date = now.format("%Y-%m-%d").to_string();

        #[derive(serde::Serialize, serde::Deserialize, Default)]
        struct ChartData {
            #[serde(rename = "lastPosted", default)]
            last_posted: String,
        }

        let data: ChartData = ctx.get_data().await.ok().flatten().unwrap_or_default();
        if data.last_posted == date {
            return;
        }
        let mut data = data;
        data.last_posted = date.clone();
        let _ = ctx.set_data(&data).await;

        tracing::info!("chart: time to chart");
        match Self::gen_chart(ctx, "notes", None).await {
            Ok(file) => {
                let text = ctx.runtime.serifs.get("chart.post", &[]);
                if let Err(e) = ctx
                    .runtime
                    .api
                    .create_note(ai_misskey::CreateNote {
                        text: Some(text),
                        file_ids: Some(vec![file.id]),
                        ..Default::default()
                    })
                    .await
                {
                    tracing::warn!(error = %e, "chart: post failed");
                }
            }
            Err(e) => tracing::warn!(error = %e, "chart: gen failed"),
        }
    }
}

#[async_trait]
impl Module for ChartModule {
    fn name(&self) -> &'static str {
        "chart"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        if !ctx.runtime.config.features.chart {
            return Ok(InstallOutcome::Disabled);
        }
        ctx.spawn({
            let ctx2 = ctx.clone();
            async move {
                Self::post(&ctx2).await;
            }
        });
        ctx.every(
            std::time::Duration::from_secs(180),
            move |task_ctx| async move {
                Self::post(&task_ctx).await;
            },
        );
        Ok(InstallOutcome::Active)
    }

    async fn on_mention(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        let Some(text) = &msg.text else {
            return Ok(MentionResult::Pass);
        };
        if !crate::util::msg_includes(text, &["チャート"]) {
            return Ok(MentionResult::Pass);
        }
        tracing::info!("chart: requested");

        let mut kind = "random";
        if crate::util::msg_includes(text, &["フォロワー"]) {
            kind = "followers";
        }
        if crate::util::msg_includes(text, &["投稿"]) {
            kind = "userNotes";
        }

        match Self::gen_chart(ctx, kind, Some((&msg.user_id, &msg.username))).await {
            Ok(file) => {
                let text = ctx.runtime.serifs.get("chart.foryou", &[]);
                if let Err(e) = crate::util::reply_note_with(
                    ctx,
                    msg,
                    text,
                    Some(serde_json::json!({ "fileIds": [file.id] })),
                )
                .await
                {
                    tracing::warn!(error = %e, "chart: reply failed");
                }
            }
            Err(e) => tracing::warn!(error = %e, "chart: gen failed"),
        }
        Ok(MentionResult::handled_with_reaction("like"))
    }
}

#[cfg(test)]
mod tests {
    use super::{calc_chart_step_size, render_chart, Chart};

    #[test]
    fn step_size() {
        // TS アルゴリズムの実動作: tempStep/range に応じた msd*10^mag
        assert_eq!(calc_chart_step_size(100.0, 3), 30.0);
        assert_eq!(calc_chart_step_size(55.0, 3), 10.0);
        assert_eq!(calc_chart_step_size(7.0, 3), 2.0);
    }

    #[test]
    fn render_smoke() {
        let chart = Chart {
            title: Some("テストチャート".to_string()),
            datasets: vec![
                vec![10.0, 20.0, 15.0, 30.0, 25.0],
                vec![5.0, 8.0, 3.0, 12.0, 9.0],
            ],
        };
        let png = render_chart(&chart);
        assert_eq!(&png[1..4], b"PNG");
        assert!(png.len() > 5_000);
        let _ = std::fs::write("/tmp/chart-render-check.png", &png);
    }

    #[test]
    fn render_empty() {
        let chart = Chart {
            title: None,
            datasets: vec![],
        };
        let png = render_chart(&chart);
        assert_eq!(&png[1..4], b"PNG");
    }

    #[test]
    fn render_all_zero() {
        let chart = Chart {
            title: None,
            datasets: vec![vec![0.0, 0.0, 0.0]],
        };
        let png = render_chart(&chart);
        assert_eq!(&png[1..4], b"PNG");
    }
}
