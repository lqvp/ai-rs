//! 睡眠時コンソリデーション（記憶の剪定・矛盾検出）。
//! 深夜帯に `aichat-growth.md` の重複・矛盾を T0/T1 ソースのみで圧縮整理する。
//! 適用前に世代スナップショットを保存し、変更比率上限を超えた場合や急減時は適用を中止する。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ai_core::ModuleContext;
use tokio::sync::Mutex;

use super::autonomous_posts::{gen_simple_text, resolve_llm};
use super::guardrails::provenance_gate::{AutonomyActionDecision, FEATURE_MEMORY_CONSOLIDATION};
use super::module::{build_guardrail_config, AichatState};
use super::types::AiChat;

const DEFAULT_ACTIVE_HOUR_JST: u32 = 3;
const DEFAULT_MAX_DIFF_RATIO: f64 = 0.25;
const DEFAULT_INTERVAL_HOURS: u64 = 24;
const MIN_CHARS_FOR_CONSOLIDATION: usize = 600;

/// 元の成長メモと圧縮後テキストの差分比率が許容範囲内かを検証する。
pub fn is_safe_consolidation_diff(before: &str, after: &str, max_diff_ratio: f64) -> bool {
    let before_chars = before.chars().count();
    let after_chars = after.chars().count();
    if before_chars == 0 || after_chars == 0 {
        return false;
    }
    // 急激な消失（50%未満への激減）は無条件で拒否
    if (after_chars as f64) < (before_chars as f64) * 0.5 {
        return false;
    }
    let ratio_limit = max_diff_ratio.clamp(0.10, 0.50);
    let len_delta = before_chars.abs_diff(after_chars) as f64 / before_chars as f64;
    if len_delta > ratio_limit {
        return false;
    }
    let before_lines: HashSet<String> = before
        .lines()
        .map(normalize_growth_line)
        .filter(|l| !l.is_empty())
        .collect();
    let after_lines: HashSet<String> = after
        .lines()
        .map(normalize_growth_line)
        .filter(|l| !l.is_empty())
        .collect();
    if before_lines.is_empty() {
        return false;
    }
    let retained = before_lines.intersection(&after_lines).count() as f64;
    let retention_ratio = retained / before_lines.len() as f64;
    // 少なくとも (1 - ratio_limit) の主要行が残っていること
    let added_ratio =
        after_lines.difference(&before_lines).count() as f64 / before_lines.len() as f64;
    retention_ratio >= 1.0 - ratio_limit && added_ratio <= ratio_limit
}

fn normalize_growth_line(line: &str) -> String {
    let trimmed = line
        .trim()
        .trim_start_matches(['-', '*', '+', '•', '・'])
        .trim_start();
    let digit_end = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    if digit_end > 0 {
        let rest = &trimmed[digit_end..];
        if let Some(r) = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')')) {
            if r.starts_with(char::is_whitespace) {
                return r.trim_start().to_string();
            }
        }
    }
    trimmed.to_string()
}

fn resolve_growth_path(config: &ai_config::Config) -> PathBuf {
    config
        .aichat_self_improvement()
        .and_then(|c| c.output_path.as_deref())
        .map_or_else(
            || PathBuf::from(&config.bot.memory_dir).join("aichat-growth.md"),
            PathBuf::from,
        )
}

fn save_snapshot(memory_dir: &str, content: &str, mode: u32) -> Result<PathBuf, String> {
    let dir = Path::new(memory_dir).join("growth_history");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let path = dir.join(format!("aichat-growth-{stamp}.md"));
    super::self_improvement::write_text_atomic_with_mode(&path, content, mode)
        .map_err(|e| e.to_string())?;
    Ok(path)
}

fn growth_file_mode(path: &Path) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).map_or(0o600, |m| m.permissions().mode() & 0o777)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        0o600
    }
}

