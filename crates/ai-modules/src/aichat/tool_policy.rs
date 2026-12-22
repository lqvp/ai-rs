//! 1ターン内のツール実行ポリシー。
//! read/write 別の回数上限・cross-round dedupe・引数サイズ上限を強制する。
//! capability ツールは CapabilityRuntime 側の action_limit/dedupe と
//! 二重計上しないよう、予算・dedupe の対象外にする。

use super::providers::openai::is_read_only_tool;
use std::collections::HashSet;

/// 1ターンあたりの読み取りツール呼び出し上限。
pub const MAX_READ_CALLS_PER_TURN: usize = 8;
/// 1ターンあたりの書き込みツール呼び出し上限。
pub const MAX_WRITE_CALLS_PER_TURN: usize = 2;
/// 1回のツール呼び出しで許容する arguments の最大文字数。
pub const MAX_ARGUMENT_CHARS: usize = 16_000;

/// 同じ引数でも再実行に意味があるツール。プラグインを直した後に
/// 同じターンで再ロードできるよう、dedupe の対象外にする。
fn is_dedupe_exempt(name: &str) -> bool {
    name == "mcp__agent_toolbox__reload_tools"
}

#[derive(Debug, Default)]
pub struct ToolPolicy {
    read_calls: usize,
    write_calls: usize,
    /// 成功した (tool, arguments) の組。失敗は記録せず再試行を許可する。
    executed: HashSet<(String, String)>,
}

