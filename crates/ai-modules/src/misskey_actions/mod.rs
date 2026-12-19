//! misskey-actions モジュール (index.ts の移植)。
//! フォロー/ノート作成/リアクション等の破壊的 capability を
//! master 確認フロー付きで公開する。

pub mod pending_confirmations;

use ai_core::{InstallOutcome, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::Arc;

const MODULE_KEY: &str = "misskey-actions";

pub struct MisskeyActionsModule;

impl MisskeyActionsModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

/// ノートIDの正規化 — /notes/xxx URL形式も受け付ける (TS optionalNoteId parity)
pub fn optional_note_id(value: Option<&serde_json::Value>) -> Option<String> {
    let raw = value?.as_str()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // /notes/<id> 形式のURL
    if let Some(caps) = regex::Regex::new(r"/notes/([a-zA-Z0-9]+)")
        .unwrap()
        .captures(trimmed)
    {
        return Some(caps[1].to_string());
    }
    // プレーンなID (英数字)
    if regex::Regex::new(r"^[a-zA-Z0-9]+$")
        .unwrap()
        .is_match(trimmed)
    {
        return Some(trimmed.to_string());
    }
    None
}

pub enum UserTarget {
    Id(String),
    Name {
        username: String,
        host: Option<String>,
    },
}

/// ユーザーターゲットの正規化 (TS normalizeUserTarget parity)
pub fn normalize_user_target(
    args: &serde_json::Map<String, serde_json::Value>,
) -> Result<UserTarget, String> {
    if let Some(id) = args.get("userId").and_then(|v| v.as_str()) {
        if !id.trim().is_empty() {
            return Ok(UserTarget::Id(id.trim().to_string()));
        }
    }
    if let Some(username) = args.get("username").and_then(|v| v.as_str()) {
        if !username.trim().is_empty() {
            let host = args
                .get("host")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            return Ok(UserTarget::Name {
                username: username.trim().to_string(),
                host,
            });
        }
    }
    Err("userId または username を指定してください。".to_string())
}

/// ユーザーの表示用フォーマット (TS formatTargetUser parity)
pub fn format_target_user(username: &str, host: Option<&str>, name: Option<&str>) -> String {
    let acct = match host {
        Some(h) => format!("{username}@{h}"),
        None => username.to_string(),
    };
    match name {
        Some(n) if !n.trim().is_empty() => format!("{}（@{}）", n.trim(), acct),
        _ => format!("@{acct}"),
    }
}

#[async_trait]
impl Module for MisskeyActionsModule {
    fn name(&self) -> &'static str {
        MODULE_KEY
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        let enabled = ctx
            .runtime
            .config
            .aichat
            .as_ref()
            .and_then(|a| a.get("orchestrator"))
            .and_then(|o| o.get("enabled"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !enabled {
            tracing::info!("misskey-actions: orchestrator無効のため待機 (capability登録のみ)");
        }
        // capability 登録はランタイム側の ModuleCapabilityRegistry と統合時に行う
        Ok(InstallOutcome::Active)
    }
}
