//! maze モジュール。TS 版 `src/modules/maze/` の移植。
//! - gen-maze: シード deterministic な迷路生成 (random-seed = UHEPRNG)
//! - render-maze: 4096px PNG 描画 (tiny-skia)
//! - 22 時台に 1 日 1 回投稿 + 「迷路」メンションで生成 (3 秒遅延)
//!
//! RNG は ai-render::UhePrng (JS ビット exact 移植) を使うため、
//! 同じシードからは TS 版と完全に同じ迷路が生成される。

use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use ai_render::UhePrng;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

// ---------------- cell types (maze.ts) ----------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellType {
    Void,
    Empty,
    Left,
    Right,
    Top,
    Bottom,
    LeftTop,
    LeftBottom,
    RightTop,
    RightBottom,
    LeftRightTop,
    LeftRightBottom,
    LeftTopBottom,
    RightTopBottom,
    LeftRight,
    TopBottom,
    Cross,
}

use CellType::{
    Bottom, Cross, Empty, Left, LeftBottom, LeftRight, LeftRightBottom, LeftRightTop, LeftTop,
    LeftTopBottom, Right, RightBottom, RightTop, RightTopBottom, Top, TopBottom, Void,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    Left,
    Right,
    Top,
    Bottom,
}

/// cellVariants[cell].digg[dir] — 掘った場合にそのセルが何になるか。
/// null 相当は「掘れない」で None。
fn digg_result(cell: CellType, dir: Dir) -> Option<CellType> {
    use CellType as C;
    use Dir as D;
    match (cell, dir) {
        (C::Empty, D::Left) => Some(C::Left),
        (C::Empty, D::Right) => Some(C::Right),
        (C::Empty, D::Top) => Some(C::Top),
        (C::Empty, D::Bottom) => Some(C::Bottom),

        (C::Left, D::Right) => Some(C::LeftRight),
        (C::Left, D::Top) => Some(C::LeftTop),
        (C::Left, D::Bottom) => Some(C::LeftBottom),

        (C::Right, D::Left) => Some(C::LeftRight),
        (C::Right, D::Top) => Some(C::RightTop),
        (C::Right, D::Bottom) => Some(C::RightBottom),

        (C::Top, D::Left) => Some(C::LeftTop),
        (C::Top, D::Right) => Some(C::RightTop),
        (C::Top, D::Bottom) => Some(C::TopBottom),

        (C::Bottom, D::Left) => Some(C::LeftBottom),
        (C::Bottom, D::Right) => Some(C::RightBottom),
        (C::Bottom, D::Top) => Some(C::TopBottom),

        (C::LeftTop, D::Right) => Some(C::LeftRightTop),
        (C::LeftTop, D::Bottom) => Some(C::LeftTopBottom),

        (C::LeftBottom, D::Right) => Some(C::LeftRightBottom),
        (C::LeftBottom, D::Top) => Some(C::LeftTopBottom),

        (C::RightTop, D::Left) => Some(C::LeftRightTop),
        (C::RightTop, D::Bottom) => Some(C::RightTopBottom),

        (C::RightBottom, D::Left) => Some(C::LeftRightBottom),
        (C::RightBottom, D::Top) => Some(C::RightTopBottom),

        (C::LeftRight, D::Top) => Some(C::LeftRightTop),
        (C::LeftRight, D::Bottom) => Some(C::LeftRightBottom),

        (C::TopBottom, D::Left) => Some(C::LeftTopBottom),
        (C::TopBottom, D::Right) => Some(C::RightTopBottom),

        (C::Cross, _) => Some(C::Cross),
        _ => None,
    }
}

