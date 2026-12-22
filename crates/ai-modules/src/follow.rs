//! follow モジュール。TS 版 `src/modules/follow/index.ts` の移植。
//! フォロバ自動化・master 強制フォローコマンド・非フォロワー整理。

use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

static AUTONOMOUS_FOLLOW_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn autonomous_follow_lock() -> std::sync::MutexGuard<'static, ()> {
    AUTONOMOUS_FOLLOW_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub struct FollowModule;

impl FollowModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    fn autonomous_follows_path(memory_dir: &str) -> PathBuf {
        PathBuf::from(memory_dir).join("aichat-autonomous-follows.json")
    }

    fn load_autonomous_follows_from(memory_dir: &str) -> HashSet<String> {
        let path = Self::autonomous_follows_path(memory_dir);
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .map_or_default(|ids| ids.into_iter().collect())
    }

    fn save_autonomous_follows_to(memory_dir: &str, ids: &HashSet<String>) -> bool {
        let path = Self::autonomous_follows_path(memory_dir);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && std::fs::create_dir_all(parent).is_err() {
                return false;
            }
        }
        let mut sorted: Vec<&String> = ids.iter().collect();
        sorted.sort();
        let Ok(body) = serde_json::to_string(&sorted) else {
            return false;
        };
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, body).is_err() {
            return false;
        }
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return false;
        }
        true
    }

    /// 自律フォロー由来のユーザーを記録し、非フォロワー整理の対象から外す。
    pub(crate) fn record_autonomous_follow(ctx: &ModuleContext, user_id: &str) {
        let _guard = autonomous_follow_lock();
        let memory_dir = &ctx.runtime.config.bot.memory_dir;
        let mut ids = Self::load_autonomous_follows_from(memory_dir);
        if ids.insert(user_id.to_string()) {
            Self::save_autonomous_follows_to(memory_dir, &ids);
        }
    }

    pub(crate) fn forget_autonomous_follow(ctx: &ModuleContext, user_id: &str) {
        let _guard = autonomous_follow_lock();
        let memory_dir = &ctx.runtime.config.bot.memory_dir;
        let mut ids = Self::load_autonomous_follows_from(memory_dir);
        if ids.remove(user_id) {
            Self::save_autonomous_follows_to(memory_dir, &ids);
        }
    }

    fn serif(ctx: &ModuleContext, key: &str, vars: &[(&str, &str)]) -> String {
        ctx.runtime.serifs.get(&format!("follow.{key}"), vars)
    }

    /// TS 版 relationship.isMaster。masterUserId 優先、なければ username 照合。
    fn is_master(ctx: &ModuleContext, msg: &Message) -> bool {
        if msg.host.is_some() {
            return false;
        }
        if let Some(id) = ctx
            .runtime
            .config
            .bot
            .master_user_id
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            return msg.user_id == id;
        }
        match &ctx.runtime.config.bot.master {
            Some(master) => &msg.username == master,
            None => false,
        }
    }

    /// TS 版 relationship.isVerifiedMasterUserId (厳密 id 照合のみ)
    fn is_verified_master_user_id(ctx: &ModuleContext, msg: &Message) -> bool {
        if msg.host.is_some() {
            return false;
        }
        match ctx
            .runtime
            .config
            .bot
            .master_user_id
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            Some(id) => msg.user_id == id,
            None => false,
        }
    }

    /// メンションから対象ユーザーを抽出 (bot 自身は除外)。TS 版 extractTargetMentions。
    fn extract_target_mentions(ctx: &ModuleContext, text: &str) -> Vec<(String, Option<String>)> {
        let bot_username = ctx.runtime.bot_username.clone().unwrap_or_default();
        let local_host = ctx
            .runtime
            .config
            .server
            .host
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .split('/')
            .next()
            .unwrap_or("")
            .to_lowercase();

        let mut out = Vec::new();
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == '@' {
                let mut j = i + 1;
                let mut username = String::new();
                while j < chars.len()
                    && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '-'))
                {
                    username.push(chars[j]);
                    j += 1;
                }
                let mut host = None;
                if j < chars.len() && chars[j] == '@' {
                    let mut k = j + 1;
                    let mut h = String::new();
                    while k < chars.len()
                        && (chars[k].is_ascii_alphanumeric() || matches!(chars[k], '.' | '-'))
                    {
                        h.push(chars[k]);
                        k += 1;
                    }
                    if !h.is_empty() {
                        host = Some(h);
                        j = k;
                    }
                }
                if !username.is_empty() {
                    let is_ai = username == bot_username
                        && (host.is_none()
                            || host.as_deref().map(str::to_lowercase) == Some(local_host.clone()));
                    if !is_ai {
                        out.push((username, host));
                    }
                }
                i = j;
                continue;
            }
            i += 1;
        }
        out
    }

    fn format_user_display(username: &str, host: &Option<String>) -> String {
        match host {
            Some(h) => format!("@{username}@{h}"),
            None => format!("@{username}"),
        }
    }

    async fn lookup_user(
        ctx: &ModuleContext,
        username: &str,
        host: &Option<String>,
    ) -> Option<serde_json::Value> {
        let mut params = serde_json::json!({ "username": username });
        if let Some(h) = host {
            params["host"] = serde_json::json!(h);
        }
        ctx.runtime
            .api
            .api::<serde_json::Value>("users/show", &params, true)
            .await
            .ok()
    }

    async fn following_create(ctx: &ModuleContext, user_id: &str) -> bool {
        ctx.runtime
            .api
            .api::<serde_json::Value>(
                "following/create",
                &serde_json::json!({ "userId": user_id }),
                false,
            )
            .await
            .is_ok()
    }

    async fn following_delete(ctx: &ModuleContext, user_id: &str) -> bool {
        let ok = ctx
            .runtime
            .api
            .api::<serde_json::Value>(
                "following/delete",
                &serde_json::json!({ "userId": user_id }),
                false,
            )
            .await
            .is_ok();
        if ok {
            Self::forget_autonomous_follow(ctx, user_id);
        }
        ok
    }

    /// users/following / users/followers の全件ページネーション (TS 版 fetchAllUsers)
    async fn fetch_all_users(ctx: &ModuleContext, endpoint: &str) -> Vec<serde_json::Value> {
        let self_id = ctx.runtime.self_user_id.clone().unwrap_or_default();
        let key = if endpoint == "users/following" {
            "followee"
        } else {
            "follower"
        };
        let mut all = Vec::new();
        let mut until_id: Option<String> = None;
        loop {
            let mut params = serde_json::json!({
                "userId": self_id,
                "limit": 100,
            });
            if let Some(u) = &until_id {
                params["untilId"] = serde_json::json!(u);
            }
            let items = match ctx
                .runtime
                .api
                .api::<Vec<serde_json::Value>>(endpoint, &params, true)
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(error = %e, "follow: fetch users failed");
                    break;
                }
            };
            if items.is_empty() {
                break;
            }
            let count = items.len();
            for item in &items {
                if let Some(user) = item.get(key).filter(|u| u.get("id").is_some()) {
                    all.push(user.clone());
                }
            }
            if count < 100 {
                break;
            }
            until_id = items
                .last()
                .and_then(|i| i.get("id"))
                .and_then(|v| v.as_str())
                .map(std::string::ToString::to_string);
            if until_id.is_none() {
                break;
            }
        }
        all
    }

    /// 3 時間毎の非フォロワー整理 (TS 版 unfollowNonFollowers)
    async fn unfollow_non_followers(ctx: &ModuleContext) {
        tracing::info!("unfollowing non-followers...");
        let following = Self::fetch_all_users(ctx, "users/following").await;
        let followers = Self::fetch_all_users(ctx, "users/followers").await;
        let follower_ids: std::collections::HashSet<String> = followers
            .iter()
            .filter_map(|u| {
                u.get("id")
                    .and_then(|v| v.as_str())
                    .map(std::string::ToString::to_string)
            })
            .collect();
        let autonomous_ids = Self::load_autonomous_follows_from(&ctx.runtime.config.bot.memory_dir);

        let to_unfollow: Vec<&serde_json::Value> = following
            .iter()
            .filter(|u| {
                let id = u.get("id").and_then(|v| v.as_str()).unwrap_or_default();
                !follower_ids.contains(id) && !autonomous_ids.contains(id)
            })
            .collect();

        if to_unfollow.is_empty() {
            tracing::info!("no users to unfollow");
            return;
        }
        tracing::info!("unfollowing {} users", to_unfollow.len());
        for user in to_unfollow {
            if let Some(id) = user.get("id").and_then(|v| v.as_str()) {
                let _ = Self::following_delete(ctx, id).await;
            }
        }
        tracing::info!("unfollowing process finished");
    }

    /// ホストが許可/除外パターンに合致するか (TS 版 isHostAllowed/isHostExcluded 共通)
    fn host_matches(host: &str, patterns: &[String]) -> bool {
        for pat in patterns {
            if let Some(domain) = pat.strip_prefix('*') {
                if host.ends_with(domain) {
                    return true;
                }
            } else if host == pat {
                return true;
            }
        }
        false
    }

    /// TS 版 shouldFollowUser
    pub(crate) fn should_follow_user(host: &str, allowed: &[String], excluded: &[String]) -> bool {
        if !allowed.is_empty() {
            return Self::host_matches(host, allowed);
        }
        !Self::host_matches(host, excluded)
    }
}

