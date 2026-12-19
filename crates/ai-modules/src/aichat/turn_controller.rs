//! turn-controller.ts の移植。連投合流 (coalesce) と中断可能な生成フェーズ。
//! TS の setTimeout+resolver パターンを tokio の oneshot/sleep で再構成。

use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{oneshot, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnPhase {
    Idle,
    Collecting,
    Generating,
    Committing,
}

pub struct CoalesceConfig {
    /// 連投合流の待機窓 (ms)。0以下ならデバウンス無効
    pub coalesce_window_ms: u64,
    /// 句点なし・短文時の最大延長待機時間 (ms)
    pub coalesce_max_wait_ms: u64,
    /// 1セッションで許可する連続Abort回数上限 (Livelock防止)
    pub max_abort_retries: u32,
}

impl Default for CoalesceConfig {
    fn default() -> Self {
        Self {
            coalesce_window_ms: 0,
            coalesce_max_wait_ms: 0,
            max_abort_retries: 2,
        }
    }
}

pub struct MergedTurnBatch<T> {
    pub latest_message: T,
    pub messages: Vec<T>,
    pub was_superseded: bool,
    pub was_coalesced: bool,
    pub merged_text: String,
}

/// 句点/末尾記号による動的待機時間 (TS computeDynamicDelay parity)
fn compute_dynamic_delay(text: &str, base_window_ms: u64) -> u64 {
    let trimmed = text.trim();
    // TS parity: 短文(24字以下)かつ句点・疑問符がない場合は入力途中の可能性が高いため1.4倍待つ
    let re_terminal = regex::Regex::new(r"[。！!？?]$").unwrap();
    if !trimmed.is_empty() && trimmed.chars().count() <= 24 && !re_terminal.is_match(trimmed) {
        return (base_window_ms as f64 * 1.4).round() as u64;
    }
    base_window_ms
}

pub trait CoalesceMessage: Clone + Send + 'static {
    fn text(&self) -> String;
}

