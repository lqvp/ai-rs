//! update-checker モジュール。TS 版 `src/modules/update-checker/index.ts` の移植。
//! GitHub の最新リリースを定期的に確認し、新バージョンを master に投稿で知らせる。

use ai_core::{InstallOutcome, Module, ModuleContext};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub struct UpdateCheckerModule;

impl UpdateCheckerModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

/// TS 版 `utils/version.ts` の移植。数値セグメントごとに比較し接尾辞は無視する。
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    fn parse(version: &str) -> Vec<i64> {
        version
            .trim_start_matches(['v', 'V'])
            .split(['.', '+', '-'])
            .filter_map(|part| part.parse::<i64>().ok())
            .collect()
    }
    let a = parse(candidate);
    let b = parse(current);
    let len = a.len().max(b.len());
    for i in 0..len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x > y {
            return true;
        }
        if x < y {
            return false;
        }
    }
    false
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct UpdateCheckerData {
    #[serde(default)]
    notified_release: Option<String>,
}

async fn check(ctx: &ModuleContext) -> anyhow::Result<()> {
    let Some(repo) = ctx.runtime.config.update_checker.repository.clone() else {
        tracing::info!("update-checker: repository is not configured");
        return Ok(());
    };

    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let client = ai_misskey::bundled_roots_client_builder()
        .user_agent("ai-update-checker (misskey bot version check)")
        .timeout(std::time::Duration::from_secs(10))
        .build()?;
    let release = match client.get(&url).send().await {
        Ok(res) => match res.json::<GitHubRelease>().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "update-checker: failed to parse release info");
                return Ok(());
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, "update-checker: failed to fetch release info");
            return Ok(());
        }
    };

    let latest = release.tag_name.trim_start_matches('v').to_string();
    let current = env!("CARGO_PKG_VERSION").to_string();
    tracing::info!(latest = %latest, current = %current, "update-checker: checked");

    if !is_newer_version(&latest, &current) {
        return Ok(());
    }

    let release_key = format!("{}@{}", repo.to_lowercase(), latest);
    let data: UpdateCheckerData = ctx.get_data().await?.unwrap_or_default();
    if data.notified_release.as_deref() == Some(release_key.as_str()) {
        tracing::info!("update-checker: already notified for {release_key}");
        return Ok(());
    }

    let master = ctx.runtime.config.bot.master.clone();
    if let Some(master) = master {
        let text = format!(
            "@{master} 新しいバージョン **{latest}** がリリースされました！🎉\n[リリースノート]({})\n\n現在のバージョンは {current} です。",
            release.html_url
        );
        ctx.runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(text),
                visibility: Some("home".to_string()),
                ..Default::default()
            })
            .await?;
        ctx.set_data(&UpdateCheckerData {
            notified_release: Some(release_key),
        })
        .await?;
    }
    Ok(())
}

fn schedule_next(ctx: &ModuleContext, delay: std::time::Duration) {
    ctx.later(delay, move |task_ctx| async move {
        if let Err(e) = check(&task_ctx).await {
            tracing::warn!(error = %e, "update-checker: check failed");
        }
        let interval_mins = task_ctx
            .runtime
            .config
            .update_checker
            .interval_minutes
            .unwrap_or(60.0);
        // 小数を許容しつつ、非有限値や非正数・過小値は丸めて最低 1 秒とする
        let secs = if interval_mins.is_finite() && interval_mins > 0.0 {
            (interval_mins * 60.0).round().max(1.0) as u64
        } else {
            3600
        };
        schedule_next(&task_ctx, std::time::Duration::from_secs(secs));
    });
}

#[async_trait]
impl Module for UpdateCheckerModule {
    fn name(&self) -> &'static str {
        "update-checker"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        if !ctx.runtime.config.update_checker.enabled {
            return Ok(InstallOutcome::Disabled);
        }
        tracing::info!("update-checker is enabled");
        // 更新確認は再起動後に失われても問題ないため、永続タイマーではなく
        // プロセス内タイマーを使う (TS 版と同じ意図)。
        schedule_next(ctx, std::time::Duration::from_secs(60));
        Ok(InstallOutcome::Active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare() {
        assert!(is_newer_version("3.10.0", "3.9.0"));
        assert!(!is_newer_version("3.9.0", "3.10.0"));
        assert!(!is_newer_version("3.9.0", "3.9.0"));
        assert!(is_newer_version("v3.10.0", "3.9.0"));
        assert!(is_newer_version("3.2.5-lqvp", "3.2.4"));
        assert!(!is_newer_version("3.2.5-lqvp", "3.2.5"));
        assert!(is_newer_version("4.0", "3.9.9"));
    }
}
