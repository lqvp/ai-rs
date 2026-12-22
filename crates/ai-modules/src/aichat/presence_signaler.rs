//! presence-signaler.ts の移植。思考中/検索中リアクションの出し分け。
//! ノート単位の直列化・世代番号による古い操作の無効化まで TS parity。

use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

pub struct PresenceReactionConfig {
    pub enabled: Option<bool>,
    pub delay_ms: Option<u64>,
    pub thinking_emoji: Option<String>,
    pub searching_emoji: Option<String>,
}

impl PresenceReactionConfig {
    /// config の aichat.presenceReaction セクションから構築
    pub fn from_config(config: &ai_config::Config) -> Self {
        Self {
            enabled: config.aichat_presence_reaction().and_then(|s| s.enabled),
            delay_ms: config
                .aichat_presence_reaction()
                .and_then(|s| s.delay_ms)
                .map(|v| v as u64),
            thinking_emoji: config
                .aichat_presence_reaction()
                .and_then(|s| s.thinking_emoji.as_deref())
                .map(std::string::ToString::to_string),
            searching_emoji: config
                .aichat_presence_reaction()
                .and_then(|s| s.searching_emoji.as_deref())
                .map(std::string::ToString::to_string),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalReactionReplacement {
    AlreadyPresent,
    CreateAttempted,
    None,
}

fn search_tool_pattern() -> regex::Regex {
    regex::Regex::new(r"(?i)^(?:kagi_|exa_|web_source_read|misskey_search|mcp__|weather_|kiatsu_)")
        .unwrap()
}

/// presence 開始の待ち時間を ±20% の範囲で揺らす。
pub fn jittered_delay_ms(base_ms: u64, jitter: f64) -> u64 {
    let jitter = jitter.clamp(-1.0, 1.0) * 0.2;
    ((base_ms as f64) * (1.0 + jitter)).max(0.0) as u64
}

pub type ApiCall = Arc<
    dyn Fn(
            String,
            serde_json::Value,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<serde_json::Value, String>> + Send>,
        > + Send
        + Sync,
>;

pub struct PresenceSignaler {
    /// 思考中リアクションを付与したノートID -> 付与済み絵文字
    active_reactions: Arc<Mutex<HashMap<String, String>>>,
    /// presence 付与前の元のリアクション (None は未リアクション)
    original_reactions: Arc<Mutex<HashMap<String, Option<String>>>>,
    /// ノート単位の直列化ロック
    note_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    /// 世代番号 (古い操作を無効化)
    epochs: Arc<Mutex<HashMap<String, u64>>>,
}

impl Default for PresenceSignaler {
    fn default() -> Self {
        Self::new()
    }
}

impl PresenceSignaler {
    pub fn new() -> Self {
        Self {
            active_reactions: Arc::new(Mutex::new(HashMap::new())),
            original_reactions: Arc::new(Mutex::new(HashMap::new())),
            note_locks: Arc::new(Mutex::new(HashMap::new())),
            epochs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    async fn note_lock(&self, note_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.note_locks.lock().await;
        locks
            .entry(note_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    async fn bump_epoch(&self, note_id: &str) -> u64 {
        let mut epochs = self.epochs.lock().await;
        let next = epochs.get(note_id).copied().unwrap_or(0) + 1;
        epochs.insert(note_id.to_string(), next);
        next
    }

    async fn current_epoch(&self, note_id: &str) -> u64 {
        self.epochs.lock().await.get(note_id).copied().unwrap_or(0)
    }

    /// 思考中リアクションの適用 (世代チェックつき)
    async fn apply_presence_reaction(&self, note_id: &str, emoji: &str, epoch: u64, api: &ApiCall) {
        if self.current_epoch(note_id).await != epoch {
            return;
        }
        let lock = self.note_lock(note_id).await;
        let _guard = lock.lock().await;
        if self.current_epoch(note_id).await != epoch {
            return;
        }
        // 既に同じ絵文字が付いていれば何もしない (TS parity)
        {
            let active = self.active_reactions.lock().await;
            if active.get(note_id).is_some_and(|e| e == emoji) {
                return;
            }
        }
        // presence 付与前に元のリアクションを保存 (失敗時は未リアクション扱い)
        if !self.original_reactions.lock().await.contains_key(note_id) {
            let original = match api(
                "notes/show".to_string(),
                serde_json::json!({ "noteId": note_id }),
            )
            .await
            {
                Ok(note) => note
                    .get("myReaction")
                    .and_then(|v| v.as_str())
                    .map(std::string::ToString::to_string),
                Err(_) => None,
            };
            self.original_reactions
                .lock()
                .await
                .insert(note_id.to_string(), original);
        }
        // 既存があれば先に消す
        let had_existing = {
            let mut active = self.active_reactions.lock().await;
            active.remove(note_id).is_some()
        };
        if had_existing {
            let _ = api(
                "notes/reactions/delete".to_string(),
                serde_json::json!({ "noteId": note_id }),
            )
            .await;
        }
        if api(
            "notes/reactions/create".to_string(),
            serde_json::json!({ "noteId": note_id, "reaction": emoji }),
        )
        .await
        .is_ok()
        {
            self.active_reactions
                .lock()
                .await
                .insert(note_id.to_string(), emoji.to_string());
        }
    }

    /// 思考開始 — 閾値後に思考中リアクションを1回だけ付与 (TS startThinking parity)
    pub async fn start_thinking(
        self: &Arc<Self>,
        note_id: &str,
        is_chat: bool,
        config: &PresenceReactionConfig,
        allow_reaction: bool,
        api: ApiCall,
    ) {
        if !allow_reaction || is_chat || config.enabled == Some(false) {
            return;
        }
        let delay_ms = config.delay_ms.unwrap_or(2200);
        // 毎回同じ間隔で反応し始めないよう少し揺らす
        use rand::RngExt;
        let jitter = rand::rng().random::<f64>() * 2.0 - 1.0;
        let delay_ms = jittered_delay_ms(delay_ms, jitter);
        let emoji = config
            .thinking_emoji
            .clone()
            .unwrap_or_else(|| "👀".to_string());
        let this = self.clone();
        let note_id = note_id.to_string();
        // clear / replace より前に世代を確定させる (spawn 後に読むと古い付与が復活する)
        let epoch = self.current_epoch(&note_id).await;
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            // 世代が変わっていなければ適用
            this.apply_presence_reaction(&note_id, &emoji, epoch, &api)
                .await;
        });
    }

    /// ツール開始 — 調査系なら即 🔍 へ (TS onToolCallStart parity)
    pub async fn on_tool_call_start(
        self: &Arc<Self>,
        note_id: &str,
        is_chat: bool,
        tool_name: &str,
        config: &PresenceReactionConfig,
        allow_reaction: bool,
        api: ApiCall,
    ) {
        if !allow_reaction || is_chat || config.enabled == Some(false) {
            return;
        }
        if !search_tool_pattern().is_match(tool_name) {
            return;
        }
        let emoji = config
            .searching_emoji
            .clone()
            .unwrap_or_else(|| "🔍".to_string());
        let this = self.clone();
        let note_id = note_id.to_string();
        let epoch = self.current_epoch(&note_id).await;
        tokio::spawn(async move {
            this.apply_presence_reaction(&note_id, &emoji, epoch, &api)
                .await;
        });
    }

    /// presence リアクションが付与済みか (TS hasActivePresence parity)
    pub async fn has_active_presence(&self, note_id: &str) -> bool {
        self.active_reactions.lock().await.contains_key(note_id)
    }

    /// 思考中リアクションを無音で解除 (TS clearPresenceReaction parity)
    pub async fn clear_presence_reaction(&self, note_id: &str, api: &ApiCall) {
        self.bump_epoch(note_id).await;
        let lock = self.note_lock(note_id).await;
        let _guard = lock.lock().await;
        let existing = self.active_reactions.lock().await.remove(note_id);
        let original = self
            .original_reactions
            .lock()
            .await
            .remove(note_id)
            .flatten();
        if existing.is_some() {
            let _ = api(
                "notes/reactions/delete".to_string(),
                serde_json::json!({ "noteId": note_id }),
            )
            .await;
            if let Some(original) = original {
                let _ = api(
                    "notes/reactions/create".to_string(),
                    serde_json::json!({ "noteId": note_id, "reaction": original }),
                )
                .await;
            }
        }
    }

    /// 最終リアクションへの差し替え (TS replaceWithFinalReaction parity)
    pub async fn replace_with_final_reaction<F, Fut>(
        &self,
        note_id: &str,
        next_emoji: Option<&str>,
        create_reaction: F,
        api: &ApiCall,
    ) -> FinalReactionReplacement
    where
        F: FnOnce(String) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        self.bump_epoch(note_id).await;
        let lock = self.note_lock(note_id).await;
        let _guard = lock.lock().await;
        let prev = self.active_reactions.lock().await.remove(note_id);
        let original = self
            .original_reactions
            .lock()
            .await
            .remove(note_id)
            .flatten();
        if let Some(prev_emoji) = &prev {
            if Some(prev_emoji.as_str()) == next_emoji {
                self.active_reactions
                    .lock()
                    .await
                    .insert(note_id.to_string(), prev_emoji.clone());
                return FinalReactionReplacement::AlreadyPresent;
            }
            let _ = api(
                "notes/reactions/delete".to_string(),
                serde_json::json!({ "noteId": note_id }),
            )
            .await;
        }
        if let Some(next) = next_emoji {
            create_reaction(next.to_string()).await;
            FinalReactionReplacement::CreateAttempted
        } else {
            if prev.is_some() {
                if let Some(original) = original {
                    let _ = api(
                        "notes/reactions/create".to_string(),
                        serde_json::json!({ "noteId": note_id, "reaction": original }),
                    )
                    .await;
                }
            }
            FinalReactionReplacement::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    type RecordedCalls = Arc<StdMutex<Vec<(String, serde_json::Value)>>>;

    fn recording_api(calls: RecordedCalls) -> ApiCall {
        Arc::new(move |endpoint, params| {
            calls.lock().unwrap().push((endpoint, params));
            Box::pin(async { Ok::<serde_json::Value, String>(serde_json::json!({})) })
        })
    }

    fn api_with_my_reaction(calls: RecordedCalls, my_reaction: Option<&'static str>) -> ApiCall {
        Arc::new(move |endpoint, params| {
            calls.lock().unwrap().push((endpoint.clone(), params));
            let is_show = endpoint == "notes/show";
            Box::pin(async move {
                if is_show {
                    let mut note = serde_json::json!({"id": "n1"});
                    if let Some(reaction) = my_reaction {
                        note["myReaction"] = serde_json::json!(reaction);
                    }
                    Ok(note)
                } else {
                    Ok(serde_json::json!({}))
                }
            })
        })
    }

    fn presence_config() -> PresenceReactionConfig {
        PresenceReactionConfig {
            enabled: Some(true),
            delay_ms: Some(0),
            thinking_emoji: None,
            searching_emoji: None,
        }
    }

    #[test]
    fn jitter_stays_within_twenty_percent() {
        assert_eq!(jittered_delay_ms(1_000, -1.0), 800);
        assert_eq!(jittered_delay_ms(1_000, 0.0), 1_000);
        assert_eq!(jittered_delay_ms(1_000, 1.0), 1_200);
        assert_eq!(jittered_delay_ms(0, 1.0), 0);
    }

    #[tokio::test]
    async fn clear_presence_restores_original_reaction() {
        let signaler = PresenceSignaler::new();
        signaler
            .active_reactions
            .lock()
            .await
            .insert("n1".to_string(), "👀".to_string());
        signaler
            .original_reactions
            .lock()
            .await
            .insert("n1".to_string(), Some("👍".to_string()));
        let calls: RecordedCalls = Arc::new(StdMutex::new(Vec::new()));
        let api = recording_api(calls.clone());

        signaler.clear_presence_reaction("n1", &api).await;

        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "notes/reactions/delete");
        assert_eq!(calls[1].0, "notes/reactions/create");
        assert_eq!(calls[1].1["reaction"], "👍");
        assert!(!signaler.has_active_presence("n1").await);
        assert!(signaler.original_reactions.lock().await.get("n1").is_none());
    }

    #[tokio::test]
    async fn clear_presence_without_original_keeps_reaction_deleted() {
        let signaler = PresenceSignaler::new();
        signaler
            .active_reactions
            .lock()
            .await
            .insert("n1".to_string(), "👀".to_string());
        signaler
            .original_reactions
            .lock()
            .await
            .insert("n1".to_string(), None);
        let calls: RecordedCalls = Arc::new(StdMutex::new(Vec::new()));
        let api = recording_api(calls.clone());

        signaler.clear_presence_reaction("n1", &api).await;

        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "notes/reactions/delete");
    }

    #[tokio::test]
    async fn replace_with_none_restores_original_reaction() {
        let signaler = PresenceSignaler::new();
        signaler
            .active_reactions
            .lock()
            .await
            .insert("n1".to_string(), "👀".to_string());
        signaler
            .original_reactions
            .lock()
            .await
            .insert("n1".to_string(), Some("👍".to_string()));
        let calls: RecordedCalls = Arc::new(StdMutex::new(Vec::new()));
        let api = recording_api(calls.clone());
        let created: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
        let created_clone = created.clone();

        let replacement = signaler
            .replace_with_final_reaction(
                "n1",
                None,
                move |emoji| {
                    created_clone.lock().unwrap().push(emoji);
                    async {}
                },
                &api,
            )
            .await;

        assert_eq!(replacement, FinalReactionReplacement::None);
        assert_eq!(created.lock().unwrap().len(), 0);
        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "notes/reactions/delete");
        assert_eq!(calls[1].0, "notes/reactions/create");
        assert_eq!(calls[1].1["reaction"], "👍");
        assert!(signaler.original_reactions.lock().await.get("n1").is_none());
    }

    #[tokio::test]
    async fn replace_with_some_prefers_final_and_clears_original() {
        let signaler = PresenceSignaler::new();
        signaler
            .active_reactions
            .lock()
            .await
            .insert("n1".to_string(), "👀".to_string());
        signaler
            .original_reactions
            .lock()
            .await
            .insert("n1".to_string(), Some("👍".to_string()));
        let calls: RecordedCalls = Arc::new(StdMutex::new(Vec::new()));
        let api = recording_api(calls.clone());
        let created: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
        let created_clone = created.clone();

        let replacement = signaler
            .replace_with_final_reaction(
                "n1",
                Some("🎉"),
                move |emoji| {
                    created_clone.lock().unwrap().push(emoji);
                    async {}
                },
                &api,
            )
            .await;

        assert_eq!(replacement, FinalReactionReplacement::CreateAttempted);
        assert_eq!(*created.lock().unwrap(), vec!["🎉".to_string()]);
        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "notes/reactions/delete");
        assert!(signaler.original_reactions.lock().await.get("n1").is_none());
    }

    #[tokio::test]
    async fn apply_presence_records_original_reaction_before_creating() {
        let signaler = PresenceSignaler::new();
        let calls: RecordedCalls = Arc::new(StdMutex::new(Vec::new()));
        let api = api_with_my_reaction(calls.clone(), Some("👍"));

        signaler.apply_presence_reaction("n1", "👀", 0, &api).await;

        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "notes/show");
        assert_eq!(calls[1].0, "notes/reactions/create");
        assert_eq!(
            signaler.original_reactions.lock().await.get("n1"),
            Some(&Some("👍".to_string()))
        );
        assert!(signaler.has_active_presence("n1").await);
    }

    #[tokio::test]
    async fn allow_reaction_false_skips_presence_api_calls() {
        let signaler = Arc::new(PresenceSignaler::new());
        let calls: RecordedCalls = Arc::new(StdMutex::new(Vec::new()));
        let config = presence_config();

        signaler
            .start_thinking("n1", false, &config, false, recording_api(calls.clone()))
            .await;
        signaler
            .on_tool_call_start(
                "n1",
                false,
                "kagi_search",
                &config,
                false,
                recording_api(calls.clone()),
            )
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        assert_eq!(calls.lock().unwrap().len(), 0);
        assert!(!signaler.has_active_presence("n1").await);
    }
}