/// cellVariants[cell].cross[dir] — 既に通り抜け可能か
fn cross_through(cell: CellType, dir: Dir) -> bool {
    use CellType as C;
    use Dir as D;
    matches!(
        (cell, dir),
        (C::LeftRight, D::Top | D::Bottom) | (C::TopBottom, D::Left | D::Right)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MazeComplexity {
    VeryEasy,
    Easy,
    Hard,
    VeryHard,
    Ai,
}

// ---------------- gen-maze.ts ----------------

#[allow(clippy::needless_range_loop)]
pub fn gen_maze(seed: &str, complexity: Option<MazeComplexity>) -> Vec<Vec<CellType>> {
    let mut rand = UhePrng::create(seed);

    let maze_size = match complexity {
        Some(MazeComplexity::VeryEasy) => 3 + rand.rand(3) as usize,
        Some(MazeComplexity::Easy) => 8 + rand.rand(8) as usize,
        Some(MazeComplexity::Hard) => 22 + rand.rand(13) as usize,
        Some(MazeComplexity::VeryHard) => 40 + rand.rand(20) as usize,
        Some(MazeComplexity::Ai) => 100,
        None => 11 + rand.rand(21) as usize,
    };

    let donut = rand.rand(3) == 0;
    let donut_width = 1 + maze_size / 8 + rand.rand((maze_size / 4).max(1) as u32) as usize;

    let straight_mode = rand.rand(3) == 0;
    let straightness = 5 + rand.rand(10);

    let mut maze = vec![vec![Empty; maze_size]; maze_size];

    if donut {
        for y in 0..maze_size {
            for x in 0..maze_size {
                if x > donut_width
                    && x + 1 + donut_width < maze_size
                    && y > donut_width
                    && y + 1 + donut_width < maze_size
                {
                    maze[x][y] = Void;
                }
            }
        }
    }

    fn check_diggable(maze: &[Vec<CellType>], x: i64, y: i64, dir: Dir) -> bool {
        let size = maze.len() as i64;
        if x < 0 || y < 0 || x >= size || y >= size {
            return false;
        }
        if digg_result(maze[x as usize][y as usize], dir).is_none() {
            return false;
        }
        let (nx, ny) = match dir {
            Dir::Top => (x, y - 1),
            Dir::Bottom => (x, y + 1),
            Dir::Left => (x - 1, y),
            Dir::Right => (x + 1, y),
        };
        if nx < 0 || ny < 0 || nx >= size || ny >= size {
            return false;
        }
        let cell = maze[nx as usize][ny as usize];
        if cell == Void {
            return false;
        }
        if cell == Empty {
            return true;
        }
        if cross_through(cell, dir) && check_diggable(maze, nx, ny, dir) {
            return true;
        }
        false
    }

    fn digg_from(
        maze: &mut [Vec<CellType>],
        rand: &mut UhePrng,
        straight_mode: bool,
        straightness: u32,
        mut x: i64,
        mut y: i64,
        mut prev_dir: Option<Dir>,
    ) {
        // 再帰で 100x100 の迷路を掘るとスタックオーバーフローするため、
        // 同じ一本道探索をループで実装する (探索の分岐は元々ない)。
        loop {
            let up = check_diggable(maze, x, y, Dir::Top);
            let right = check_diggable(maze, x, y, Dir::Right);
            let down = check_diggable(maze, x, y, Dir::Bottom);
            let left = check_diggable(maze, x, y, Dir::Left);

            if !up && !right && !down && !left {
                return;
            }

            let mut dirs = Vec::new();
            if up {
                dirs.push(Dir::Top);
            }
            if right {
                dirs.push(Dir::Right);
            }
            if down {
                dirs.push(Dir::Bottom);
            }
            if left {
                dirs.push(Dir::Left);
            }

            let dir = if straight_mode && rand.rand(straightness) != 0 {
                if let Some(pd) = prev_dir {
                    if dirs.contains(&pd) {
                        pd
                    } else {
                        dirs[rand.rand(dirs.len() as u32) as usize]
                    }
                } else {
                    dirs[rand.rand(dirs.len() as u32) as usize]
                }
            } else {
                dirs[rand.rand(dirs.len() as u32) as usize]
            };

            maze[x as usize][y as usize] = digg_result(maze[x as usize][y as usize], dir).unwrap();

            let (nx, ny, fill) = match dir {
                Dir::Top => (x, y - 1, Bottom),
                Dir::Right => (x + 1, y, Left),
                Dir::Bottom => (x, y + 1, Top),
                Dir::Left => (x - 1, y, Right),
            };
            maze[nx as usize][ny as usize] = if maze[nx as usize][ny as usize] == Empty {
                fill
            } else {
                Cross
            };
            x = nx;
            y = ny;
            prev_dir = Some(dir);
        }
    }

    // start digg
    let mut non_void: Vec<(i64, i64)> = Vec::new();
    for y in 0..maze_size as i64 {
        for x in 0..maze_size as i64 {
            if maze[x as usize][y as usize] != Void {
                non_void.push((x, y));
            }
        }
    }
    if non_void.is_empty() {
        return maze;
    }
    let origin = non_void[rand.rand(non_void.len() as u32) as usize];
    digg_from(
        &mut maze,
        &mut rand,
        straight_mode,
        straightness,
        origin.0,
        origin.1,
        None,
    );

    loop {
        let mut non_empty: Vec<(i64, i64)> = Vec::new();
        for y in 0..maze_size as i64 {
            for x in 0..maze_size as i64 {
                let cell = maze[x as usize][y as usize];
                if cell != Empty && cell != Void && cell != Cross {
                    non_empty.push((x, y));
                }
            }
        }
        // 掘れるセルが無いのに Empty が残っていると無限ループになるため、
        // その場合は打ち切る (異常系でもハングさせない)。
        if non_empty.is_empty() {
            break;
        }
        let pos = non_empty[rand.rand(non_empty.len() as u32) as usize];
        digg_from(
            &mut maze,
            &mut rand,
            straight_mode,
            straightness,
            pos.0,
            pos.1,
            None,
        );

        let mut has_empty = false;
        'outer: for y in 0..maze_size {
            for x in 0..maze_size {
                if maze[x][y] == Empty {
                    has_empty = true;
                    break 'outer;
                }
            }
        }
        if !has_empty {
            break;
        }
    }

    maze
}

// ---------------- themes.ts ----------------

#[derive(Clone, Copy)]
struct Theme {
    bg1: &'static str,
    bg2: &'static str,
    wall: &'static str,
    road: &'static str,
    marker: &'static str,
}

const THEMES: &[Theme] = &[
    Theme {
        bg1: "#C1D9CE",
        bg2: "#F2EDD5",
        wall: "#0F8AA6",
        road: "#C1D9CE",
        marker: "#84BFBF",
    },
    Theme {
        bg1: "#17275B",
        bg2: "#1F2E67",
        wall: "#17275B",
        road: "#6A77A4",
        marker: "#E6E5E3",
    },
    Theme {
        bg1: "#BFD962",
        bg2: "#EAF2AC",
        wall: "#1E4006",
        road: "#BFD962",
        marker: "#74A608",
    },
    Theme {
        bg1: "#C0CCB8",
        bg2: "#FFE2C0",
        wall: "#664A3C",
        road: "#FFCB99",
        marker: "#E78F72",
    },
    Theme {
        bg1: "#101010",
        bg2: "#151515",
        wall: "#909090",
        road: "#202020",
        marker: "#606060",
    },
    Theme {
        bg1: "#e0e0e0",
        bg2: "#f2f2f2",
        wall: "#a0a0a0",
        road: "#e0e0e0",
        marker: "#707070",
    },
    Theme {
        bg1: "#7DE395",
        bg2: "#D0F3CF",
        wall: "#349D9E",
        road: "#7DE395",
        marker: "#56C495",
    },
    Theme {
        bg1: "#C9EEEA",
        bg2: "#DBF4F1",
        wall: "#4BC6B9",
        road: "#C9EEEA",
        marker: "#19A89D",
    },
    Theme {
        bg1: "#1e231b",
        bg2: "#27331e",
        wall: "#67b231",
        road: "#385622",
        marker: "#78d337",
    },
];

// ---------------- render-maze.ts ----------------

#[allow(clippy::needless_range_loop)]
pub fn render_maze(seed: &str, maze: &[Vec<CellType>]) -> Vec<u8> {
    let mut rand = UhePrng::create(seed);
    let maze_size = maze.len();

    let colors = THEMES[rand.rand(THEMES.len() as u32) as usize];

    const IMAGE_SIZE: f32 = 4096.0;
    const MARGIN: f32 = 96.0 * 4.0;
    let maze_area_size = IMAGE_SIZE - MARGIN * 2.0;

    let mut canvas =
        ai_render::Canvas::with_background(IMAGE_SIZE as u32, IMAGE_SIZE as u32, colors.bg1);
    canvas.fill_rect(
        MARGIN / 2.0,
        MARGIN / 2.0,
        IMAGE_SIZE - MARGIN,
        IMAGE_SIZE - MARGIN,
        colors.bg2,
    );

    #[allow(clippy::too_many_arguments)]
    fn draw_cell(
        canvas: &mut ai_render::Canvas,
        rand: &mut UhePrng,
        colors: &Theme,
        x: f32,
        y: f32,
        size: f32,
        left: bool,
        right: bool,
        top: bool,
        bottom: bool,
        mark: bool,
    ) {
        let wall_thickness = size / 6.0;
        let margin = size / 6.0;
        let marker_margin = size / 3.0;

        if left {
            canvas.fill_rect(
                x,
                y + margin,
                size - margin,
                size - margin * 2.0,
                colors.road,
            );
        }
        if right {
            canvas.fill_rect(
                x + margin,
                y + margin,
                size - margin,
                size - margin * 2.0,
                colors.road,
            );
        }
        if top {
            canvas.fill_rect(
                x + margin,
                y,
                size - margin * 2.0,
                size - margin,
                colors.road,
            );
        }
        if bottom {
            canvas.fill_rect(
                x + margin,
                y + margin,
                size - margin * 2.0,
                size - margin,
                colors.road,
            );
        }

        if mark {
            canvas.fill_rect(
                x + marker_margin,
                y + marker_margin,
                size - marker_margin * 2.0,
                size - marker_margin * 2.0,
                colors.marker,
            );
        }

        macro_rules! line {
            ($ax:expr, $ay:expr, $bx:expr, $by:expr) => {
                canvas.stroke_line(
                    x + $ax,
                    y + $ay,
                    x + $bx,
                    y + $by,
                    wall_thickness,
                    colors.wall,
                )
            };
        }

        if left && right && top && bottom {
            if rand.rand(2) == 0 {
                line!(0.0, margin, size, margin); // ─ 上
                line!(0.0, size - margin, size, size - margin); // ─ 下
                line!(margin, 0.0, margin, margin); // │ 左上
                line!(size - margin, 0.0, size - margin, margin); // │ 右上
                line!(margin, size - margin, margin, size); // │ 左下
                line!(size - margin, size - margin, size - margin, size); // │ 右下
            } else {
                line!(margin, 0.0, margin, size); // │ 左
                line!(size - margin, 0.0, size - margin, size); // │ 右
                line!(0.0, margin, margin, margin); // ─ 左上
                line!(size - margin, margin, size, margin); // ─ 右上
                line!(0.0, size - margin, margin, size - margin); // ─ 左下
                line!(size - margin, size - margin, size, size - margin); // ─ 右下
            }
            return;
        }

        // ─
        if left && right && !top && !bottom {
            line!(0.0, margin, size, margin);
            line!(0.0, size - margin, size, size - margin);
            return;
        }

        // │
        if !left && !right && top && bottom {
            line!(margin, 0.0, margin, size);
            line!(size - margin, 0.0, size - margin, size);
            return;
        }

        // 左行き止まり
        if !left && right && !top && !bottom {
            line!(margin, margin, size, margin);
            line!(margin, margin, margin, size - margin);
            line!(margin, size - margin, size, size - margin);
            return;
        }

        // 右行き止まり
        if left && !right && !top && !bottom {
            line!(0.0, margin, size - margin, margin);
            line!(size - margin, margin, size - margin, size - margin);
            line!(0.0, size - margin, size - margin, size - margin);
            return;
        }

        // 上行き止まり
        if !left && !right && !top && bottom {
            line!(margin, margin, size - margin, margin);
            line!(margin, margin, margin, size);
            line!(size - margin, margin, size - margin, size);
            return;
        }

        // 下行き止まり
        if !left && !right && top && !bottom {
            line!(margin, size - margin, size - margin, size - margin);
            line!(margin, 0.0, margin, size - margin);
            line!(size - margin, 0.0, size - margin, size - margin);
            return;
        }

        // ┌
        if !left && !top && right && bottom {
            line!(margin, margin, size, margin);
            line!(margin, margin, margin, size);
            line!(size - margin, size - margin, size, size - margin);
            line!(size - margin, size - margin, size - margin, size);
            return;
        }

        // ┐
        if left && !right && !top && bottom {
            line!(0.0, margin, size - margin, margin);
            line!(size - margin, margin, size - margin, size);
            line!(0.0, size - margin, margin, size - margin);
            line!(margin, size - margin, margin, size);
            return;
        }

        // └
        if !left && right && top && !bottom {
            line!(margin, 0.0, margin, size - margin);
            line!(margin, size - margin, size, size - margin);
            line!(size - margin, 0.0, size - margin, margin);
            line!(size - margin, margin, size, margin);
            return;
        }

        // ┘
        if left && !right && top && !bottom {
            line!(margin, 0.0, margin, margin);
            line!(0.0, margin, margin, margin);
            line!(size - margin, 0.0, size - margin, size - margin);
            line!(0.0, size - margin, size - margin, size - margin);
            return;
        }

        // ├
        if !left && right && top && bottom {
            line!(margin, 0.0, margin, size);
            line!(size - margin, 0.0, size - margin, margin);
            line!(size - margin, margin, size, margin);
            line!(size - margin, size - margin, size, size - margin);
            line!(size - margin, size - margin, size - margin, size);
            return;
        }

        // ┤
        if left && !right && top && bottom {
            line!(size - margin, 0.0, size - margin, size);
            line!(margin, 0.0, margin, margin);
            line!(0.0, margin, margin, margin);
            line!(0.0, size - margin, margin, size - margin);
            line!(margin, size - margin, margin, size);
            return;
        }

        // ┬
        if left && right && !top && bottom {
            line!(0.0, margin, size, margin);
            line!(0.0, size - margin, margin, size - margin);
            line!(margin, size - margin, margin, size);
            line!(size - margin, size - margin, size, size - margin);
            line!(size - margin, size - margin, size - margin, size);
            return;
        }

        // ┴
        if left && right && top && !bottom {
            line!(0.0, size - margin, size, size - margin);
            line!(margin, 0.0, margin, margin);
            line!(0.0, margin, margin, margin);
            line!(size - margin, 0.0, size - margin, margin);
            line!(size - margin, margin, size, margin);
        }
    }

    let cell_size = maze_area_size / maze_size as f32;

    for x in 0..maze_size {
        for y in 0..maze_size {
            let actual_x = MARGIN + cell_size * x as f32;
            let actual_y = MARGIN + cell_size * y as f32;
            let cell = maze[x][y];
            let mark = (x == 0 && y == 0) || (x == maze_size - 1 && y == maze_size - 1);

            let (l, r, t, b) = match cell {
                Left => (true, false, false, false),
                Right => (false, true, false, false),
                Top => (false, false, true, false),
                Bottom => (false, false, false, true),
                LeftTop => (true, false, true, false),
                LeftBottom => (true, false, false, true),
                RightTop => (false, true, true, false),
                RightBottom => (false, true, false, true),
                LeftRightTop => (true, true, true, false),
                LeftRightBottom => (true, true, false, true),
                LeftTopBottom => (true, false, true, true),
                RightTopBottom => (false, true, true, true),
                LeftRight => (true, true, false, false),
                TopBottom => (false, false, true, true),
                Cross => (true, true, true, true),
                _ => continue,
            };
            draw_cell(
                &mut canvas,
                &mut rand,
                &colors,
                actual_x,
                actual_y,
                cell_size,
                l,
                r,
                t,
                b,
                mark,
            );
        }
    }

    canvas.to_png()
}

// ---------------- index.ts ----------------

pub struct MazeModule;

impl MazeModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    async fn gen_maze_file(
        ctx: &ModuleContext,
        seed: &str,
        size: Option<MazeComplexity>,
    ) -> anyhow::Result<ai_misskey::DriveFile> {
        let maze = gen_maze(seed, size);
        let data = render_maze(seed, &maze);
        let file = ctx
            .runtime
            .api
            .upload_drive_file(data, "maze.png", "image/png")
            .await?;
        Ok(file)
    }

    async fn post(ctx: &ModuleContext) {
        // 22 時台のみ (JST)
        let now = chrono::Utc::now().with_timezone(&chrono_tz::Asia::Tokyo);
        if chrono::Timelike::hour(&now) != 22 {
            return;
        }
        let date = now.format("%Y-%m-%d").to_string();

        #[derive(Serialize, Deserialize, Default)]
        struct MazeData {
            #[serde(rename = "lastPosted", default)]
            last_posted: String,
        }

        let data: MazeData = ctx.get_data().await.ok().flatten().unwrap_or_default();
        if data.last_posted == date {
            return;
        }
        // 投稿済みマークを先に保存してから生成に入る。
        // 1 日 1 回の投稿で競合は起きにくいが、review-fixes の
        // update_module_data 合并後は不可分更新に切り替える
        let mut data = data;
        data.last_posted = date.clone();
        let _ = ctx.set_data(&data).await;

        tracing::info!("maze: time to maze");
        match Self::gen_maze_file(ctx, &date, None).await {
            Ok(file) => {
                let text = ctx.runtime.serifs.get("maze.post", &[]);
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
                    tracing::warn!(error = %e, "maze: post failed");
                }
            }
            Err(e) => tracing::warn!(error = %e, "maze: gen failed"),
        }
    }
}

