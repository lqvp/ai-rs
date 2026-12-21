//! reversi モジュール。TS 版 `src/modules/reversi/index.ts` の移植。
//! TS 版は思考を子プロセスに fork していたが、Rust 版は設計書 §5.3 に
//! 従い対局ごとに tokio タスク + mpsc で動かす (構造はプロセスメッセージ
//! キューと同じ)。

pub mod back;
pub mod engine;
pub mod types;

use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

use types::ReversiGame;

type Sessions = Arc<Mutex<HashMap<String, tokio::sync::mpsc::Sender<back::SessionCommand>>>>;

pub struct ReversiModule {
    /// game_id → 対局セッションへのコマンド送信口
    sessions: Sessions,
}

impl ReversiModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
        })
    }
}

/// reversi/match API を呼び、既存対局が返ってきたら開始処理へ
async fn match_reversi(sessions: &Sessions, ctx: &ModuleContext, user_id: &str) {
    let result = ctx
        .runtime
        .api
        .api::<serde_json::Value>(
            "reversi/match",
            &serde_json::json!({ "userId": user_id }),
            false,
        )
        .await;
    match result {
        Ok(v) => {
            // 新規招待は 204 で空、再招待は既存対局が返る (TS parity)
            if v.is_object() {
                if let Ok(game) = serde_json::from_value::<ReversiGame>(v) {
                    on_game_start(sessions, ctx, game).await;
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "reversi: match failed"),
    }
}

/// 対局開始処理 (TS onReversiGameStart)
async fn on_game_start(sessions: &Sessions, ctx: &ModuleContext, game: ReversiGame) {
    let account_id = ctx.runtime.self_user_id.clone().unwrap_or_default();
    let opponent_id = if game.user1_id == account_id {
        game.user2_id.clone()
    } else {
        game.user1_id.clone()
    };
    let opponent = if game.user1_id == account_id {
        game.user2.clone()
    } else {
        game.user1.clone()
    };

    // 強さ: friend の reversiStrength、なければ 4 (TS parity)
    let mut strength = 4i64;
    let friend = ai_core::Friend::load(&ctx.runtime.store, &opponent_id)
        .await
        .ok()
        .flatten();
    if let Some(f) = &friend {
        if let Some(s) = f.doc.reversi_strength {
            strength = s;
        }
    }

    let game_id = game.id.clone();

    {
        let guard = sessions.lock().await;
        if guard.contains_key(&game_id) {
            let existing = guard.get(&game_id).unwrap().clone();
            drop(guard);
            // 既にセッションがある: 強さを再設定して終わり (TS parity)
            if let Some(mut f) = friend {
                if f.doc.reversi_strength.is_some() {
                    let _ = f.update_reversi_strength(None).await;
                    let _ = existing
                        .send(back::SessionCommand::SetStrength { value: strength })
                        .await;
                }
            }
            return;
        }
    }

    // 一度使った強さ設定はリセット (TS parity)
    if let Some(mut f) = friend {
        if f.doc.reversi_strength.is_some() {
            let _ = f.update_reversi_strength(None).await;
        }
    }

    tracing::info!(game_id = %game_id, "reversi: enter game room");

    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::channel::<back::SessionCommand>(64);
    let (action_tx, mut action_rx) = tokio::sync::mpsc::channel::<back::SessionAction>(64);
    sessions
        .lock()
        .await
        .insert(game_id.clone(), cmd_tx.clone());

    // ゲームストリーム接続
    let (conn_id, mut chan_rx) = ctx
        .runtime
        .stream
        .connect_to_channel(
            "reversiGame",
            Some(serde_json::json!({ "gameId": game_id })),
        )
        .await;

    // アクション処理タスク: putStone をストリームに流し、ended で後片付け
    {
        let stream = ctx.runtime.stream.clone();
        let conn_id_a = conn_id.clone();
        let sessions = sessions.clone();
        let game_id_a = game_id.clone();
        let ctx_a = ctx.clone();
        tokio::spawn(async move {
            while let Some(action) = action_rx.recv().await {
                match action {
                    back::SessionAction::PutStone { pos, id } => {
                        stream
                            .send_to_channel(
                                &conn_id_a,
                                "putStone",
                                serde_json::json!({ "pos": pos, "id": id }),
                            )
                            .await;
                    }
                    back::SessionAction::Ended => {
                        stream.disconnect_channel(&conn_id_a).await;
                        sessions.lock().await.remove(&game_id_a);
                        on_game_ended(&ctx_a, &opponent).await;
                        break;
                    }
                }
            }
        });
    }

    // セッション本体
    {
        let ctx_s = ctx.clone();
        let account = account_id.clone();
        tokio::spawn(async move {
            back::run_session(cmd_rx, action_tx, ctx_s, account).await;
        });
    }

    // match 応答の game を保持 (TS _init_ 相当) — 即時終了時の参照用
    let _ = cmd_tx
        .send(back::SessionCommand::Init { game: game.clone() })
        .await;

    // 初期化はストリームの started イベントで行う。
    // match API 応答の game は black=null (先攻は両者 ready 後にサーバが
    // 決定する) であり、ここで初期化すると bot の色を常に白と誤認して
    // 黒番時に初手を打てずスタックする。TS 版も started イベント経由で
    // 初期化している (index.ts は全イベントを backend に生転送)

    // ストリームイベントの中継タスク
    {
        let stream = ctx.runtime.stream.clone();
        let conn_id_r = conn_id.clone();
        tokio::spawn(async move {
            // 1 秒後に ready (TS parity — どんな設定でも受け入れる)
            {
                let stream = stream.clone();
                let conn_id = conn_id_r.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    stream
                        .send_to_channel(&conn_id, "ready", serde_json::json!(true))
                        .await;
                });
            }

            while let Some(event) = chan_rx.recv().await {
                match event.event_type.as_str() {
                    "started" => {
                        // サーバが black を確定した authoritative な game — これで初期化する
                        let game = event
                            .body
                            .get("game")
                            .cloned()
                            .and_then(|g| serde_json::from_value::<ReversiGame>(g).ok())
                            .or_else(|| {
                                serde_json::from_value::<ReversiGame>(event.body.clone()).ok()
                            });
                        if let Some(game) = game {
                            let _ = cmd_tx.send(back::SessionCommand::Started { game }).await;
                        } else {
                            tracing::warn!("reversi: started event without parseable game");
                        }
                    }
                    "ended" => {
                        let winner_id = event
                            .body
                            .get("winnerId")
                            .and_then(|v| v.as_str())
                            .map(std::string::ToString::to_string);
                        let game = event
                            .body
                            .get("game")
                            .cloned()
                            .and_then(|g| serde_json::from_value::<ReversiGame>(g).ok())
                            .or_else(|| {
                                serde_json::from_value::<ReversiGame>(event.body.clone()).ok()
                            });
                        if let Some(game) = game {
                            let _ = cmd_tx
                                .send(back::SessionCommand::Ended { game, winner_id })
                                .await;
                            break;
                        }
                        tracing::warn!("reversi: ended event without parseable game");
                    }
                    "log" => {
                        let id = event
                            .body
                            .get("id")
                            .and_then(|v| v.as_str())
                            .map(std::string::ToString::to_string);
                        let operation = event
                            .body
                            .get("operation")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let pos = event
                            .body
                            .get("pos")
                            .and_then(serde_json::Value::as_i64)
                            .unwrap_or(-1);
                        let _ = cmd_tx
                            .send(back::SessionCommand::Log { id, operation, pos })
                            .await;
                    }
                    "updateSettings" => {
                        // canPutEverywhere=true なら ready false に (TS parity)
                        let key = event.body.get("key").and_then(|v| v.as_str());
                        if key == Some("canPutEverywhere") {
                            let value = event
                                .body
                                .get("value")
                                .and_then(serde_json::Value::as_bool)
                                .unwrap_or(false);
                            stream
                                .send_to_channel(&conn_id_r, "ready", serde_json::json!(!value))
                                .await;
                        }
                    }
                    _ => {}
                }
            }
        });
    }
}

