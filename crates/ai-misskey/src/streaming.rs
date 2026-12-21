//! Misskey Streaming client。設計書 §5.1。
//!
//! TS 版 `stream.ts` のセマンティクス + 堅牢化:
//! - exponential backoff + jitter + 上限 60 秒
//! - 受信 idle timeout + Ping/Pong で half-open 検知
//! - 未接続時のバッファリング (上限 1000、古い順 drop)
//! - 共有接続プール (利用者 0 から 3 秒で disconnect)
//! - 再接続時の全チャンネル connect 再送
//! - heartbeat `h` を 60 秒間隔

use futures::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{debug, warn};

const MAX_BUFFERED_MESSAGES: usize = 1000;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);
const IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const POOL_DISPOSE_DELAY: Duration = Duration::from_secs(3);

#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error("websocket error: {0}")]
    Ws(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("invalid websocket url: {0}")]
    InvalidUrl(String),
    #[error("stream is closed")]
    Closed,
}

/// チャンネルからのイベント。
#[derive(Debug, Clone)]
pub struct ChannelEvent {
    pub connection_id: String,
    pub event_type: String,
    pub body: Value,
}

/// トップレベルイベント (channel 以外)。
#[derive(Debug, Clone)]
pub struct StreamEvent {
    pub event_type: String,
    pub body: Value,
}

struct SharedPool {
    id: String,
    users: usize,
    connected: bool,
    /// connect/disconnect の世代。disconnect 遅延中に新規利用者が来た場合の
    /// 誤切断を防ぐため、送信時に世代が変わっていないか確認する。
    generation: u64,
}

pub struct StreamingClient {
    url: String,
    /// 送信キュー。writer タスクが受け取って WS へ流す。
    out_tx: mpsc::UnboundedSender<Value>,
    inner: Arc<Inner>,
}

struct Inner {
    state: RwLock<ConnState>,
    buffer: Mutex<Vec<Value>>,
    pools: Mutex<HashMap<String, SharedPool>>, // channel -> pool
    subscribers: RwLock<HashMap<String, Vec<mpsc::Sender<ChannelEvent>>>>, // connection id -> senders
    event_tx: broadcast::Sender<StreamEvent>,
}

use tokio::sync::broadcast;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnState {
    Connecting,
    Connected,
    Reconnecting,
    Closed,
}

impl StreamingClient {
    /// 接続を開始する。バックグラウンドタスクが接続管理を行う。
    pub fn connect(ws_url: &str, token: &str, user_agent: Option<&str>) -> Arc<Self> {
        let url = format!("{ws_url}/streaming?i={}", urlencoded(token));
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let (event_tx, _) = broadcast::channel(256);
        let client = Arc::new(Self {
            url,
            out_tx,
            inner: Arc::new(Inner {
                state: RwLock::new(ConnState::Connecting),
                buffer: Mutex::new(Vec::new()),
                pools: Mutex::new(HashMap::new()),
                subscribers: RwLock::new(HashMap::new()),
                event_tx,
            }),
        });
        let inner = Arc::clone(&client.inner);
        let url = client.url.clone();
        let user_agent = user_agent.map(str::to_string);
        tokio::spawn(connection_manager(url, user_agent, out_rx, inner));
        client
    }

    /// トップレベルイベントの購読 (mention 等は main チャンネル経由だが、
    /// 一部イベントはトップレベルに届く)。
    pub fn subscribe_events(&self) -> broadcast::Receiver<StreamEvent> {
        self.inner.event_tx.subscribe()
    }

    /// 共有接続。同一チャンネルは 1 接続に多重化される。
    /// 返り値の `SharedConnection` でイベントを受け取り、drop すると利用者
    /// カウントが減る。0 になって 3 秒後に誰もいなければ disconnect する (TS 版互換)。
    pub async fn use_shared_connection(&self, channel: &str) -> SharedConnection {
        let (tx, rx) = mpsc::channel(256);
        let (id, should_connect) = {
            let mut pools = self.inner.pools.lock().await;
            let pool = pools
                .entry(channel.to_string())
                .or_insert_with(|| SharedPool {
                    id: random_id(),
                    users: 0,
                    connected: false,
                    generation: 0,
                });
            pool.users += 1;
            let first = pool.users == 1 && !pool.connected;
            if first {
                pool.connected = true;
                pool.generation += 1;
            }
            (pool.id.clone(), first)
        };
        self.inner
            .subscribers
            .write()
            .await
            .entry(id.clone())
            .or_default()
            .push(tx);
        if should_connect {
            self.send_json(serde_json::json!({
                "type": "connect",
                "body": {"channel": channel, "id": id}
            }))
            .await;
        }
        SharedConnection {
            rx,
            channel: channel.to_string(),
            inner: Arc::downgrade(&self.inner),
            out_tx: self.out_tx.clone(),
        }
    }

