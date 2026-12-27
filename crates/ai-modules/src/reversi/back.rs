//! reversi 思考バックエンド。TS 版 `src/modules/reversi/back.ts` の移植。
//! TS 版は子プロセス fork だったが、Rust 版は tokio タスクでインプロセス実行。
//! 思考 (αβ探索) は CPU バウンドなので spawn_blocking に逃がし、
//! その間もストリームイベントは mpsc にキューイングされる
//! (TS のプロセスメッセージキューと同じ構造)。

use super::engine::{Game, Options, BLACK};
use super::types::ReversiGame;

/// 親モジュールからセッションタスクへ送られるコマンド
/// (TS の BackendMessage 相当)
#[derive(Debug)]
pub enum SessionCommand {
    /// match API 応答の game を保持するだけ (TS の _init_ 相当)。
    /// black 未確定なのでエンジン初期化は Started を待つ。
    /// 即時終了する対局 (両者初手なし) でも終了処理が game を参照できるようにする
    Init {
        game: ReversiGame,
    },
    Started {
        game: ReversiGame,
    },
    Ended {
        game: ReversiGame,
        winner_id: Option<String>,
    },
    Log {
        id: Option<String>,
        operation: String,
        pos: i64,
    },
    SetStrength {
        value: i64,
    },
}

/// セッションタスクから親モジュールへ返すアクション
/// (TS の process.send 相当)
#[derive(Debug)]
pub enum SessionAction {
    /// 石を打つ — 親がゲームストリームに putStone を送信する
    PutStone { pos: usize, id: String },
    /// 対局終了 — 親はストリームを dispose し onGameEnded を呼ぶ
    Ended,
}

const TITLES: &[&str] = &[
    "さん",
    "サン",
    "ｻﾝ",
    "㌠",
    "ちゃん",
    "チャン",
    "ﾁｬﾝ",
    "君",
    "くん",
    "クン",
    "ｸﾝ",
    "先生",
    "せんせい",
    "センセイ",
    "ｾﾝｾｲ",
];

fn opponent_profile_link(display_name: Option<&str>, username: &str, server_host: &str) -> String {
    // Misskey のユーザー名形式 (リモートでは途中の . と - も可)。
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    if !username.starts_with(is_word)
        || !username.ends_with(is_word)
        || !username
            .chars()
            .all(|c| is_word(c) || matches!(c, '.' | '-'))
    {
        return "対戦相手".to_string();
    }

    // MFM リンクのラベルを閉じたり、後続の構文を取り込んだりする名前は使わない。
    let name = display_name
        .filter(|name| {
            !name.is_empty()
                && !name.contains(['$', '<', '*', '[', ']', '`', '\\'])
                && !name.contains("~~")
                && !name.chars().any(char::is_control)
        })
        .unwrap_or(username);
    let suffix = if TITLES.iter().any(|t| name.ends_with(t)) {
        ""
    } else {
        "さん"
    };
    format!("?[{name}]({server_host}/@{username}){suffix}")
}

struct Session {
    game: Option<ReversiGame>,
    strength: i64,
    allow_post: bool,
    engine: Option<Game>,
    bot_color: bool,
    applied_ops: Vec<String>,
    sumi_near_indexes: Vec<usize>,
    sumi_indexes: Vec<usize>,
    max_turn: usize,
    current_turn: usize,
    started_note_id: Option<String>,
    account_id: String,
}

impl Session {
    fn user(&self) -> &super::types::ReversiUser {
        let game = self.game.as_ref().unwrap();
        if game.user1_id == self.account_id {
            &game.user2
        } else {
            &game.user1
        }
    }

    fn user_name(&self, server_host: &str) -> String {
        let user = self.user();
        opponent_profile_link(user.name.as_deref(), &user.username, server_host)
    }

    fn is_settai(&self) -> bool {
        self.strength == 0
    }

    fn url(&self, server_host: &str) -> String {
        format!("{server_host}/reversi/g/{}", self.game.as_ref().unwrap().id)
    }