#[allow(dead_code)] // collecting/first_enqueued_at は世代管理の将来拡張用
struct SessionTurnSlot {
    generation_phase: TurnPhase,
    collecting: bool,
    first_enqueued_at: i64,
    abort_count: u32,
    generation_epoch: u64,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// セッション単位のターン制御。
/// 合流はセッションごとに専用の debounce タスクを spawn し、
/// メッセージは mpsc で流す tokio パターンで実装する
pub struct SessionTurnController {
    slots: Arc<Mutex<HashMap<String, SessionTurnSlot>>>,
    cancel_tokens: Arc<Mutex<HashMap<String, tokio_util::sync::CancellationToken>>>,
}

impl Default for SessionTurnController {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionTurnController {
    pub fn new() -> Self {
        Self {
            slots: Arc::new(Mutex::new(HashMap::new())),
            cancel_tokens: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn get_phase(&self, session_key: &str) -> TurnPhase {
        let slots = self.slots.lock().await;
        slots
            .get(session_key)
            .map(|s| s.generation_phase)
            .unwrap_or(TurnPhase::Idle)
    }

    /// GENERATING 中のセッションを中断する (TS tryAbortGenerating parity)
    pub async fn try_abort_generating(&self, session_key: &str, max_abort_retries: u32) -> bool {
        let mut slots = self.slots.lock().await;
        let Some(slot) = slots.get_mut(session_key) else {
            return false;
        };
        if slot.generation_phase != TurnPhase::Generating {
            return false;
        }
        if slot.abort_count >= max_abort_retries {
            return false;
        }
        slot.abort_count += 1;
        drop(slots);
        let tokens = self.cancel_tokens.lock().await;
        if let Some(token) = tokens.get(session_key) {
            token.cancel();
            true
        } else {
            false
        }
    }

    pub async fn mark_committing(&self, session_key: &str) {
        let mut slots = self.slots.lock().await;
        if let Some(slot) = slots.get_mut(session_key) {
            if slot.generation_phase == TurnPhase::Generating {
                slot.generation_phase = TurnPhase::Committing;
            }
        }
    }

    /// 生成フェーズの開始。キャンセルトークンを返す
    pub async fn begin_generation(&self, session_key: &str) -> tokio_util::sync::CancellationToken {
        let token = tokio_util::sync::CancellationToken::new();
        self.cancel_tokens
            .lock()
            .await
            .insert(session_key.to_string(), token.clone());
        let mut slots = self.slots.lock().await;
        let slot = slots
            .entry(session_key.to_string())
            .or_insert(SessionTurnSlot {
                generation_phase: TurnPhase::Idle,
                collecting: false,
                first_enqueued_at: now_ms(),
                abort_count: 0,
                generation_epoch: 0,
            });
        slot.generation_phase = TurnPhase::Generating;
        slot.generation_epoch += 1;
        token
    }

    pub async fn finish_generation(&self, session_key: &str, completed: bool) {
        let mut slots = self.slots.lock().await;
        // 完了時はスロット自体を削除する — 新規メンションごとに投稿IDキーの
        // スロットが残り続けメモリリークになるのを防ぐ。
        // 中断時は abort_count を retry 判定に使うため保持する
        if completed {
            slots.remove(session_key);
        } else if let Some(slot) = slots.get_mut(session_key) {
            slot.generation_phase = TurnPhase::Idle;
        }
        drop(slots);
        self.cancel_tokens.lock().await.remove(session_key);
    }

    /// 連投合流 (TS collectOrCoalesce parity)。
    /// window <= 0 なら即時返却。それ以外は pending に追加して
    /// デバウンス後にバッチを返す。新メッセージで置き換わった場合は None
    pub async fn collect_or_coalesce<T: CoalesceMessage>(
        &self,
        session_key: &str,
        msg: T,
        cfg: &CoalesceConfig,
        state: &Arc<CoalesceState<T>>,
    ) -> Option<MergedTurnBatch<T>> {
        if cfg.coalesce_window_ms == 0 {
            return Some(MergedTurnBatch {
                latest_message: msg.clone(),
                messages: vec![msg.clone()],
                was_superseded: false,
                was_coalesced: false,
                merged_text: msg.text().trim().to_string(),
            });
        }

        let (tx, rx) = oneshot::channel::<bool>();
        let delay = {
            let mut inner = state.inner.lock().await;
            let entry = inner
                .entry(session_key.to_string())
                .or_insert_with(|| PendingCoalesce {
                    messages: Vec::new(),
                    first_enqueued_at: now_ms(),
                    supersede_tx: Vec::new(),
                    generation: 0,
                });
            entry.generation += 1;
            let generation = entry.generation;
            // 前の waiter を supersede (TS parity — 新着は古い待機を null で解消)
            for prev in entry.supersede_tx.drain(..) {
                let _ = prev.send(true);
            }
            entry.supersede_tx.push(tx);
            entry.messages.push(msg.clone());
            let elapsed = now_ms() - entry.first_enqueued_at;
            let remaining_cap = cfg
                .coalesce_max_wait_ms
                .saturating_sub(elapsed.max(0) as u64);
            let d = compute_dynamic_delay(&msg.text(), cfg.coalesce_window_ms)
                .min(remaining_cap.max(1));
            // デバウンスタスクを (再)起動
            let state2 = state.clone();
            let key = session_key.to_string();
            let gen = generation;
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(d.max(1))).await;
                let mut inner = state2.inner.lock().await;
                if let Some(entry) = inner.get_mut(&key) {
                    if entry.generation == gen {
                        if let Some(tx) = entry.supersede_tx.pop() {
                            entry.supersede_tx.clear();
                            let _ = tx.send(false);
                        }
                    }
                }
            });
            d
        };
        let _ = delay;

        match rx.await {
            Ok(true) | Err(_) => None, // superseded or dropped
            Ok(false) => {
                let mut inner = state.inner.lock().await;
                let entry = inner.remove(session_key)?;
                if entry.messages.is_empty() {
                    return None;
                }
                let latest = entry.messages.last().cloned()?;
                let was_coalesced = entry.messages.len() > 1;
                let merged_text = entry
                    .messages
                    .iter()
                    .map(|m| m.text().trim().to_string())
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                Some(MergedTurnBatch {
                    latest_message: latest,
                    messages: entry.messages,
                    was_superseded: false,
                    was_coalesced,
                    merged_text,
                })
            }
        }
    }
}

pub struct PendingCoalesce<T> {
    pub messages: Vec<T>,
    pub first_enqueued_at: i64,
    pub supersede_tx: Vec<oneshot::Sender<bool>>,
    pub generation: u64,
}

pub struct CoalesceState<T> {
    pub inner: Mutex<HashMap<String, PendingCoalesce<T>>>,
}

impl<T> Default for CoalesceState<T> {
    fn default() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }
}

/// 親ノートの存在確認 (TS verifyParentNoteExists parity)。
/// 削除済みなら返信中止のため false
pub fn is_deleted_note_error(error_message: &str, status: Option<u16>) -> bool {
    if status == Some(404) || status == Some(400) {
        return true;
    }
    let re = regex::Regex::new(r"(?i)NO_SUCH_NOTE|note not found").unwrap();
    re.is_match(error_message)
}

impl CoalesceMessage for ai_core::Message {
    fn text(&self) -> String {
        self.text.clone().unwrap_or_default()
    }
}