#[async_trait]
impl Module for MazeModule {
    fn name(&self) -> &'static str {
        "maze"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        if !ctx.runtime.config.features.maze {
            return Ok(InstallOutcome::Disabled);
        }
        // 3 分毎チェック + 起動直後 (TS 版 immediate)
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
        if !crate::util::msg_includes(text, &["迷路"]) {
            return Ok(MentionResult::Pass);
        }

        let mut size = None;
        if crate::util::msg_includes(text, &["接待"]) {
            size = Some(MazeComplexity::VeryEasy);
        }
        if crate::util::msg_includes(
            text,
            &[
                "簡単",
                "かんたん",
                "易しい",
                "やさしい",
                "小さい",
                "ちいさい",
            ],
        ) {
            size = Some(MazeComplexity::Easy);
        }
        if crate::util::msg_includes(
            text,
            &["難しい", "むずかしい", "複雑な", "大きい", "おおきい"],
        ) {
            size = Some(MazeComplexity::Hard);
        }
        if crate::util::msg_includes(text, &["死", "鬼", "地獄"]) {
            size = Some(MazeComplexity::VeryHard);
        }
        if crate::util::msg_includes(text, &["藍"]) && crate::util::msg_includes(text, &["本気"])
        {
            size = Some(MazeComplexity::Ai);
        }

