//! engagement.ts の移植。コマンド判定と LLM 前の無視判定。

use super::affinity_store::{normalize_acct, AffinityTier, AffinityUserRef};

pub const CHAT_END_COMMANDS: [&str; 4] = [
    "aichat終了",
    "aichat終わり",
    "aichatやめる",
    "aichat止めて",
];

pub const OPT_OUT_COMMANDS: [&str; 3] = ["aichatオプトアウト", "aichat拒否", "aichatミュート"];
pub const OPT_IN_COMMANDS: [&str; 2] = ["aichatオプトイン", "aichat再開"];

/// ブロック対象ユーザーか (config.aichat.engagement.blockedUsers)
pub fn is_blocked_aichat_user(
    user_id: &str,
    username: &str,
    host: &Option<String>,
    blocked_users: &[String],
) -> bool {
    if blocked_users.is_empty() {
        return false;
    }
    let acct = if username.is_empty() {
        String::new()
    } else {
        normalize_acct(username, host).to_lowercase()
    };
    blocked_users.iter().any(|entry| {
        let normalized = entry.trim().to_lowercase();
        normalized == user_id || normalized == acct
    })
}

/// 先頭メンションを除いたコマンドテキスト。
/// mention 除去ロジックは message 側で済んでいる前提で、
/// ここでは空白除去+小文字化の正規化を提供する (TS normalizedCommandText parity)
pub fn normalized_command_text(text: &str) -> String {
    text.split_whitespace().collect::<String>().to_lowercase()
}

pub fn is_chat_end_command(normalized: &str) -> bool {
    CHAT_END_COMMANDS.contains(&normalized)
}

pub fn is_opt_out_command(normalized: &str) -> bool {
    OPT_OUT_COMMANDS.contains(&normalized)
}

pub fn is_opt_in_command(normalized: &str) -> bool {
    OPT_IN_COMMANDS.contains(&normalized)
}

pub enum EngagementCommand {
    OptOut,
    OptIn,
}

pub fn detect_engagement_command(normalized: &str) -> Option<EngagementCommand> {
    if is_opt_out_command(normalized) {
        return Some(EngagementCommand::OptOut);
    }
    if is_opt_in_command(normalized) {
        return Some(EngagementCommand::OptIn);
    }
    None
}

pub fn engagement_reply(command: &EngagementCommand) -> &'static str {
    match command {
        EngagementCommand::OptOut => {
            "藍チャットからの応答を停止しました。再開する場合は「aichat再開」と送ってください。"
        }
        EngagementCommand::OptIn => "藍チャットからの応答を再開しました。",
    }
}

/// LLM 呼び出し前の無視判定 (TS shouldIgnoreBeforeLlm parity)
pub async fn should_ignore_before_llm(
    user: &AffinityUserRef,
    user_id: &str,
    is_master: bool,
    store: &super::affinity_store::AffinityStore,
    initial_love_seed: Option<f64>,
    blocked_users: &[String],
    affinity_enabled: bool,
) -> bool {
    if is_blocked_aichat_user(
        user_id,
        &user.username,
        &user.host,
        blocked_users,
    ) {
        return true;
    }
    let entry = store.get_entry(user, is_master, initial_love_seed).await;
    if entry.opted_out == Some(true) {
        return true;
    }
    if is_master {
        return false;
    }
    if !affinity_enabled {
        return false;
    }
    store.get_tier(entry.score, false) == AffinityTier::Ignore
}