/// 対局終了時: 1日1回だけ親愛度を上げる (TS parity)
async fn on_game_ended(ctx: &ModuleContext, user: &types::ReversiUser) {
    let today = chrono::Utc::now()
        .with_timezone(&chrono_tz::Asia::Tokyo)
        .format("%Y-%m-%d")
        .to_string();

    // 既存の friend があればそれをロードする。TS 版の new Friend({ user }) は
    // 既存ドキュメントを保持する upsert であり、毎回 create で上書きすると
    // love・呼び名・perModulesData が失われる。
    let friend = match ai_core::Friend::load(&ctx.runtime.store, &user.id).await {
        Ok(Some(f)) => Ok(f),
        Ok(None) => {
            ai_core::Friend::create(
                &ctx.runtime.store,
                ai_store::models::FriendUser {
                    id: user.id.clone(),
                    username: user.username.clone(),
                    name: user.name.clone(),
                    host: None,
                    birthday: None,
                },
            )
            .await
        }
        Err(e) => Err(e),
    };
    let Ok(mut friend) = friend else { return };

    // TS parity: perModulesData は json 直操作
    let mut data = match friend.get_per_modules_data("reversi").await {
        Ok(d) => d,
        Err(_) => return,
    };
    if data.get("lastPlayedAt").and_then(|v| v.as_str()) != Some(today.as_str()) {
        data["lastPlayedAt"] = serde_json::json!(today);
        let _ = friend.set_per_modules_data("reversi", data).await;
        let _ = friend.inc_love(1).await;
    }
}