        tracing::info!("maze: requested");
        // TS 版は 3 秒遅延してから生成・返信する
        let ctx2 = ctx.clone();
        let msg2 = msg.clone();
        ctx.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            let seed = chrono::Utc::now().timestamp_millis().to_string();
            match MazeModule::gen_maze_file(&ctx2, &seed, size).await {
                Ok(file) => {
                    let text = ctx2.runtime.serifs.get("maze.foryou", &[]);
                    if let Err(e) = crate::util::reply_note_with(
                        &ctx2,
                        &msg2,
                        text,
                        Some(serde_json::json!({ "fileIds": [file.id] })),
                    )
                    .await
                    {
                        tracing::warn!(error = %e, "maze: reply failed");
                    }
                }
                Err(e) => tracing::warn!(error = %e, "maze: gen failed"),
            }
        });
        Ok(MentionResult::handled_with_reaction("like"))
    }
}

#[cfg(test)]
mod tests {
    use super::{gen_maze, render_maze, CellType, MazeComplexity};

    #[test]
    fn gen_deterministic() {
        let a = gen_maze("2026-12-19", None);
        let b = gen_maze("2026-12-19", None);
        assert_eq!(format!("{a:?}"), format!("{b:?}"));
    }

    #[test]
    fn gen_no_empty_cells() {
        let maze = gen_maze("test-seed", None);
        for row in &maze {
            for cell in row {
                assert_ne!(*cell, CellType::Empty);
            }
        }
    }