    /// 非共有接続 (chatUser / reversiGame 用)。パラメータ付きで即時 connect。
    pub async fn connect_to_channel(
        &self,
        channel: &str,
        params: Option<Value>,
    ) -> (String, mpsc::Receiver<ChannelEvent>) {
        let id = random_id();
        let (tx, rx) = mpsc::channel(256);
        self.inner
            .subscribers
            .write()
            .await
            .entry(id.clone())
            .or_default()
            .push(tx);
        self.send_json(serde_json::json!({
            "type": "connect",
            "body": {"channel": channel, "id": id, "params": params}
        }))
        .await;
        (id, rx)
    }

    pub async fn disconnect_channel(&self, id: &str) {
        self.inner.subscribers.write().await.remove(id);
        self.send_json(serde_json::json!({
            "type": "disconnect",
            "body": {"id": id}
        }))
        .await;
    }

    /// 接続状態に関わらず送信。未接続ならバッファに積む。
    pub async fn send_json(&self, value: Value) {
        if *self.inner.state.read().await != ConnState::Connected {
            let mut buffer = self.inner.buffer.lock().await;
            if buffer.len() >= MAX_BUFFERED_MESSAGES {
                buffer.remove(0);
            }
            buffer.push(value);
            return;
        }
        let _ = self.out_tx.send(value);
    }

    /// チャンネルメッセージ送信 (`ch`)。
    pub async fn send_to_channel(&self, id: &str, event_type: &str, body: Value) {
        self.send_json(serde_json::json!({
            "type": "ch",
            "body": {"id": id, "type": event_type, "body": body}
        }))
        .await;
    }
}

/// 接続管理ループ。切断されるたびに backoff + jitter で再接続する。
async fn connection_manager(
    url: String,
    user_agent: Option<String>,
    mut out_rx: mpsc::UnboundedReceiver<Value>,
    inner: Arc<Inner>,
) {
    let mut attempt = 0u32;
    loop {
        if *inner.state.read().await == ConnState::Closed {
            return;
        }
        let mut established_at = None;
        match run_connection(
            &url,
            user_agent.as_deref(),
            &mut out_rx,
            &inner,
            &mut established_at,
        )
        .await
        {
            Ok(()) => {
                debug!("websocket connection closed cleanly");
            }
            Err(e) => {
                warn!("websocket error: {e}");
            }
        }
        // 接続が安定して生存していた場合だけバックオフ回数をリセットする。
        // accept 直後に close するサーバ (認証拒否・LB フラップ) や
        // 接続試行自体が長引いて失敗しただけのケースでリセットすると
        // 最小遅延のまま無限に殴り続けるため、確立後の生存時間で判定する。
        if established_at.is_some_and(|t| t.elapsed() >= std::time::Duration::from_secs(30)) {
            attempt = 0;
        }
        *inner.state.write().await = ConnState::Reconnecting;
        attempt = attempt.saturating_add(1);
        let backoff = reconnect_backoff(attempt);
        debug!("reconnecting in {backoff:?}");
        tokio::time::sleep(backoff).await;

        // 再接続成功時にチャンネルへ connect を再送するため、
        // run_connection 側で接続直後に pools を見て再送する
    }
}

