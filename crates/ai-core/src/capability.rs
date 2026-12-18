//! capability ポート。設計書 §3.3 — `#556` 自然言語モジュール実行基盤の Rust 版。
//!
//! ai-aichat が LLM tool として他モジュールの機能を呼び出すための抽象。
//! 確認待ち (NeedsConfirmation) の保留状態は ai-core が `contexts` テーブルに
//! 永続化し、aichat は会話 UX のみ担当する (所有権固定)。

use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CapabilityRisk {
    Read,
    UserState,
    PrivateWrite,
    PublicWrite,
    Privileged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapabilityStatus {
    Ok,
    Error,
    Denied,
    NeedsConfirmation,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct CapabilityArtifact {
    pub id: String,
    pub filename: Option<String>,
    pub role: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CapabilityResult {
    pub status: CapabilityStatus,
    /// LLM へ返す事実。装飾済みの最終返信文ではなく結果の正確な内容。
    pub summary: String,
    pub data: Option<Value>,
    pub artifacts: Vec<CapabilityArtifact>,
    /// ライセンス表示など最終返信へ必ず付けるべき出典。
    pub attributions: Vec<String>,
    pub created_note_ids: Vec<String>,
    pub reaction: Option<String>,
}

impl CapabilityResult {
    pub fn ok(summary: impl Into<String>) -> Self {
        Self {
            status: CapabilityStatus::Ok,
            summary: summary.into(),
            data: None,
            artifacts: Vec::new(),
            attributions: Vec::new(),
            created_note_ids: Vec::new(),
            reaction: None,
        }
    }

    pub fn error(summary: impl Into<String>) -> Self {
        Self {
            status: CapabilityStatus::Error,
            summary: summary.into(),
            ..Self::ok("")
        }
    }
}

/// 実行コンテキスト。risk ベースのアクセス制御に使う情報を保持。
/// TS 版の `ctx.msg` 相当のフィールドを持ち、capability が依頼者に応答できるようにする。
pub struct CapabilityExecutionContext {
    pub is_master: bool,
    /// 設定済み masterUserId とローカルユーザーの ID が厳密一致した場合だけ true。
    pub is_verified_master_user_id: bool,
    /// 返信チェーンや引用など第三者本文がモデルコンテキストに含まれる場合 true。
    pub has_third_party_context: bool,
    /// master の明示確認を済ませた保存済み操作を deterministic に実行するときだけ true。
    pub is_confirmed_write_action: bool,
    /// 依頼者のユーザー ID (タイマー通知先など)。
    pub user_id: String,
    /// 依頼者の表示名 (friend name)。
    pub friend_name: Option<String>,
    /// チャット経由なら true。
    pub is_chat: bool,
    /// 依頼元メッセージ ID (返信対象)。
    pub msg_id: String,
    /// 依頼元ノートの visibility (返信継承用)。
    pub visibility: Option<String>,
    /// specified visibility の宛先。
    pub visible_user_ids: Vec<String>,
}

impl CapabilityExecutionContext {
    /// テストや aichat 未実装期間向けの最小コンテキスト。
    pub fn for_user(user_id: impl Into<String>) -> Self {
        Self {
            is_master: false,
            is_verified_master_user_id: false,
            has_third_party_context: false,
            is_confirmed_write_action: false,
            user_id: user_id.into(),
            friend_name: None,
            is_chat: false,
            msg_id: String::new(),
            visibility: None,
            visible_user_ids: Vec::new(),
        }
    }
}

#[async_trait]
pub trait Capability: Send + Sync {
    fn name(&self) -> &'static str;
    fn risk(&self) -> CapabilityRisk;
    /// LLM tool 定義用の JSON Schema。
    fn parameters_schema(&self) -> Value;
    async fn execute(
        &self,
        ctx: &CapabilityExecutionContext,
        args: Value,
    ) -> anyhow::Result<CapabilityResult>;
}

#[derive(Default)]
pub struct CapabilityRegistry {
    capabilities: RwLock<HashMap<String, Arc<dyn Capability>>>,
}

impl CapabilityRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn register(&self, capability: Arc<dyn Capability>) {
        let name = capability.name().to_string();
        self.capabilities.write().await.insert(name, capability);
    }

    pub async fn get(&self, name: &str) -> Option<Arc<dyn Capability>> {
        self.capabilities.read().await.get(name).cloned()
    }

    /// 公開対象の一覧。`allowed_risks` 指定時はその risk のみ。
    pub async fn list(&self, allowed_risks: Option<&[CapabilityRisk]>) -> Vec<Arc<dyn Capability>> {
        self.capabilities
            .read()
            .await
            .values()
            .filter(|c| {
                allowed_risks
                    .map(|risks| risks.contains(&c.risk()))
                    .unwrap_or(true)
            })
            .cloned()
            .collect()
    }
}
