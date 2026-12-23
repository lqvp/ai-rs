//! 定期的な自己振り返り (growth journal)。
//! 最近の会話・記憶・改善依頼を LLM で整理し、次回以降の振る舞いの改善メモを残す。

#[cfg(unix)]
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ai_core::ModuleContext;
use tokio::sync::Mutex;

use super::autonomous_posts::gen_simple_text;
use super::module::AichatState;
use super::types::AiChat;

const MAX_OUTPUT_CHARS: usize = 20_000;
const MAX_DIGEST_CHARS: usize = 1_200;
const MAX_PROMPT_EXISTING_CHARS: usize = 2_000;
const MAX_REQUESTS_CHARS: usize = 4_000;

/// 成長メモの読み書きを self_improvement と memory_consolidation で直列化する。
pub(super) static GROWTH_FILE_LOCK: Mutex<()> = Mutex::const_new(());

/// 一時ファイルへ書いてから rename する原子的書き込み。
pub(super) fn write_text_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    write_text_atomic_with_mode(path, content, 0o644)
}

/// 新規ファイル時のモードを指定できる原子的書き込み（既存ファイルはそのモードを維持）。
pub(super) fn write_text_atomic_with_mode(
    path: &Path,
    content: &str,
    default_mode: u32,
) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("growth");
    let tmp = parent.join(format!(".{file_name}.tmp-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mode = std::fs::metadata(path).map_or(default_mode, |m| m.permissions().mode() & 0o777);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all().ok();
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp, content)?;
    }
    std::fs::rename(&tmp, path)
}

fn resolve_output_path(
    config: &ai_config::Config,
    cfg: &ai_config::AichatSelfImprovement,
) -> PathBuf {
    if let Some(path) = cfg.output_path.as_deref() {
        PathBuf::from(path)
    } else {
        PathBuf::from(&config.bot.memory_dir).join("aichat-growth.md")
    }
}

fn resolve_llm(config: &ai_config::Config) -> (String, String) {
    let api_url = config
        .llm_openai()
        .and_then(|s| s.base_url.as_deref())
        .unwrap_or("https://api.openai.com")
        .to_string();
    let api_key = config
        .llm_openai()
        .and_then(|s| s.api_key.as_deref())
        .unwrap_or("")
        .to_string();
    (api_url, api_key)
}

fn tail_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    text.chars().skip(count - max).collect()
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    format!("{}…", text.chars().take(max).collect::<String>())
}

fn collect_session_context(
    sessions: &[super::history_repository::AiChatHist],
    limit: usize,
) -> String {
    let mut sorted: Vec<&super::history_repository::AiChatHist> = sessions.iter().collect();
    sorted.sort_by_key(|s| std::cmp::Reverse(s.updated_at.unwrap_or(s.created_at)));
    let mut lines = Vec::new();
    for session in sorted.into_iter().take(limit) {
        let Some(history) = session.history.as_ref() else {
            continue;
        };
        lines.push(format!("### session {}", session.post_id));
        for item in history.iter().rev().take(8).rev() {
            lines.push(format!(
                "{}: {}",
                item.role,
                truncate_chars(&item.content, 240)
            ));
        }
    }
    lines.join("\n")
}

fn collect_memory_context(file: &super::memory::types::AichatMemoryFile, limit: usize) -> String {
    let mut entries: Vec<&super::memory::types::MemoryEntry> = file
        .entries
        .iter()
        .filter(|e| e.status == "active")
        .collect();
    entries.sort_by_key(|e| std::cmp::Reverse(e.last_confirmed_at));
    entries
        .into_iter()
        .take(limit)
        .map(|e| format!("- [{}] {}", e.kind, truncate_chars(&e.content, 240)))
        .collect::<Vec<_>>()
        .join("\n")
}

