//! Module trait とランタイム型。設計書 §3.3。
//!
//! - 実行時フックはすべて `&self` (&mut self による並列性破綻の回避)
//! - 可変状態はモジュール内部で `Arc<State>` + RwLock/DashMap/mpsc に持つ
//! - install 内で登録したタスクはモジュール単位の子 CancellationToken に紐付き、
//!   dispose 時に自動停止する

use async_trait::async_trait;
use serde_json::Value;

/// モジュールのインストール結果。TS 版の `false` は Disabled で表現。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallOutcome {
    Active,
    Disabled,
}

/// メンションフックの戻り値。TS 版の `boolean | HandlerResult` を enum 化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MentionResult {
    /// このモジュールが処理した。後続モジュールは呼ばない。
    Handled {
        reaction: Option<String>,
        immediate: bool,
    },
    /// 処理しなかった。次のモジュールへ。
    Pass,
}

impl MentionResult {
    pub fn handled() -> Self {
        MentionResult::Handled {
            reaction: None,
            immediate: false,
        }
    }

    pub fn handled_with_reaction(reaction: impl Into<String>) -> Self {
        MentionResult::Handled {
            reaction: Some(reaction.into()),
            immediate: false,
        }
    }
}

/// コンテキスト返信フックの戻り値。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextResult {
    Handled { reaction: Option<String> },
    Pass,
}

impl ContextResult {
    pub fn handled() -> Self {
        ContextResult::Handled { reaction: None }
    }

    pub fn handled_with_reaction(reaction: impl Into<String>) -> Self {
        ContextResult::Handled {
            reaction: Some(reaction.into()),
        }
    }
}

/// メンション/返信の正規化モデル。
#[derive(Debug, Clone)]
pub struct Message {
    pub id: String,
    pub user_id: String,
    pub username: String,
    pub host: Option<String>,
    /// Misskey ユーザーの誕生日 (YYYY-MM-DD)。friend 作成時の初期値に使う。
    pub birthday: Option<String>,
    pub text: Option<String>,
    pub is_chat: bool,
    pub reply_id: Option<String>,
    /// 引用先ノート id (TS 版 quoteId 相当)。引用 renote の場合に入る。
    pub quote_id: Option<String>,
    pub visibility: Option<String>,
    /// specified visibility の宛先 (返信継承用)。TS 版 note.visibleUserIds 相当。
    pub visible_user_ids: Vec<String>,
    /// メンション本文からメンション記法を除いたテキスト (TS 版の text 相当の加工は呼び出し側で)
    pub raw: Value,
}

impl Message {
    /// 投稿者の acct 表現 (`user` or `user@host`)。
    pub fn acct(&self) -> String {
        match &self.host {
            Some(host) => format!("{}@{}", self.username, host),
            None => self.username.clone(),
        }
    }
}

#[async_trait]
pub trait Module: Send + Sync {
    fn name(&self) -> &'static str;

    /// 起動時の初期化。非メンションイベントはここで ctx 経由で登録する。
    async fn install(&self, ctx: &crate::context::ModuleContext) -> anyhow::Result<InstallOutcome>;

    async fn on_mention(
        &self,
        _ctx: &crate::context::ModuleContext,
        _msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        Ok(MentionResult::Pass)
    }

    async fn on_fallback_mention(
        &self,
        _ctx: &crate::context::ModuleContext,
        _msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        Ok(MentionResult::Pass)
    }

    async fn on_context_reply(
        &self,
        _ctx: &crate::context::ModuleContext,
        _key: Option<&str>,
        _msg: &Message,
        _data: Option<&Value>,
    ) -> anyhow::Result<ContextResult> {
        Ok(ContextResult::Pass)
    }

    async fn on_timeout(
        &self,
        _ctx: &crate::context::ModuleContext,
        _data: Option<&Value>,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    async fn dispose(&self) -> anyhow::Result<()> {
        Ok(())
    }
}