    #[test]
    fn gen_sizes() {
        assert_eq!(gen_maze("s", Some(MazeComplexity::Ai)).len(), 100);
        let easy = gen_maze("s", Some(MazeComplexity::VeryEasy)).len();
        assert!((3..=5).contains(&easy));
    }

    /// TS 版 gen-maze との bit exact 比較。seed "2026-12-19" での
    /// TS 版出力 (node + random-seed で実測) を埋め込んである。
    /// RNG (UHEPRNG) か生成ロジックのどちらかがずれると fail する。
    const TS_REFERENCE: &str = "rb,tb,tb,tb,tb,tb,tb,tb,tb,rtb,tb,tb,tb,tb,tb,tb,rt;lr,rb,tb,tb,tb,tb,tb,tb,tb,x,tb,rtb,tb,tb,tb,rt,lr;lr,lr,b,tb,tb,tb,tb,tb,tb,x,tb,x,tb,rt,r,lr,lr;lr,lb,rt,rb,tb,tb,tb,rt,rb,x,tb,x,rt,lb,x,lt,lr;lr,r,lb,x,tb,tb,tb,x,x,x,tb,x,x,tb,x,rt,lr;lr,lr,b,x,rtb,tb,tb,x,x,x,tb,x,x,t,lr,lr,lr;lr,lr,rb,x,x,tb,tb,lt,lr,lb,tb,x,x,tb,lt,lr,lr;lr,lr,lr,lr,lr,rb,tb,rt,lr,rb,rt,lb,x,tb,rt,lr,lr;lr,lr,lr,lr,lr,lb,tb,x,x,x,x,tb,x,rt,lr,lr,lr;lr,lr,lr,lr,lb,tb,tb,x,x,x,lt,b,x,lt,lr,lr,lr;l,lr,lb,x,tb,tb,tb,x,x,x,tb,rt,lb,rt,lr,lr,lr;rb,x,tb,x,tb,tb,tb,x,x,x,tb,x,tb,x,x,lt,lr;lr,lr,rb,x,tb,tb,tb,ltb,lt,lb,tb,lt,rb,x,x,rt,lr;lr,lr,lr,lb,tb,tb,tb,tb,tb,tb,tb,tb,x,x,x,lrt,lr;lr,lr,lb,tb,tb,tb,tb,tb,tb,tb,tb,tb,lt,l,lrb,lt,lr;lr,lb,tb,tb,tb,tb,tb,tb,tb,tb,tb,tb,tb,tb,lt,b,lrt;lb,tb,tb,tb,tb,tb,tb,tb,tb,tb,tb,tb,tb,tb,tb,tb,lt";

