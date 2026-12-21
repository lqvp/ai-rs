//! socket.ts の移植。WebSocket の接続管理。
//! TS の ManagedSocket はイベントコールバックだが、Rust では接続ごとに
//! 1タスクを立て、受信メッセージを mpsc で親へ流す構造にする。
//! 再接続 (指数バックオフ) と heartbeat 監視はタスク内部で完結させる。

use futures_util::StreamExt;
use std::time::Duration;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[derive(Debug, Clone)]
pub struct ManagedSocketOptions {
    pub url: String,
    /// ログ接頭辞 (例: `P2PQuake`)
    pub label: String,
    pub user_agent: Option<String>,
    pub max_reconnect_attempts: u32,
    pub reconnect_delay_ms: u64,
    pub max_reconnect_delay_ms: u64,
    /// heartbeat のインターバルとタイムアウト (ミリ秒)。
    /// タイムアウトするとソケットを張り直す (TS heartbeat parity)
    pub heartbeat: Option<HeartbeatOptions>,
}

#[derive(Debug, Clone)]
pub struct HeartbeatOptions {
    pub interval_ms: u64,
    pub timeout_ms: u64,
}

/// 接続イベント。メッセージは受信テキスト (TS の message イベント)
#[derive(Debug)]
pub enum SocketEvent {
    Connected,
    Message(String),
    Disconnected,
    /// 再接続の上限に達した
    GaveUp,
}

/// WebSocket 接続タスクを起動し、イベント受信チャネルを返す。
/// タスクは cancel トークンで停止できる (モジュール dispose 時)。
pub fn spawn_managed_socket(
    options: ManagedSocketOptions,
    shutdown: tokio_util::sync::CancellationToken,
) -> tokio::sync::mpsc::Receiver<SocketEvent> {
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    tokio::spawn(async move {
        let mut reconnect_attempts = 0u32;

        'outer: loop {
            let mut request = match options.url.clone().into_client_request() {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(label = %options.label, error = %e, "websocket url error");
                    break;
                }
            };
            if let Some(ua) = &options.user_agent {
                if let Ok(v) = ua.parse() {
                    request.headers_mut().insert("User-Agent", v);
                }
            }

            tracing::info!(label = %options.label, "connecting websocket");
            let connect = tokio_tungstenite::connect_async(request);
            let ws = tokio::select! {
                () = shutdown.cancelled() => break,
                result = connect => result,
            };

            let (stream, _) = match ws {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(label = %options.label, error = %e, "websocket connect error");
                    reconnect_attempts += 1;
                    if reconnect_attempts >= options.max_reconnect_attempts {
                        let _ = tx.send(SocketEvent::GaveUp).await;
                        // 上限到達後も永久停止せず、長いクールダウンを挟んで
                        // 再接続を続ける (受信ループ側も GaveUp で break しない)。
                        reconnect_attempts = 0;
                        let delay = options.max_reconnect_delay_ms.max(60_000);
                        tokio::select! {
                            () = shutdown.cancelled() => break,
                            () = tokio::time::sleep(Duration::from_millis(delay)) => {}
                        }
                        continue;
                    }
                    let delay = backoff(
                        options.reconnect_delay_ms,
                        options.max_reconnect_delay_ms,
                        reconnect_attempts,
                    );
                    tokio::select! {
                        () = shutdown.cancelled() => break,
                        () = tokio::time::sleep(Duration::from_millis(delay)) => {}
                    }
                    continue;
                }
            };

            reconnect_attempts = 0;
            if tx.send(SocketEvent::Connected).await.is_err() {
                break;
            }
            let (_write, mut read) = stream.split();

            // heartbeat: タイムアウト監視 — 最後のメッセージ受信時刻を見る
            let mut last_message_at = std::time::Instant::now();
            let hb_interval = options.heartbeat.as_ref().map_or(30_000, |h| h.interval_ms);
            let hb_timeout = options.heartbeat.as_ref().map_or(60_000, |h| h.timeout_ms);

            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break 'outer,
                    msg = read.next() => {
                        match msg {
                            Some(Ok(tokio_tungstenite::tungstenite::Message::Text(text))) => {
                                last_message_at = std::time::Instant::now();
                                if tx.send(SocketEvent::Message(text.to_string())).await.is_err() {
                                    break 'outer;
                                }
                            }
                            Some(Ok(tokio_tungstenite::tungstenite::Message::Binary(bin))) => {
                                last_message_at = std::time::Instant::now();
                                if let Ok(text) = String::from_utf8(bin.to_vec()) {
                                    if tx.send(SocketEvent::Message(text)).await.is_err() {
                                        break 'outer;
                                    }
                                }
                            }
                            Some(Ok(
                                tokio_tungstenite::tungstenite::Message::Ping(_)
                                | tokio_tungstenite::tungstenite::Message::Pong(_),
                            )) => {
                                last_message_at = std::time::Instant::now();
                            }
                            Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) | None => {
                                break;
                            }
                            Some(Err(e)) => {
                                tracing::warn!(label = %options.label, error = %e, "websocket read error");
                                break;
                            }
                            _ => {}
                        }
                    }
                    () = tokio::time::sleep(Duration::from_millis(hb_interval)) => {
                        if options.heartbeat.is_some()
                            && last_message_at.elapsed() > Duration::from_millis(hb_timeout)
                        {
                            tracing::warn!(label = %options.label, "heartbeat timeout, reconnecting");
                            break;
                        }
                    }
                }
            }

            let _ = tx.send(SocketEvent::Disconnected).await;
            reconnect_attempts += 1;
            if reconnect_attempts >= options.max_reconnect_attempts {
                let _ = tx.send(SocketEvent::GaveUp).await;
                // 接続エラー経路と同様、上限到達後も永久停止しない。
                // 切断済み接続のドロップでタスクが終わるとプロセス再起動まで
                // 地震情報が止まるため、長いクールダウンを挟んで再接続を続ける。
                reconnect_attempts = 0;
                let delay = options.max_reconnect_delay_ms.max(60_000);
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_millis(delay)) => {}
                }
                continue;
            }
            let delay = backoff(
                options.reconnect_delay_ms,
                options.max_reconnect_delay_ms,
                reconnect_attempts,
            );
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = tokio::time::sleep(Duration::from_millis(delay)) => {}
            }
        }
    });
    rx
}

fn backoff(base_ms: u64, max_ms: u64, attempt: u32) -> u64 {
    let shift = attempt.saturating_sub(1).min(6);
    (base_ms.saturating_mul(1 << shift)).min(max_ms)
}