impl ToolPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    /// 実行前チェック。許可なら `Ok(())`、拒否なら LLM に返すエラー文字列。
    pub fn check(
        &mut self,
        name: &str,
        arguments: &str,
        is_capability: bool,
    ) -> Result<(), String> {
        let args_chars = arguments.chars().count();
        if args_chars > MAX_ARGUMENT_CHARS {
            tracing::info!(
                tool = %name,
                decision = "deny",
                reason = "args_too_large",
                args_chars,
                "tool policy"
            );
            return Err(format!(
                "Error: tool arguments too large ({args_chars} chars > {MAX_ARGUMENT_CHARS}). Shorten the arguments and try again."
            ));
        }
        if is_capability {
            tracing::info!(
                tool = %name,
                decision = "allow",
                reason = "capability_exempt",
                args_chars,
                "tool policy"
            );
            return Ok(());
        }
        if !is_dedupe_exempt(name)
            && self
                .executed
                .contains(&(name.to_string(), arguments.to_string()))
        {
            tracing::info!(
                tool = %name,
                decision = "deny",
                reason = "duplicate_call",
                args_chars,
                "tool policy"
            );
            return Err(
                "Error: the same tool call with identical arguments already succeeded in this turn. Reuse the earlier result instead of calling it again.".to_string(),
            );
        }
        let is_read = is_read_only_tool(name);
        let (calls, limit, kind) = if is_read {
            (self.read_calls, MAX_READ_CALLS_PER_TURN, "read")
        } else {
            (self.write_calls, MAX_WRITE_CALLS_PER_TURN, "write")
        };
        if calls >= limit {
            let reason = format!("{kind}_limit_reached");
            tracing::info!(
                tool = %name,
                decision = "deny",
                reason = %reason,
                args_chars,
                "tool policy"
            );
            return Err(format!(
                "Error: {kind} tool call limit reached for this turn ({limit}). Use earlier results or answer with what you have."
            ));
        }
        let reason = format!("{kind}_call");
        tracing::info!(
            tool = %name,
            decision = "allow",
            reason = %reason,
            args_chars,
            "tool policy"
        );
        // 試行回数で予算を消費する。失敗して再試行できる場合も、
        // 1応答内で大量の呼び出しを連投できないようにする。
        if is_read {
            self.read_calls += 1;
        } else {
            self.write_calls += 1;
        }
        Ok(())
    }

    /// 実行後の記録。成功した呼び出しだけ予算と dedupe に反映する。
    pub fn record(&mut self, name: &str, arguments: &str, result: &str, is_capability: bool) {
        if is_capability {
            return;
        }
        if is_dedupe_exempt(name) {
            return;
        }
        let args_chars = arguments.chars().count();
        if result.starts_with("Error") {
            tracing::info!(
                tool = %name,
                decision = "record_skip",
                reason = "tool_failed",
                args_chars,
                "tool policy"
            );
            return;
        }
        self.executed
            .insert((name.to_string(), arguments.to_string()));
        tracing::info!(
            tool = %name,
            decision = "record",
            reason = "success",
            args_chars,
            "tool policy"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_limit_blocks_after_max_reads() {
        let mut policy = ToolPolicy::new();
        for i in 0..MAX_READ_CALLS_PER_TURN {
            let args = format!("{{\"query\":\"q{i}\"}}");
            assert!(policy.check("kagi_search", &args, false).is_ok());
            policy.record("kagi_search", &args, "result", false);
        }
        assert!(policy
            .check("kagi_search", "{\"query\":\"extra\"}", false)
            .is_err());
        // 書き込み予算は読み取り予算と独立
        assert!(policy
            .check("misskey_create_note", "{\"text\":\"x\"}", false)
            .is_ok());
    }

    #[test]
    fn write_limit_blocks_after_max_writes() {
        let mut policy = ToolPolicy::new();
        for i in 0..MAX_WRITE_CALLS_PER_TURN {
            let args = format!("{{\"text\":\"w{i}\"}}");
            assert!(policy.check("misskey_create_note", &args, false).is_ok());
            policy.record("misskey_create_note", &args, "ok", false);
        }
        assert!(policy
            .check("misskey_create_note", "{\"text\":\"w-extra\"}", false)
            .is_err());
        // run_python は書き込み扱い
        assert!(policy
            .check("run_python", "{\"code\":\"1\"}", false)
            .is_err());
        // 読み取り予算は残っている
        assert!(policy
            .check("misskey_show_note", "{\"noteId\":\"n\"}", false)
            .is_ok());
    }

    #[test]
    fn capability_tools_are_exempt_from_budget_and_dedupe() {
        let mut policy = ToolPolicy::new();
        for _ in 0..(MAX_WRITE_CALLS_PER_TURN + 5) {
            let args = "{\"x\":1}";
            assert!(policy.check("my_capability", args, true).is_ok());
            policy.record("my_capability", args, "ok", true);
        }
        assert!(policy.check("my_capability", "{\"x\":1}", true).is_ok());
    }

    #[test]
    fn dedupe_blocks_successful_repeat_but_allows_retry_after_error() {
        let mut policy = ToolPolicy::new();
        let args = "{\"noteId\":\"abc\"}";
        assert!(policy.check("misskey_show_note", args, false).is_ok());
        policy.record("misskey_show_note", args, "Error: failed", false);
        // 失敗は記録されないので再試行できる
        assert!(policy.check("misskey_show_note", args, false).is_ok());
        policy.record("misskey_show_note", args, "ok", false);
        // 成功した同一呼び出しは再実行しない
        assert!(policy.check("misskey_show_note", args, false).is_err());
        // 引数違い・別ツールは許可
        assert!(policy
            .check("misskey_show_note", "{\"noteId\":\"def\"}", false)
            .is_ok());
        assert!(policy.check("misskey_search_notes", args, false).is_ok());
    }

    #[test]
    fn misskey_search_tools_are_read_only() {
        let mut policy = ToolPolicy::new();
        for i in 0..MAX_READ_CALLS_PER_TURN {
            let args = format!("{{\"query\":\"q{i}\"}}");
            assert!(policy.check("misskey_search_users", &args, false).is_ok());
            policy.record("misskey_search_users", &args, "ok", false);
        }
        assert!(policy
            .check("misskey_search_users", "{\"query\":\"extra\"}", false)
            .is_err());
    }

    #[test]
    fn oversized_arguments_are_rejected() {
        let mut policy = ToolPolicy::new();
        let too_long = "a".repeat(MAX_ARGUMENT_CHARS + 1);
        let err = policy.check("kagi_search", &too_long, false).unwrap_err();
        assert!(err.starts_with("Error"));
        let exact = "a".repeat(MAX_ARGUMENT_CHARS);
        assert!(policy.check("kagi_search", &exact, false).is_ok());
        // capability もサイズ上限の対象
        assert!(policy.check("my_capability", &too_long, true).is_err());
    }

    #[test]
    fn reload_tools_can_repeat_in_same_turn() {
        let mut policy = ToolPolicy::new();
        let args = "{}";
        assert!(policy
            .check("mcp__agent_toolbox__reload_tools", args, false)
            .is_ok());
        policy.record("mcp__agent_toolbox__reload_tools", args, "ok", false);
        assert!(policy
            .check("mcp__agent_toolbox__reload_tools", args, false)
            .is_ok());
        policy.record("mcp__agent_toolbox__reload_tools", args, "ok", false);
    }
}