pub async fn run_memory_consolidation_tick(
    ctx: &ModuleContext,
    state_ref: &Arc<Mutex<Option<AichatState>>>,
) {
    let Some(cfg) = ctx.runtime.config.aichat_memory_consolidation() else {
        return;
    };
    if !cfg.enabled.unwrap_or(false) {
        return;
    }
    // 自己改善で許可された送信範囲を超えないよう、自己改善が有効な場合だけ整理する。
    if !ctx
        .runtime
        .config
        .aichat_self_improvement()
        .and_then(|c| c.enabled)
        .unwrap_or(false)
    {
        return;
    }

    let now_jst = chrono::Utc::now().with_timezone(&chrono_tz::Asia::Tokyo);
    let target_hour = cfg.active_hour_jst.unwrap_or(DEFAULT_ACTIVE_HOUR_JST) % 24;
    if chrono::Timelike::hour(&now_jst) != target_hour {
        return;
    }

    let marker_path =
        PathBuf::from(&ctx.runtime.config.bot.memory_dir).join("aichat-consolidation.marker");
    let interval_hours = cfg.interval_hours.unwrap_or(DEFAULT_INTERVAL_HOURS).max(6);
    if let Ok(meta) = std::fs::metadata(&marker_path) {
        if let Ok(modified) = meta.modified() {
            if modified.elapsed().unwrap_or_default() < Duration::from_secs(interval_hours * 3600) {
                return;
            }
        }
    }

    let (safety_controller, llm_guard) = {
        let guard = state_ref.lock().await;
        let Some(state) = guard.as_ref() else {
            return;
        };
        (state.safety_controller.clone(), state.llm_guard.clone())
    };

    let gcfg = build_guardrail_config(&ctx.runtime.config);
    if !safety_controller.is_feature_enabled(FEATURE_MEMORY_CONSOLIDATION, &gcfg) {
        return;
    }

    let growth_path = resolve_growth_path(&ctx.runtime.config);
    let _growth_guard = super::self_improvement::GROWTH_FILE_LOCK.lock().await;
    let Ok(before) = std::fs::read_to_string(&growth_path) else {
        return;
    };
    if before.chars().count() < MIN_CHARS_FOR_CONSOLIDATION {
        return;
    }

    match safety_controller.check_autonomous_action(
        FEATURE_MEMORY_CONSOLIDATION,
        None,
        false,
        &gcfg,
    ) {
        AutonomyActionDecision::Blocked(reason) => {
            tracing::debug!(reason, "memory_consolidation blocked");
            return;
        }
        AutonomyActionDecision::Allowed { dry_run: true } => {
            tracing::info!(
                chars = before.chars().count(),
                "memory_consolidation dryRun: skipping rewrite"
            );
            return;
        }
        AutonomyActionDecision::Allowed { dry_run: false } => {}
    }

    let prompt = format!(
        "以下は bot の成長メモ (aichat-growth.md) です。\n\
         重複した箇条書きを統合し、互いに矛盾する指針があれば新しい方を残してください。\n\
         重要な既存ルールを勝手に削除せず、全体の変更は20%以内の穏やかな整理に留めてください。\n\
         個人情報や秘密情報は書かず、整理後の Markdown 全文のみを出力してください。\n\n\
         {before}"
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
    let Some(after) = gen_simple_text(ctx, &llm_guard, &ai_chat).await else {
        return;
    };
    let after = after.trim();
    let max_diff = cfg.max_diff_ratio.unwrap_or(DEFAULT_MAX_DIFF_RATIO);
    if !is_safe_consolidation_diff(&before, after, max_diff) {
        tracing::warn!(
            before_chars = before.chars().count(),
            after_chars = after.chars().count(),
            "memory_consolidation rejected: diff exceeded safety bound"
        );
        return;
    }

    if !safety_controller.is_feature_enabled(FEATURE_MEMORY_CONSOLIDATION, &gcfg) {
        tracing::info!("memory_consolidation aborted: disabled during generation");
        return;
    }

    let snapshot_mode = growth_file_mode(&growth_path);
    if let Err(e) = save_snapshot(&ctx.runtime.config.bot.memory_dir, &before, snapshot_mode) {
        tracing::warn!(error = %e, "memory_consolidation failed to save snapshot; aborting");
        return;
    }
    if let Err(e) = super::self_improvement::write_text_atomic(&growth_path, &format!("{after}\n"))
    {
        tracing::warn!(error = %e, "memory_consolidation failed to write updated growth note");
        return;
    }
    let _ = std::fs::write(&marker_path, chrono::Utc::now().to_rfc3339());
    tracing::info!("memory_consolidation applied safely");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_drastic_truncation_and_accepts_mild_dedupe() {
        let before = "## 学んだこと\n- 短く返す\n- 短く返す\n- 挨拶は明るく\n- 深夜は静かに\n- 相手の文脈を読む\n";
        let drastic = "## 学んだこと\n- 短く返す\n";
        assert!(!is_safe_consolidation_diff(before, drastic, 0.25));

        let mild =
            "## 学んだこと\n- 短く返す\n- 挨拶は明るく\n- 深夜は静かに\n- 相手の文脈を読む\n";
        assert!(is_safe_consolidation_diff(before, mild, 0.25));
    }
}