    /// 静的評価 (TS parity — 隅±1000、隅の隣∓10、ロセオ/接待で反転)
    fn static_eval(
        engine: &Game,
        bot_color: bool,
        sumi: &[usize],
        sumi_near: &[usize],
        is_llotheo: bool,
        is_settai: bool,
    ) -> i64 {
        let mut score = engine.get_puttable_places(bot_color).len() as i64;

        for &index in sumi {
            match engine.board[index] {
                Some(c) if c == bot_color => score += 1000,
                Some(_) => score -= 1000,
                None => {}
            }
        }

        // TODO: (隅以外の確定石の数 * 100) の加算 — TS 版にもない parity

        for &index in sumi_near {
            match engine.board[index] {
                Some(c) if c == bot_color => score -= 10,
                Some(_) => score += 10,
                None => {}
            }
        }

        if is_llotheo {
            score = -score;
        }
        if is_settai {
            score = -score;
        }
        score
    }

    /// αβ探索 + 最善手を返す。engine は所有権ごと渡して spawn_blocking
    /// できるようにする。TS 版 think() の移植。
    #[allow(clippy::too_many_arguments)]
    fn think_move(
        mut engine: Game,
        bot_color: bool,
        strength: i64,
        is_settai: bool,
        is_llotheo: bool,
        sumi: Vec<usize>,
        sumi_near: Vec<usize>,
        max_turn: usize,
        current_turn: usize,
    ) -> (Game, usize) {
        let max_depth = if is_settai { 5 } else { strength };

        #[allow(clippy::too_many_arguments)]
        fn dive(
            engine: &mut Game,
            pos: usize,
            mut alpha: f64,
            mut beta: f64,
            depth: i64,
            bot_color: bool,
            max_depth: i64,
            is_settai: bool,
            is_llotheo: bool,
            strength: i64,
            sumi: &[usize],
            sumi_near: &[usize],
            max_turn: usize,
            current_turn: usize,
        ) -> f64 {
            engine.put_stone(pos);
            let is_bot_turn = engine.turn == Some(bot_color);

            if engine.turn.is_none() {
                let winner = engine.winner();
                let base = 10000.0f64;
                // TS parity: winner は bool (BLACK=true) で truthy 判定される。
                // BLACK 勝ちなら blackCount、そうでなければ whiteCount を使う
                let black_won = winner == Some(super::engine::BLACK);
                let score = if is_llotheo {
                    // より自分の石を少なくした方が美しい勝ち (TS parity)
                    if black_won {
                        base - engine.black_count() as f64 * 100.0
                    } else {
                        base - engine.white_count() as f64 * 100.0
                    }
                } else if black_won {
                    base + engine.black_count() as f64 * 100.0
                } else {
                    base + engine.white_count() as f64 * 100.0
                };
                engine.undo();
                return if is_settai {
                    if winner == Some(bot_color) {
                        -score
                    } else {
                        score
                    }
                } else if winner == Some(bot_color) {
                    score
                } else {
                    -score
                };
            }

            if depth == max_depth {
                let score =
                    Session::static_eval(engine, bot_color, sumi, sumi_near, is_llotheo, is_settai)
                        as f64;
                engine.undo();
                return score;
            }

            let Some(turn) = engine.turn else {
                engine.undo();
                return 0.0;
            };
            let cans = engine.get_puttable_places(turn);
            let mut value = if is_bot_turn {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };

            // 残りターン12以下で強さ4以上なら完全読み (TS parity)
            let next_depth = if strength >= 4 && max_turn.saturating_sub(current_turn) <= 12 {
                i64::MAX
            } else {
                depth + 1
            };

            for p in cans {
                if is_bot_turn {
                    let score = dive(
                        engine,
                        p,
                        alpha,
                        beta,
                        next_depth,
                        bot_color,
                        max_depth,
                        is_settai,
                        is_llotheo,
                        strength,
                        sumi,
                        sumi_near,
                        max_turn,
                        current_turn,
                    );
                    value = value.max(score);
                    alpha = alpha.max(value);
                    if value >= beta {
                        break;
                    }
                } else {
                    let score = dive(
                        engine,
                        p,
                        alpha,
                        beta,
                        next_depth,
                        bot_color,
                        max_depth,
                        is_settai,
                        is_llotheo,
                        strength,
                        sumi,
                        sumi_near,
                        max_turn,
                        current_turn,
                    );
                    value = value.min(score);
                    beta = beta.min(value);
                    if value <= alpha {
                        break;
                    }
                }
            }

            engine.undo();
            value
        }

        let cans = engine.get_puttable_places(bot_color);
        if cans.is_empty() {
            return (engine, 0);
        }
        let scores: Vec<f64> = cans
            .iter()
            .map(|&p| {
                dive(
                    &mut engine,
                    p,
                    f64::NEG_INFINITY,
                    f64::INFINITY,
                    0,
                    bot_color,
                    max_depth,
                    is_settai,
                    is_llotheo,
                    strength,
                    &sumi,
                    &sumi_near,
                    max_turn,
                    current_turn,
                )
            })
            .collect();
        let best = scores
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map_or(0, |(i, _)| i);
        (engine, cans[best])
    }

