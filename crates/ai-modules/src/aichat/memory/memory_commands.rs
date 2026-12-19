//! memory/memory-commands.ts の移植。
//! ユーザーの記憶確認/忘却/再開コマンド。reply は呼び出し側依存なので
//! 判定とテキスト生成だけここで行い、実際の投稿は index 側で行う。

use super::memory_store::AichatMemoryStore;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryCommand {
    Check,
    ForgetRequest,
    ForgetConfirm,
    Resume,
}

fn matches_any(normalized: &str, commands: &[&str]) -> bool {
    commands.contains(&normalized)
}

/// コマンドの判定 (TS normalizedCommandText は空白除去+小文字化済み前提)
pub fn detect_memory_command(normalized: &str) -> Option<MemoryCommand> {
    if matches_any(
        normalized,
        &["aichat記憶確認", "aichat記憶を確認", "aichatmemorycheck"],
    ) {
        return Some(MemoryCommand::Check);
    }
    if matches_any(
        normalized,
        &[
            "aichat記憶忘れて",
            "aichat記憶を忘れて",
            "aichatmemoryforget",
        ],
    ) {
        return Some(MemoryCommand::ForgetRequest);
    }
    if matches_any(
        normalized,
        &[
            "aichat記憶を本当に忘れて",
            "aichat記憶削除実行",
            "aichatmemoryforgetconfirm",
        ],
    ) {
        return Some(MemoryCommand::ForgetConfirm);
    }
    if matches_any(
        normalized,
        &["aichat記憶再開", "aichat記憶を再開", "aichatmemoryresume"],
    ) {
        return Some(MemoryCommand::Resume);
    }
    None
}

/// active なユーザー記憶の件数 (TS parity)
pub async fn count_active_user_entries(store: &AichatMemoryStore, user_id: &str) -> usize {
    let now = chrono::Utc::now().timestamp_millis();
    let Ok(file) = store.load().await else {
        return 0;
    };
    file.entries
        .iter()
        .filter(|entry| {
            entry.user_id.as_deref() == Some(user_id)
                && entry.status == "active"
                && entry.superseded_by.is_none()
                && entry.expires_at.map(|e| e > now).unwrap_or(true)
        })
        .count()
}

/// コマンドに対する返信テキストと実行すべき処理を返す。
/// TS parity — opt-out 操作は呼び出し側が実行する
pub enum MemoryCommandAction {
    Reply(String),
    /// opt-out 解除 + 返信
    ResumeAndReply(String),
    /// opt-out 設定 + アーカイブ + 返信 (affinity clear は呼び出し側)
    ForgetAndReply,
}

pub async fn handle_memory_command(
    store: &AichatMemoryStore,
    user_id: &str,
    command: &MemoryCommand,
) -> MemoryCommandAction {
    match command {
        MemoryCommand::Check => {
            let count = count_active_user_entries(store, user_id).await;
            MemoryCommandAction::Reply(format!(
                "現在保持しているあなたに関する記憶は {count} 件です。忘れる場合は「aichat記憶忘れて」と送ってください。"
            ))
        }
        MemoryCommand::ForgetRequest => {
            let count = count_active_user_entries(store, user_id).await;
            MemoryCommandAction::Reply(if count == 0 {
                "あなたに関する記憶は現在ありません。".to_string()
            } else {
                format!("あなたに関する記憶 {count} 件をアーカイブし、今後の保存・参照も停止します。実行する場合は「aichat記憶を本当に忘れて」と送ってください。")
            })
        }
        MemoryCommand::Resume => {
            store.set_memory_opt_out(user_id, false).await;
            MemoryCommandAction::ResumeAndReply(
                "あなたに関する記憶の保存・参照を再開しました。".to_string(),
            )
        }
        MemoryCommand::ForgetConfirm => MemoryCommandAction::ForgetAndReply,
    }
}

/// ForgetConfirm 実行後の返信テキスト (アーカイブ件数依存)
pub fn forget_confirm_reply(archived: usize) -> String {
    if archived == 0 {
        "あなたに関する記憶は現在ありません。今後の記憶保存・参照は停止しました。".to_string()
    } else {
        format!("あなたに関する記憶 {archived} 件をアーカイブし、今後の記憶保存・参照を停止しました。再開する場合は「aichat記憶再開」と送ってください。")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_detection() {
        assert_eq!(
            detect_memory_command("aichat記憶確認"),
            Some(MemoryCommand::Check)
        );
        assert_eq!(
            detect_memory_command("aichat記憶を本当に忘れて"),
            Some(MemoryCommand::ForgetConfirm)
        );
        assert_eq!(detect_memory_command("hello"), None);
    }
}