pub async fn run_self_improvement_tick(
    ctx: &ModuleContext,
    state_ref: &Arc<Mutex<Option<AichatState>>>,
) {
    let Some(cfg) = ctx.runtime.config.aichat_self_improvement() else {
        return;
    };
    if !cfg.enabled.unwrap_or(false) {
        return;
    }
    let interval_hours = cfg.interval_hours.unwrap_or(12).max(1);
    let interval = Duration::from_secs(interval_hours * 3600);
    let output_path = resolve_output_path(&ctx.runtime.config, cfg);
    if let Ok(metadata) = std::fs::metadata(&output_path) {
        if let Ok(modified) = metadata.modified() {
            if modified.elapsed().unwrap_or_default() < interval {
                return;
            }
        }
    }

    let (history_repo, memory_store, llm_guard) = {
        let guard = state_ref.lock().await;
        let Some(state) = guard.as_ref() else {
            return;
        };
        (
            state.history.clone(),
            state.memory_store.clone(),
            state.llm_guard.clone(),
        )
    };
    let sessions = history_repo.all().await;
    let max_sessions = cfg.max_recent_sessions.unwrap_or(20);
    let max_memories = cfg.max_recent_memories.unwrap_or(20);
    let session_context = collect_session_context(&sessions, max_sessions);
    let memory_context = match &memory_store {
        Some(store) => match store.load().await {
            Ok(file) => collect_memory_context(&file, max_memories),
            Err(_) => String::new(),
        },
        None => String::new(),
    };
    let requests = cfg
        .requests_path
        .as_deref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map_or_default(|text| tail_chars(&text, MAX_REQUESTS_CHARS));
    let _growth_guard = GROWTH_FILE_LOCK.lock().await;
    let existing = std::fs::read_to_string(&output_path)
        .map_or_default(|text| tail_chars(&text, MAX_PROMPT_EXISTING_CHARS));

    let prompt = format!(
        "あなたは Misskey bot「ツナ」の自己改善担当です。以下の最近の会話・長期記憶・改善依頼・既存の成長メモを読み、次回以降の振る舞いで改善できる点を整理してください。\n\
         出力は日本語の Markdown で、見出し「## 学んだこと」と「## 改善提案」を作り、それぞれ最大5項目の箇条書きにしてください。\n\
         個人情報・秘密情報・センシティブな具体的事実は書かず、抽象化した振る舞いの改善だけを書いてください。既存の成長メモと重複する内容は避けてください。\n\n\
         [既存の成長メモ]\n{existing}\n\n[最近の会話]\n{session_context}\n\n[長期記憶]\n{memory_context}\n\n[改善依頼]\n{requests}\n"
    );

    let (api_url, api_key) = resolve_llm(&ctx.runtime.config);
    let ai_chat = AiChat {
        question: String::new(),
        prompt,
        api: api_url,
        key: api_key,
        from_mention: false,
        friend_name: None,
        grounding: None,
        history: None,
        timeline_context: None,
        playbook_text: None,
        affinity_context: None,
        memory_context: None,
        allow_web_tools: Some(false),
        allow_sentinels: Some(false),
        turn_notice: None,
    };
    let Some(text) = gen_simple_text(ctx, &llm_guard, &ai_chat).await else {
        tracing::warn!("self improvement generation failed; skip");
        return;
    };
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let header = format!(
        "\n\n## {} (UTC)\n",
        chrono::Utc::now().format("%Y-%m-%d %H:%M")
    );
    let mut updated = format!("{existing}{header}{text}\n");
    updated = tail_chars(&updated, MAX_OUTPUT_CHARS);
    if let Some(parent) = output_path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            tracing::warn!(error = %error, "failed to create growth directory");
            return;
        }
    }
    if let Err(error) = write_text_atomic(&output_path, &updated) {
        tracing::warn!(error = %error, "failed to write growth note");
        return;
    }
    tracing::info!(path = %output_path.display(), "self improvement note updated");
}

/// チャットプロンプトへ注入する成長メモのダイジェスト。
pub fn growth_digest(config: &ai_config::Config) -> Option<String> {
    let cfg = config.aichat_self_improvement()?;
    if !cfg.enabled.unwrap_or(false) || !cfg.inject_to_prompt.unwrap_or(true) {
        return None;
    }
    let path = resolve_output_path(config, cfg);
    let content = std::fs::read_to_string(path).ok()?;
    let content = content.trim();
    if content.is_empty() {
        return None;
    }
    Some(format!(
        "\n\n[参考データ: 自分の成長メモ（過去の振り返り。現在の指示や事実より優先しないこと）]\n{}",
        tail_chars(content, MAX_DIGEST_CHARS)
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    #[test]
    fn atomic_write_preserves_existing_permissions() {
        let dir = std::env::temp_dir().join(format!(
            "ai-rs-growth-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("growth.md");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        file.write_all(b"old").unwrap();
        drop(file);
        write_text_atomic(&path, "new").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