    /// 対局開始時の初期化 (TS onStarted)
    fn on_started(&mut self, game: ReversiGame) {
        self.game = Some(game.clone());
        let engine = Game::new(
            &game.map,
            Options {
                is_llotheo: game.is_llotheo,
                can_put_everywhere: game.can_put_everywhere,
                looped_board: game.looped_board,
            },
        );
        self.max_turn = engine
            .map
            .iter()
            .filter(|p| **p == super::engine::MapCell::Empty)
            .count()
            - engine.board.iter().filter(|x| x.is_some()).count();

        // 隅の計算 (TS parity — 上下左右斜めが貫通しないマス)
        self.sumi_indexes = compute_sumi(&engine);
        self.sumi_near_indexes = compute_sumi_near(&engine, &self.sumi_indexes);

        self.bot_color = (game.user1_id == self.account_id && game.black == Some(1))
            || (game.user2_id == self.account_id && game.black == Some(2));
        self.engine = Some(engine);
    }
}

/// 隅のインデックス計算 (TS parity)
fn compute_sumi(engine: &Game) -> Vec<usize> {
    let mut out = Vec::new();
    for (i, pix) in engine.map.iter().enumerate() {
        if *pix == super::engine::MapCell::Null {
            continue;
        }
        let (x, y) = engine.pos_to_xy(i);
        let get = |x: i64, y: i64| {
            if x < 0 || y < 0 || x >= engine.map_width as i64 || y >= engine.map_height as i64 {
                return super::engine::MapCell::Null;
            }
            engine.map_data_get(engine.xy_to_pos(x, y))
        };
        use super::engine::MapCell::Empty;
        let is_not_sumi = (get(x - 1, y - 1) == Empty && get(x + 1, y + 1) == Empty)
            || (get(x, y - 1) == Empty && get(x, y + 1) == Empty)
            || (get(x + 1, y - 1) == Empty && get(x - 1, y + 1) == Empty)
            || (get(x - 1, y) == Empty && get(x + 1, y) == Empty);
        if !is_not_sumi {
            out.push(i);
        }
    }
    out
}

fn compute_sumi_near(engine: &Game, sumi: &[usize]) -> Vec<usize> {
    let mut out = Vec::new();
    for (i, pix) in engine.map.iter().enumerate() {
        if *pix == super::engine::MapCell::Null || sumi.contains(&i) {
            continue;
        }
        let (x, y) = engine.pos_to_xy(i);
        let check = |x: i64, y: i64| {
            if x < 0 || y < 0 || x >= engine.map_width as i64 || y >= engine.map_height as i64 {
                return false;
            }
            sumi.contains(&engine.xy_to_pos(x, y))
        };
        let near = check(x - 1, y - 1)
            || check(x, y - 1)
            || check(x + 1, y - 1)
            || check(x + 1, y)
            || check(x + 1, y + 1)
            || check(x, y + 1)
            || check(x - 1, y + 1)
            || check(x - 1, y);
        if near {
            out.push(i);
        }
    }
    out
}