    #[test]
    fn matches_ts_reference() {
        let maze = gen_maze("2026-12-19", None);
        let names = |c: CellType| match c {
            CellType::Void => "v",
            CellType::Empty => "e",
            CellType::Left => "l",
            CellType::Right => "r",
            CellType::Top => "t",
            CellType::Bottom => "b",
            CellType::LeftTop => "lt",
            CellType::LeftBottom => "lb",
            CellType::RightTop => "rt",
            CellType::RightBottom => "rb",
            CellType::LeftRightTop => "lrt",
            CellType::LeftRightBottom => "lrb",
            CellType::LeftTopBottom => "ltb",
            CellType::RightTopBottom => "rtb",
            CellType::LeftRight => "lr",
            CellType::TopBottom => "tb",
            CellType::Cross => "x",
        };
        let out: Vec<String> = maze
            .iter()
            .map(|row| row.iter().map(|c| names(*c)).collect::<Vec<_>>().join(","))
            .collect();
        assert_eq!(out.join(";"), TS_REFERENCE);
    }

    #[test]
    fn render_produces_png() {
        let maze = gen_maze("2026-12-19", None);
        let png = render_maze("2026-12-19", &maze);
        assert_eq!(&png[1..4], b"PNG");
        // 4096x4096 の PNG はそれなりのサイズになる
        assert!(png.len() > 10_000);
        // 目視確認用に出力 (CI では /tmp)
        let _ = std::fs::write("/tmp/maze-render-check.png", &png);
    }
}