#[async_trait]
impl Module for ReversiModule {
    fn name(&self) -> &'static str {
        "reversi"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        if !ctx.runtime.config.features.reversi {
            return Ok(InstallOutcome::Disabled);
        }

        // reversi チャンネル: invited (招待された) / matched (マッチした)
        let mut conn = ctx.runtime.stream.use_shared_connection("reversi").await;
        {
            let sessions = self.sessions.clone();
            let ctx2 = ctx.clone();
            ctx.spawn(async move {
                while let Some(event) = conn.recv().await {
                    match event.event_type.as_str() {
                        "invited" => {
                            // 招待には reversi/match で応答 (TS parity)
                            if let Some(user_id) = event
                                .body
                                .get("user")
                                .and_then(|u| u.get("id"))
                                .and_then(|v| v.as_str())
                                .map(std::string::ToString::to_string)
                            {
                                tracing::info!(user_id, "reversi: invited, matching");
                                match_reversi(&sessions, &ctx2, &user_id).await;
                            }
                        }
                        "matched" => {
                            if let Some(game) = event
                                .body
                                .get("game")
                                .cloned()
                                .and_then(|g| serde_json::from_value::<ReversiGame>(g).ok())
                            {
                                on_game_start(&sessions, &ctx2, game).await;
                            }
                        }
                        _ => {}
                    }
                }
            });
        }

        // main チャンネルの pageEvent (inviteReversi) にも反応 (TS parity)
        {
            let mut main_conn = ctx.runtime.stream.use_shared_connection("main").await;
            let sessions = self.sessions.clone();
            let ctx3 = ctx.clone();
            ctx.spawn(async move {
                while let Some(event) = main_conn.recv().await {
                    if event.event_type != "pageEvent" {
                        continue;
                    }
                    if event.body.get("event").and_then(|v| v.as_str()) != Some("inviteReversi") {
                        continue;
                    }
                    if let Some(user_id) = event
                        .body
                        .get("user")
                        .and_then(|u| u.get("id"))
                        .and_then(|v| v.as_str())
                        .map(std::string::ToString::to_string)
                    {
                        match_reversi(&sessions, &ctx3, &user_id).await;
                    }
                }
            });
        }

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
        if !crate::util::msg_includes(text, &["リバーシ", "オセロ", "reversi", "othello"]) {
            return Ok(MentionResult::Pass);
        }
        let reply = ctx.runtime.serifs.get("reversi.ok", &[]);
        crate::util::reply_note(ctx, msg, reply, None).await?;

        // 接待指定なら強さ 0 に (TS parity — 次の1局にだけ適用)
        if crate::util::msg_includes(text, &["接待"]) {
            if let Some(mut friend) = ai_core::Friend::load(&ctx.runtime.store, &msg.user_id)
                .await
                .ok()
                .flatten()
            {
                let _ = friend.update_reversi_strength(Some(0)).await;
            }
        }

        match_reversi(&self.sessions, ctx, &msg.user_id).await;
        Ok(MentionResult::Handled {
            reaction: None,
            immediate: false,
        })
    }
}