async fn run_connection(
    url: &str,
    user_agent: Option<&str>,
    out_rx: &mut mpsc::UnboundedReceiver<Value>,
    inner: &Arc<Inner>,
    established_at: &mut Option<std::time::Instant>,
) -> Result<(), StreamError> {
    let uri: tokio_tungstenite::tungstenite::http::Uri =
        url.parse()
            .map_err(|e: tokio_tungstenite::tungstenite::http::uri::InvalidUri| {
                StreamError::InvalidUrl(e.to_string())
            })?;
    let mut request = tokio_tungstenite::tungstenite::ClientRequestBuilder::new(uri);
    if let Some(user_agent) = user_agent {
        request = request.with_header("User-Agent", user_agent);
    }
    let (ws, _) = tokio_tungstenite::connect_async(request).await?;
    let (mut write, mut read) = ws.split();

    *established_at = Some(std::time::Instant::now());
    *inner.state.write().await = ConnState::Connected;

    // バッファの再送
    // バッファ内の connect は下の pools 再送と重複しうるため、ID を記録して
    // pools 側からは同じ ID を送らないようにする。
    let mut buffered_connects = std::collections::HashSet::new();
    {
        let mut buffer = inner.buffer.lock().await;
        for value in buffer.drain(..) {
            if value.get("type").and_then(Value::as_str) == Some("connect") {
                if let Some(id) = value
                    .get("body")
                    .and_then(|b| b.get("id"))
                    .and_then(Value::as_str)
                {
                    buffered_connects.insert(id.to_string());
                }
            }
            let _ = inner_eventless_send(&mut write, value).await;
        }
    }

    // 再接続時: 全チャンネルの connect を再送
    {
        let pools = inner.pools.lock().await;
        for (channel, pool) in pools.iter().filter(|(_, p)| p.connected) {
            if buffered_connects.contains(&pool.id) {
                continue;
            }
            let msg = serde_json::json!({
                "type": "connect",
                "body": {"channel": channel, "id": pool.id}
            });
            let _ = inner_eventless_send(&mut write, msg).await;
        }
    }

    // 送受信一体ループ ('static 制約を避けるため単一タスクで select)。
    // - out_rx の送信メッセージ
    // - heartbeat ('h')
    // - 受信フレームの dispatch + idle timeout で half-open 検知
    let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
    loop {
        tokio::select! {
            Some(value) = out_rx.recv() => {
                inner_eventless_send(&mut write, value).await?;
            }
            _ = heartbeat.tick() => {
                // TS 版互換の heartbeat ('h')
                write.send(WsMessage::Text("h".into())).await?;
            }
            frame = tokio::time::timeout(IDLE_TIMEOUT, read.next()) => {
                let frame = match frame {
                    Err(_) => {
                        warn!("websocket idle timeout ({}s): forcing reconnect", IDLE_TIMEOUT.as_secs());
                        break;
                    }
                    Ok(None) => break,
                    Ok(Some(Err(e))) => return Err(StreamError::Ws(e)),
                    Ok(Some(Ok(f))) => f,
                };

                match frame {
                    WsMessage::Text(text) => {
                        dispatch_message(&text, inner).await;
                    }
                    WsMessage::Close(_) => break,
                    // ping/pong も含め他は無視 — tungstenite が ping へ自動応答する
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

async fn inner_eventless_send<S>(write: &mut S, value: Value) -> Result<(), StreamError>
where
    S: SinkExt<WsMessage, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    write
        .send(WsMessage::Text(value.to_string().into()))
        .await
        .map_err(StreamError::Ws)
}

async fn dispatch_message(text: &str, inner: &Arc<Inner>) {
    let parsed: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => return, // 壊れたフレームでストリーム全体を止めない (TS 版互換)
    };
    let Some(event_type) = parsed.get("type").and_then(Value::as_str) else {
        return;
    };
    let body = parsed.get("body").cloned().unwrap_or(Value::Null);

    if event_type == "channel" {
        let id = body
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let ch_event_type = body
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let ch_body = body.get("body").cloned().unwrap_or(Value::Null);
        let event = ChannelEvent {
            connection_id: id.clone(),
            event_type: ch_event_type,
            body: ch_body,
        };
        let subscribers = inner.subscribers.read().await;
        if let Some(senders) = subscribers.get(&id) {
            for tx in senders {
                // 欠落不可チャンネルの受信側が遅れた場合は明示ログ (設計書 §5.1)
                if tx.try_send(event.clone()).is_err() {
                    warn!("channel event receiver lagged on connection {id}");
                }
            }
        }
    } else {
        let _ = inner.event_tx.send(StreamEvent {
            event_type: event_type.to_string(),
            body,
        });
    }
}

fn reconnect_backoff(attempt: u32) -> Duration {
    let base = (2u64.pow(attempt.min(6))) * 1000; // 2,4,8,16,32,64→ capped below
    let jitter = rand::random::<u64>() % 1000;
    Duration::from_millis((base + jitter).min(60_000))
}

fn random_id() -> String {
    use rand::RngExt;
    use std::fmt::Write as _;
    let mut rng = rand::rng();
    let mut s = String::with_capacity(16);
    for _ in 0..16 {
        write!(s, "{:x}", rng.random_range(0u8..16)).unwrap();
    }
    s
}

fn urlencoded(s: &str) -> String {
    // パーセントエンコードは UTF-8 のバイト列に対して行う。
    // 文字単位で `c as u32` を出すと非 ASCII が壊れる。
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(*b));
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// 共有接続の利用側ハンドル。drop で利用者カウントを減らし、
/// 全員いなくなって 3 秒経過後に disconnect を送る (再利用の猶予)。
pub struct SharedConnection {
    rx: mpsc::Receiver<ChannelEvent>,
    channel: String,
    inner: std::sync::Weak<Inner>,
    out_tx: mpsc::UnboundedSender<Value>,
}

impl SharedConnection {
    pub async fn recv(&mut self) -> Option<ChannelEvent> {
        self.rx.recv().await
    }
}

impl Drop for SharedConnection {
    fn drop(&mut self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let channel = self.channel.clone();
        let out_tx = self.out_tx.clone();
        tokio::spawn(async move {
            let (id, generation, should_schedule) = {
                let mut pools = inner.pools.lock().await;
                let Some(pool) = pools.get_mut(&channel) else {
                    return;
                };
                pool.users = pool.users.saturating_sub(1);
                (pool.id.clone(), pool.generation, pool.users == 0)
            };
            if !should_schedule {
                return;
            }
            // 再利用の猶予 (TS 版の 3 秒タイマー互換)
            tokio::time::sleep(POOL_DISPOSE_DELAY).await;
            let should_disconnect = {
                let pools = inner.pools.lock().await;
                pools.get(&channel).is_some_and(|pool| {
                    pool.users == 0 && pool.generation == generation && pool.connected
                })
            };
            if should_disconnect {
                {
                    let mut pools = inner.pools.lock().await;
                    if let Some(pool) = pools.get_mut(&channel) {
                        pool.connected = false;
                    }
                }
                let _ = out_tx.send(serde_json::json!({
                    "type": "disconnect",
                    "body": {"id": id}
                }));
            }
        });
    }
}