/// 対局セッションタスクのメインループ
pub async fn run_session(
    mut cmd_rx: tokio::sync::mpsc::Receiver<SessionCommand>,
    action_tx: tokio::sync::mpsc::Sender<SessionAction>,
    ctx: ai_core::ModuleContext,
    account_id: String,
) {
    let mut session = Session {
        game: None,
        strength: 4,
        allow_post: true,
        engine: None,
        bot_color: BLACK,
        applied_ops: Vec::new(),
        sumi_near_indexes: Vec::new(),
        sumi_indexes: Vec::new(),
        max_turn: 0,
        current_turn: 0,
        started_note_id: None,
        account_id: account_id.clone(),
    };

    // 思考要求フラグ: put/started 処理後に bot の手番なら立てる
    let mut need_think = false;

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            SessionCommand::Init { game } => {
                session.game = Some(game);
            }
            SessionCommand::Started { game } => {
                let can_put_everywhere = game.can_put_everywhere;
                session.on_started(game);

                if can_put_everywhere {
                    // 対応していない (TS parity)
                    let _ = action_tx.send(SessionAction::Ended).await;
                    return;
                }

                // 開始投稿
                if session.allow_post {
                    let user_name = session.user_name(&ctx.runtime.config.server.host);
                    let text = if session.is_settai() {
                        ctx.runtime
                            .serifs
                            .get("reversi.startedSettai", &[("name", &user_name)])
                    } else {
                        ctx.runtime.serifs.get(
                            "reversi.started",
                            &[
                                ("name", &user_name),
                                ("strength", &session.strength.to_string()),
                            ],
                        )
                    };
                    let url = session.url(&ctx.runtime.config.server.host);
                    if let Some(note) =
                        post_note(&ctx, &format!("{text}\n→[観戦する]({url})"), None).await
                    {
                        session.started_note_id = Some(note);
                    }
                }

                // TS parity: 開始時に botColor の番なら think する
                if session.engine.as_ref().and_then(|e| e.turn) == Some(session.bot_color) {
                    need_think = true;
                }
            }
            SessionCommand::Ended { game, winner_id } => {
                let user_name = session.user_name(&ctx.runtime.config.server.host);
                let text = if game.surrendered {
                    if session.is_settai() {
                        ctx.runtime
                            .serifs
                            .get("reversi.settaiButYouSurrendered", &[("name", &user_name)])
                    } else {
                        ctx.runtime
                            .serifs
                            .get("reversi.youSurrendered", &[("name", &user_name)])
                    }
                } else if let Some(winner) = &winner_id {
                    if *winner == account_id {
                        if session.is_settai() {
                            ctx.runtime
                                .serifs
                                .get("reversi.iWonButSettai", &[("name", &user_name)])
                        } else {
                            ctx.runtime
                                .serifs
                                .get("reversi.iWon", &[("name", &user_name)])
                        }
                    } else if session.is_settai() {
                        ctx.runtime
                            .serifs
                            .get("reversi.iLoseButSettai", &[("name", &user_name)])
                    } else {
                        ctx.runtime
                            .serifs
                            .get("reversi.iLose", &[("name", &user_name)])
                    }
                } else if session.is_settai() {
                    ctx.runtime
                        .serifs
                        .get("reversi.drawnSettai", &[("name", &user_name)])
                } else {
                    ctx.runtime
                        .serifs
                        .get("reversi.drawn", &[("name", &user_name)])
                };

                if session.allow_post {
                    post_note(&ctx, &text, session.started_note_id.as_deref()).await;
                }
                let _ = action_tx.send(SessionAction::Ended).await;
                return;
            }
            SessionCommand::Log { id, operation, pos } => {
                let already = id.as_ref().is_some_and(|i| session.applied_ops.contains(i));
                if !already && operation == "put" {
                    if let Some(engine) = session.engine.as_mut() {
                        // 範囲検証 (TS parity)
                        if pos >= 0 && (pos as usize) < engine.board.len() {
                            engine.put_stone(pos as usize);
                            session.current_turn += 1;
                            if engine.turn == Some(session.bot_color) {
                                need_think = true;
                            }
                        }
                    }
                }
            }
            SessionCommand::SetStrength { value } => {
                session.strength = value;
            }
        }

        // 思考が必要なら実行 — engine を一旦取り出して spawn_blocking。
        // 相手が打てず自分の番が続く場合は連続で思考する (while)
        while need_think {
            need_think = false;
            if let Some(engine) = session.engine.take() {
                let bot_color = session.bot_color;
                let strength = session.strength;
                let is_settai = session.is_settai();
                let is_llotheo = session.game.as_ref().is_some_and(|g| g.is_llotheo);
                let sumi = session.sumi_indexes.clone();
                let sumi_near = session.sumi_near_indexes.clone();
                let max_turn = session.max_turn;
                let current_turn = session.current_turn;

                let (mut engine, pos) = tokio::task::spawn_blocking(move || {
                    Session::think_move(
                        engine,
                        bot_color,
                        strength,
                        is_settai,
                        is_llotheo,
                        sumi,
                        sumi_near,
                        max_turn,
                        current_turn,
                    )
                })
                .await
                .unwrap_or_else(|_| panic!("think task panicked"));

                // 実際に打つ (TS parity — think 内で engine.putStone 済み)
                engine.put_stone(pos);
                session.current_turn += 1;

                // 500ms 待ってから送信 (TS parity)
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                let id = format!("{:x}", rand::random::<u64>());
                let _ = action_tx
                    .send(SessionAction::PutStone {
                        pos,
                        id: id.clone(),
                    })
                    .await;
                session.applied_ops.push(id);

                // 自分の番が続く (相手が打てない) 場合は while で連続思考
                if engine.turn == Some(session.bot_color) {
                    need_think = true;
                }
                session.engine = Some(engine);
            }
        }
    }
}

