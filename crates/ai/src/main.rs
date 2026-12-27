//! ai: バイナリ crate。bootstrap と graceful shutdown。

mod observability;

use ai_core::{Bot, Message, Runtime, Serifs};
use ai_misskey::{ApiClient, StreamingClient};
use ai_store::migrate;
use anyhow::{Context as _, Result};
use secrecy::ExposeSecret;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use tracing_subscriber::prelude::*;

#[tokio::main]
async fn main() -> Result<()> {
    // 設定読み込み (AI_CONFIG 環境変数対応)。Sentry 初期化のため subscriber より先に行う。
    let config = ai_config::load().context("failed to load config")?;
    let sentry = observability::init_sentry(&config);
    // keep alive until main returns so the Sentry guard flushes on drop
    let _sentry_guard = sentry.guard;

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let sentry_error_layer = sentry.error_layer.then(|| {
        // フィルタ無しの ErrorLayer は WARN/INFO も Sentry のエラーイベントにする。
        sentry::integrations::tracing::ErrorLayer::new()
            .with_filter(tracing_subscriber::filter::LevelFilter::ERROR)
    });
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .with(sentry_error_layer)
        .init();

    if let Some(warning) = sentry.warning {
        warn!(%warning, "sentry disabled");
    }

    info!("ai-rs starting...");

    let config = Arc::new(config);
    info!(host = %config.server.host, "config loaded");

    // memory ディレクトリの確保
    let memory_dir = PathBuf::from(&config.bot.memory_dir);
    std::fs::create_dir_all(&memory_dir)
        .with_context(|| format!("failed to create memory dir {}", memory_dir.display()))?;

    // SQLite オープン + memory.json マイグレーション
    let db_path = memory_dir.join("memory.sqlite3");
    let store_handle = ai_store::open(&db_path).context("failed to open sqlite")?;
    let store = store_handle.store.clone();

    let legacy_json = memory_dir.join("memory.json");
    if legacy_json.exists() {
        let migrated = store.get_meta(migrate::MIGRATED_FLAG).await.ok().flatten();
        if migrated.is_none() {
            info!(path = %legacy_json.display(), "migrating memory.json to sqlite");
            let path = legacy_json.clone();
            let result = store
                .exec(move |conn| {
                    let summary = migrate::import_memory_json(conn, &path)?;
                    tracing::info!(
                        friends = summary.friends,
                        contexts = summary.contexts,
                        timers = summary.timers,
                        module_data = summary.module_data,
                        "memory.json migration complete"
                    );
                    Ok(())
                })
                .await;
            if let Err(e) = result {
                // 移行失敗しても起動は継続し、元ファイルは残す (設計書 §7.2)
                error!(error = %e, "memory.json migration failed; continuing without it");
            }
        }
    }

    // Misskey クライアント
    let user_agent = config
        .bot
        .user_agent
        .as_ref()
        .and_then(|ua| ua.http.clone());
    let api = ApiClient::new(
        &config.server.api_url(),
        secrecy::SecretString::from(config.bot.token.expose_secret().to_string()),
        user_agent.as_deref(),
    )?
    .with_posting_policy(
        config.posting.force_non_public,
        config.posting.default_visibility.clone(),
    );

    // 起動時の自分確認。アカウントが取れないとメンション照合も投稿も
    // 一切機能しないため、backoff 付きでリトライし、尽きれば終了する
    // (TS 版は unhandled rejection でプロセスが落ちるのと同等の fail-fast)。
    let me = {
        let mut attempt = 0u32;
        loop {
            match api.me().await {
                Ok(me) => {
                    info!(username = %me.username, "authenticated");
                    break Some(me);
                }
                Err(e) => {
                    attempt += 1;
                    if attempt >= 5 {
                        // process::exit はデストラクタを走らせず Sentry の非同期送信が
                        // フラッシュされないため、main からエラーを返して _sentry_guard を drop させる。
                        tracing::error!(error = %e, "failed to fetch own account after retries; exiting");
                        return Err(anyhow::anyhow!(
                            "failed to fetch own account after retries: {e}"
                        ));
                    }
                    let delay = std::time::Duration::from_secs(2u64.pow(attempt));
                    warn!(error = %e, attempt, "failed to fetch own account; retrying");
                    tokio::time::sleep(delay).await;
                }
            }
        }
    };

    let ws_ua = config
        .bot
        .user_agent
        .as_ref()
        .and_then(|ua| ua.websocket.clone());
    let stream = StreamingClient::connect(
        &config.server.ws_url(),
        config.bot.token.expose_secret(),
        ws_ua.as_deref(),
    );

    let serifs = Serifs::load(&config.bot.memory_dir);

    let shutdown = CancellationToken::new();
    let mut runtime = Runtime::new(
        Arc::clone(&config),
        store.clone(),
        api,
        Arc::clone(&stream),
        serifs,
        shutdown.clone(),
    );
    if let Some(self_id) = me.as_ref().map(|m| m.id.clone()) {
        // Runtime::new は Arc を返すのでフィールドは Arc 化前に差し込めない。
        // self_user_id は起動時一度だけ書く単純な初期化データのため
        // ここで書き換える (以降は読み取り専用)。
        Arc::get_mut(&mut runtime)
            .expect("runtime not yet shared")
            .self_user_id = Some(self_id);
        if let Some(name) = me.as_ref().map(|m| m.username.clone()) {
            Arc::get_mut(&mut runtime)
                .expect("runtime not yet shared")
                .bot_username = Some(name);
        }
    }

    // モジュール登録 (順序 = 優先度)
    let mut bot = Bot::new(Arc::clone(&runtime), shutdown.clone());
    for module in ai_modules::create_modules() {
        bot.register(module);
    }
    bot.install_all().await;
    bot.start_persistent_timers().await;
    let bot = Arc::new(bot);

    // main チャンネルの購読: mention / reply をパイプラインへ流す
    let bot_for_events = Arc::clone(&bot);
    let self_id = me.as_ref().map(|m| m.id.clone());
    // TS 版の二重処理防止に使うボットの username とローカルホスト名。
    // username は me API の実アカウントから、ホストは config の server.host URL から取る。
    let bot_username = me.as_ref().map_or_default(|m| m.username.clone());
    let server_host = config
        .server
        .host
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("")
        .to_string();
    tokio::spawn({
        let stream = Arc::clone(&stream);
        let shutdown = shutdown.clone();
        async move {
            let mut main_rx = stream.use_shared_connection("main").await;
            let mut recent_notes = HashMap::new();
            loop {
                tokio::select! {
                    Some(event) = main_rx.recv() => {
                        if matches!(event.event_type.as_str(), "mention" | "reply") {
                            {
                                let kind = event.event_type.as_str();
                                // mention イベントは先頭メンションまたは bot 宛てダイレクトを要求する。
                                // reply はミュート等で mention が配信されない経路があるため受け付け、
                                // 同じ note id の mention/reply 二重配信は短時間キャッシュで除去する。
                                let Some(msg) = note_to_message(&event.body, self_id.as_deref()) else {
                                    continue;
                                };
                                let leading = msg.text.as_deref().is_some_and(|text| {
                                    ai_core::mentions::has_leading_mention_of(
                                        text,
                                        &bot_username,
                                        &server_host,
                                    )
                                });
                                let direct_to_bot = msg.visibility.as_deref() == Some("specified")
                                    && self_id.as_deref().is_some_and(|id| {
                                        msg.visible_user_ids.iter().any(|visible| visible == id)
                                    });
                                let accept = if kind == "mention" {
                                    leading || direct_to_bot
                                } else {
                                    true
                                };
                                if !accept {
                                    continue;
                                }
                                let now = Instant::now();
                                recent_notes.retain(|_, seen| {
                                    now.saturating_duration_since(*seen) < Duration::from_secs(60)
                                });
                                if recent_notes.insert(msg.id.clone(), now).is_some() {
                                    continue;
                                }
                                let bot = Arc::clone(&bot_for_events);
                                tokio::spawn(async move {
                                    bot.handle_mention(&msg).await;
                                });
                            }
                        }
                    }
                    () = shutdown.cancelled() => break,
                    else => break,
                }
            }
        }
    });

    // graceful shutdown (SIGTERM / SIGINT)
    let shutdown_signal = shutdown.clone();
    tokio::spawn(async move {
        wait_for_signal().await;
        info!("shutdown signal received");
        shutdown_signal.cancel();
    });

    // シャットダウン完了を待つ
    shutdown.cancelled().await;
    info!("shutting down: disposing modules...");
    bot.shutdown().await;

    // ストアスレッドの停止
    store_handle.shutdown().await;
    info!("bye");
    Ok(())
}

async fn wait_for_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut sigterm = signal(SignalKind::terminate()).expect("sigterm handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = sigterm.recv() => {}
    }
}

/// streaming の note イベントを Message に変換する。
/// 自分自身の投稿や bot からの投稿は除外する。
fn note_to_message(body: &serde_json::Value, self_id: Option<&str>) -> Option<Message> {
    let note: ai_misskey::Note = serde_json::from_value(body.clone()).ok()?;
    let user = note.user.clone()?;
    if user.is_bot {
        return None;
    }
    if Some(user.id.as_str()) == self_id {
        return None;
    }
    Some(Message {
        id: note.id,
        user_id: user.id,
        username: user.username,
        host: user.host,
        birthday: user.birthday,
        text: note.text,
        is_chat: false,
        reply_id: note.reply_id,
        quote_id: note.renote_id,
        visibility: note.visibility,
        visible_user_ids: note.visible_user_ids,
        raw: body.clone(),
    })
}