#[async_trait]
impl Module for FollowModule {
    fn name(&self) -> &'static str {
        "follow"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        // 3 時間毎に非フォロワー整理。immediate 相当として起動直後にも回す
        let first_ctx = ctx.clone();
        ctx.spawn(async move {
            FollowModule::unfollow_non_followers(&first_ctx).await;
        });
        ctx.every(
            std::time::Duration::from_hours(3),
            move |task_ctx| async move {
                FollowModule::unfollow_non_followers(&task_ctx).await;
            },
        );
        Ok(InstallOutcome::Active)
    }

    async fn on_mention(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        let allowed_hosts = ctx.runtime.config.follow.allowed_hosts.clone();
        let exclude_instances = ctx.runtime.config.follow.exclude_instances.clone();

        // master 用コマンド処理
        if Self::is_master(ctx, msg) {
            if let Some(text) = &msg.text {
                let lower = text.to_lowercase();
                let is_follow = lower.contains("follow") && !lower.contains("unfollow");
                let is_unfollow = lower.contains("unfollow");
                if is_follow || is_unfollow {
                    let mentions = Self::extract_target_mentions(ctx, text);
                    if let Some((username, host)) = mentions.into_iter().next() {
                        let display = Self::format_user_display(&username, &host);
                        let Some(target) = Self::lookup_user(ctx, &username, &host).await else {
                            let text =
                                Self::serif(ctx, "error.userNotFound", &[("user", &display)]);
                            crate::util::reply_note(ctx, msg, text, None).await?;
                            return Ok(MentionResult::handled_with_reaction("like"));
                        };
                        let target_id = target
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string();
                        let success = if is_follow {
                            Self::following_create(ctx, &target_id).await
                        } else {
                            Self::following_delete(ctx, &target_id).await
                        };
                        let text = if success {
                            let key = if is_follow {
                                "success.follow"
                            } else {
                                "success.unfollow"
                            };
                            Self::serif(ctx, key, &[("user", &display)])
                        } else {
                            let action = if is_follow {
                                "フォロー"
                            } else {
                                "フォロー解除"
                            };
                            Self::serif(
                                ctx,
                                "error.apiFailed",
                                &[("user", &display), ("action", action)],
                            )
                        };
                        crate::util::reply_note(ctx, msg, text, None).await?;
                        return Ok(MentionResult::handled_with_reaction("like"));
                    }
                }
            }
        }

        // 一般ユーザー向けフォロー処理
        let Some(text) = &msg.text else {
            return Ok(MentionResult::Pass);
        };
        if !(text.contains("フォロー") || text.contains("フォロバ") || text.contains("follow me"))
        {
            return Ok(MentionResult::Pass);
        }

        // orchestrator 有効時は対象 mention を含む場合など fallback へ委ねる。
        // 現在のポートでは orchestrator は常に無効 (is_orchestrator_enabled 参照) のため
        // この分岐は dead code だが、TS 版の構造を保持する
        #[allow(clippy::overly_complex_bool_expr)]
        let defer_to_orchestrator = false
            && (!Self::extract_target_mentions(ctx, text).is_empty()
                || (Self::is_verified_master_user_id(ctx, msg)
                    && (msg.reply_id.is_some() || msg.quote_id.is_some())));
        if defer_to_orchestrator {
            return Ok(MentionResult::Pass);
        }

        // ユーザー詳細を取得
        let detailed = match ctx
            .runtime
            .api
            .api::<serde_json::Value>(
                "users/show",
                &serde_json::json!({ "userId": msg.user_id }),
                true,
            )
            .await
        {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "follow: failed to fetch user details");
                return Ok(MentionResult::Pass);
            }
        };

        let is_following = detailed
            .get("isFollowing")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let host = detailed
            .get("host")
            .and_then(|v| v.as_str())
            .map(std::string::ToString::to_string);

        let love = match ai_core::Friend::load(&ctx.runtime.store, &msg.user_id).await {
            Ok(Some(f)) => f.love(),
            _ => 0,
        };

        if !is_following {
            let followable = host.is_none()
                || host.as_deref() == Some("")
                || Self::should_follow_user(
                    host.as_deref().unwrap_or(""),
                    &allowed_hosts,
                    &exclude_instances,
                );
            if followable {
                if Self::following_create(ctx, &msg.user_id).await {
                    return Ok(if love >= 0 {
                        MentionResult::handled_with_reaction("like")
                    } else {
                        MentionResult::handled()
                    });
                }
                return Ok(MentionResult::Pass);
            }
            // インスタンスポリシーで拒否
            crate::util::reply_note(
                ctx,
                msg,
                Self::serif(ctx, "error.permissionDenied", &[]),
                None,
            )
            .await?;
            return Ok(if love >= 0 {
                MentionResult::handled_with_reaction("hmm")
            } else {
                MentionResult::handled()
            });
        }

        Ok(MentionResult::Pass)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "ai-rs-follow-origin-{}-{label}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn autonomous_follow_origin_roundtrips() {
        let dir = TempDir::new("origin");
        let memory_dir = dir.path.to_string_lossy().to_string();
        let mut ids = FollowModule::load_autonomous_follows_from(&memory_dir);
        assert_eq!(ids.len(), 0);
        ids.insert("u2".to_string());
        ids.insert("u1".to_string());
        assert!(FollowModule::save_autonomous_follows_to(&memory_dir, &ids));
        let loaded = FollowModule::load_autonomous_follows_from(&memory_dir);
        assert_eq!(loaded.len(), 2);
        assert!(loaded.contains("u1"));
        assert!(loaded.contains("u2"));
    }
}
