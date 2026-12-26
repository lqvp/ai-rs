//! turn-controller.ts の移植。連投合流 (coalesce) と中断可能な生成フェーズ。
//! TS の setTimeout+resolver パターンを tokio の oneshot/sleep で再構成。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{oneshot, Mutex};

/// 合流エントリの世代番号。エントリ削除・再作成をまたいでも一意になるよう
/// プロセス全体で単調増加させる (エントリ毎のリセットだと、旧エントリの
/// 残存タイマーが新エントリの同じ世代番号に一致して早く起きてしまう)。
static NEXT_COALESCE_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_coalesce_generation() -> u64 {
    NEXT_COALESCE_GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// デバウンス完了後の取り出し。待機中に別のメッセージが世代を進めていたら
/// 古い waiter は何も取らずに降りる (新しい waiter がエントリを引き継ぐ)。
async fn take_coalesced_batch<T: CoalesceMessage>(
    state: &Arc<CoalesceState<T>>,
    session_key: &str,
    expected_generation: u64,
) -> Option<MergedTurnBatch<T>> {
    let mut inner = state.inner.lock().await;
    let entry = inner.get(session_key)?;
    if entry.generation != expected_generation {
        return None;
    }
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
    /// 現在の生成ターンを開始したユーザー。別ユーザーによる中断を防ぐ
    owner_user_id: Option<String>,
    /// 現在の生成ターンのキャンセルトークン。所有者・フェーズ・中断回数と
    /// 同じ `slots` ロックの下で中断する (ロックを分けると世代が入れ替わった
    /// 直後に別ユーザーの新しいターンを中断してしまう)
    cancel_token: Option<tokio_util::sync::CancellationToken>,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// セッション単位のターン制御。
/// 合流はセッションごとに専用の debounce タスクを spawn し、
/// メッセージは mpsc で流す tokio パターンで実装する
pub struct SessionTurnController {
    slots: Arc<Mutex<HashMap<String, SessionTurnSlot>>>,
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
        }
    }

    pub async fn get_phase(&self, session_key: &str) -> TurnPhase {
        let slots = self.slots.lock().await;
        slots
            .get(session_key)
            .map_or(TurnPhase::Idle, |s| s.generation_phase)
    }

    /// GENERATING 中のセッションを中断する (TS tryAbortGenerating parity)。
    /// 中断できるのはそのターンを開始したユーザー本人だけ
    pub async fn try_abort_generating(
        &self,
        session_key: &str,
        max_abort_retries: u32,
        requester_user_id: &str,
    ) -> bool {
        let mut slots = self.slots.lock().await;
        let Some(slot) = slots.get_mut(session_key) else {
            return false;
        };
        if slot.generation_phase != TurnPhase::Generating {
            return false;
        }
        if slot.owner_user_id.as_deref() != Some(requester_user_id) {
            return false;
        }
        if slot.abort_count >= max_abort_retries {
            return false;
        }
        if let Some(token) = &slot.cancel_token {
            token.cancel();
            slot.abort_count += 1;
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
    pub async fn begin_generation(
        &self,
        session_key: &str,
        owner_user_id: &str,
    ) -> tokio_util::sync::CancellationToken {
        let token = tokio_util::sync::CancellationToken::new();
        let mut slots = self.slots.lock().await;
        let slot = slots
            .entry(session_key.to_string())
            .or_insert(SessionTurnSlot {
                generation_phase: TurnPhase::Idle,
                collecting: false,
                first_enqueued_at: now_ms(),
                abort_count: 0,
                generation_epoch: 0,
                owner_user_id: None,
                cancel_token: None,
            });
        slot.generation_phase = TurnPhase::Generating;
        slot.generation_epoch += 1;
        slot.owner_user_id = Some(owner_user_id.to_string());
        slot.cancel_token = Some(token.clone());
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
            slot.cancel_token = None;
        }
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
        let waiter_generation = {
            let mut inner = state.inner.lock().await;
            let entry = inner
                .entry(session_key.to_string())
                .or_insert_with(|| PendingCoalesce {
                    messages: Vec::new(),
                    first_enqueued_at: now_ms(),
                    supersede_tx: Vec::new(),
                    generation: 0,
                });
            let generation = next_coalesce_generation();
            entry.generation = generation;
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
            generation
        };

        match rx.await {
            Ok(true) | Err(_) => None, // superseded or dropped
            Ok(false) => take_coalesced_batch(state, session_key, waiter_generation).await,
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

impl CoalesceMessage for ai_core::Message {
    fn text(&self) -> String {
        self.text.clone().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[derive(Clone)]
    struct TestMessage(&'static str);

    impl CoalesceMessage for TestMessage {
        fn text(&self) -> String {
            self.0.to_string()
        }
    }

    #[test]
    fn next_coalesce_generation_is_strictly_increasing() {
        let gens: HashSet<u64> = (0..16).map(|_| next_coalesce_generation()).collect();
        assert_eq!(gens.len(), 16, "世代番号は一意であること");
        let first = next_coalesce_generation();
        let second = next_coalesce_generation();
        assert!(second > first, "世代番号は単調増加すること");
    }

    #[tokio::test]
    async fn take_coalesced_batch_with_stale_generation_returns_none_and_keeps_entry() {
        let state: Arc<CoalesceState<TestMessage>> = Arc::new(CoalesceState::default());
        let current = next_coalesce_generation();
        let stale = next_coalesce_generation();
        state.inner.lock().await.insert(
            "key".to_string(),
            PendingCoalesce {
                messages: vec![TestMessage("hello")],
                first_enqueued_at: 0,
                supersede_tx: Vec::new(),
                generation: current,
            },
        );
        let batch = take_coalesced_batch(&state, "key", stale).await;
        assert!(batch.is_none());
        let inner = state.inner.lock().await;
        let entry = inner.get("key").expect("stale waiter はエントリを消さない");
        assert_eq!(entry.messages.len(), 1);
        assert_eq!(entry.generation, current);
    }

    #[tokio::test]
    async fn abort_only_by_turn_owner() {
        let controller = SessionTurnController::new();
        let token = controller.begin_generation("session", "u-1").await;

        assert!(
            !controller.try_abort_generating("session", 3, "u-2").await,
            "別ユーザーは中断できない"
        );
        assert!(!token.is_cancelled());
        assert!(controller.try_abort_generating("session", 3, "u-1").await);
        assert!(token.is_cancelled());
    }

    #[tokio::test]
    async fn abort_cancels_current_token_atomically_and_respects_retry_limit() {
        let controller = SessionTurnController::new();
        let first = controller.begin_generation("session", "u-1").await;
        assert!(controller.try_abort_generating("session", 1, "u-1").await);
        assert!(first.is_cancelled());
        // max_abort_retries=1 なので2回目は拒否
        assert!(!controller.try_abort_generating("session", 1, "u-1").await);

        // 新しい生成世代の開始後は、旧世代のトークンではなく新しいトークンが中断される
        let second = controller.begin_generation("session", "u-2").await;
        assert!(!second.is_cancelled());
        assert!(
            !controller.try_abort_generating("session", 3, "u-1").await,
            "旧所有者は新しい世代を中断できない"
        );
        assert!(!second.is_cancelled());
        assert!(controller.try_abort_generating("session", 3, "u-2").await);
        assert!(second.is_cancelled());
    }

    #[tokio::test]
    async fn finish_generation_clears_token_and_blocks_abort() {
        let controller = SessionTurnController::new();
        let token = controller.begin_generation("session", "u-1").await;
        controller.finish_generation("session", true).await;
        assert!(
            !controller.try_abort_generating("session", 3, "u-1").await,
            "完了後はスロットが消えているため中断できない"
        );
        assert!(!token.is_cancelled());

        let token2 = controller.begin_generation("session", "u-1").await;
        controller.finish_generation("session", false).await;
        assert_eq!(controller.get_phase("session").await, TurnPhase::Idle);
        assert!(
            !controller.try_abort_generating("session", 3, "u-1").await,
            "Idle では中断できない"
        );
        assert!(!token2.is_cancelled());
    }

    #[tokio::test]
    async fn take_coalesced_batch_with_current_generation_returns_batch_and_removes_entry() {
        let state: Arc<CoalesceState<TestMessage>> = Arc::new(CoalesceState::default());
        let current = next_coalesce_generation();
        state.inner.lock().await.insert(
            "key".to_string(),
            PendingCoalesce {
                messages: vec![TestMessage("first"), TestMessage("second")],
                first_enqueued_at: 0,
                supersede_tx: Vec::new(),
                generation: current,
            },
        );
        let batch = take_coalesced_batch(&state, "key", current)
            .await
            .expect("現世代の waiter はバッチを取得できる");
        assert_eq!(batch.messages.len(), 2);
        assert_eq!(batch.latest_message.0, "second");
        assert!(batch.was_coalesced);
        assert_eq!(batch.merged_text, "first\nsecond");
        assert!(state.inner.lock().await.get("key").is_none());
    }
}