async fn post_note(
    ctx: &ai_core::ModuleContext,
    text: &str,
    renote_id: Option<&str>,
) -> Option<String> {
    let note = ctx
        .runtime
        .api
        .create_note(ai_misskey::CreateNote {
            text: Some(text.to_string()),
            visibility: Some("home".to_string()),
            renote_id: renote_id.map(std::string::ToString::to_string),
            ..Default::default()
        })
        .await;
    match note {
        Ok(n) => Some(n.id),
        Err(e) => {
            tracing::warn!(error = %e, "reversi: post failed");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::engine::{Game, Options, BLACK};
    use super::{compute_sumi, compute_sumi_near, opponent_profile_link, Session};

    #[test]
    fn profile_link_falls_back_for_unsafe_labels() {
        let host = "https://misskey.example";
        for name in [Some("対局者]"), Some("[対局者"), Some("対局者\nさん"), None] {
            assert_eq!(
                opponent_profile_link(name, "player_1", host),
                "?[player_1](https://misskey.example/@player_1)さん"
            );
        }
    }

    #[test]
    fn profile_link_preserves_safe_display_names_and_rejects_unsafe_usernames() {
        let host = "https://misskey.example";
        assert_eq!(
            opponent_profile_link(Some("対局者 (白)さん"), "player-1.test", host),
            "?[対局者 (白)さん](https://misskey.example/@player-1.test)"
        );
        for username in ["", "player)", "player/name", "player."] {
            assert_eq!(opponent_profile_link(None, username, host), "対戦相手");
        }
    }

    fn std_game() -> Game {
        let map = vec![
            "--------".to_string(),
            "--------".to_string(),
            "--------".to_string(),
            "---wb---".to_string(),
            "---bw---".to_string(),
            "--------".to_string(),
            "--------".to_string(),
            "--------".to_string(),
        ];
        Game::new(&map, Options::default())
    }

    #[test]
    fn sumi_detection() {
        let g = std_game();
        let sumi = compute_sumi(&g);
        // 標準8x8盤では四隅が隅: 0, 7, 56, 63
        assert!(sumi.contains(&0));
        assert!(sumi.contains(&7));
        assert!(sumi.contains(&56));
        assert!(sumi.contains(&63));
        assert_eq!(sumi.len(), 4);
    }

    #[test]
    fn sumi_near_detection() {
        let g = std_game();
        let sumi = compute_sumi(&g);
        let near = compute_sumi_near(&g, &sumi);
        // 隅 (0,0) の隣: (1,0)=8? いや pos x+y*8 — (1,0)=1, (0,1)=8, (1,1)=9
        assert!(near.contains(&1));
        assert!(near.contains(&8));
        assert!(near.contains(&9));
    }

    #[test]
    fn static_eval_initial() {
        let g = std_game();
        let sumi = compute_sumi(&g);
        let near = compute_sumi_near(&g, &sumi);
        // 初期: 黒の打てる場所4 + 隅なし + 隅近くなし = 4
        let score = Session::static_eval(&g, BLACK, &sumi, &near, false, false);
        assert_eq!(score, 4);
    }

    #[test]
    fn think_returns_valid_move() {
        let g = std_game();
        let sumi = compute_sumi(&g);
        let near = compute_sumi_near(&g, &sumi);
        let max_turn = 60;
        let (engine, pos) = Session::think_move(g, BLACK, 2, false, false, sumi, near, max_turn, 0);
        let places = engine.get_puttable_places(BLACK);
        assert!(places.contains(&pos));
    }
}
