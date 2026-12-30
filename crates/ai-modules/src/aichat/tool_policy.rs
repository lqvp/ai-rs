//! 1ターン内のツール実行ポリシー。
//! cross-round dedupe と引数サイズ上限を強制する。
//! 読み取り/書き込みの回数上限は設けない (無制限)。
//! capability ツールは CapabilityRuntime 側の dedupe と
//! 二重計上しないよう、dedupe の対象外にする。

use std::collections::HashSet;

/// 1回のツール呼び出しで許容する arguments の最大文字数。
pub const MAX_ARGUMENT_CHARS: usize = 16_000;

/// 同じ引数でも再実行に意味があるツール。プラグインを直した後に
/// 同じターンで再ロードできるよう、dedupe の対象外にする。
/// Gemini-Web2API の動画・Deep Research は同じ id を完了まで
/// ポーリングするため、状態確認ツールも対象外にする。
fn is_dedupe_exempt(name: &str) -> bool {
    name == "mcp__agent_toolbox__reload_tools"
        || matches!(
            name,
            "mcp__gemini_web2api__get_video_status" | "mcp__gemini_web2api__get_deep_research"
        )
}

#[derive(Debug, Default)]
pub struct ToolPolicy {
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
        tracing::info!(
            tool = %name,
            decision = "allow",
            reason = "call",
            args_chars,
            "tool policy"
        );
        Ok(())
    }

    /// 実行後の記録。成功した呼び出しだけ dedupe に反映する。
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
    fn calls_are_not_capped_per_turn() {
        let mut policy = ToolPolicy::new();
        for i in 0..100 {
            let read_args = format!("{{\"query\":\"q{i}\"}}");
            assert!(policy.check("kagi_search", &read_args, false).is_ok());
            policy.record("kagi_search", &read_args, "result", false);
            let write_args = format!("{{\"text\":\"w{i}\"}}");
            assert!(policy
                .check("misskey_create_note", &write_args, false)
                .is_ok());
            policy.record("misskey_create_note", &write_args, "ok", false);
        }
        // run_python も書き込み回数の上限なし
        for i in 0..100 {
            let args = format!("{{\"code\":\"print({i})\"}}");
            assert!(policy.check("run_python", &args, false).is_ok());
            policy.record("run_python", &args, "ok", false);
        }
    }

    #[test]
    fn capability_tools_are_exempt_from_dedupe() {
        let mut policy = ToolPolicy::new();
        for _ in 0..50 {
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

    #[test]
    fn gemini_web2api_polling_can_repeat_in_same_turn() {
        let mut policy = ToolPolicy::new();
        for name in [
            "mcp__gemini_web2api__get_video_status",
            "mcp__gemini_web2api__get_deep_research",
        ] {
            let args = "{\"id\":\"task-1\"}";
            assert!(policy.check(name, args, false).is_ok(), "{name}");
            policy.record(name, args, "ok", false);
            assert!(policy.check(name, args, false).is_ok(), "{name}");
            policy.record(name, args, "ok", false);
        }
    }

    #[test]
    fn gemini_web2api_generation_is_not_dedupe_exempt() {
        let mut policy = ToolPolicy::new();
        let name = "mcp__gemini_web2api__generate_image";
        let args = "{\"prompt\":\"a cat\"}";
        assert!(policy.check(name, args, false).is_ok());
        policy.record(name, args, "ok", false);
        assert!(policy.check(name, args, false).is_err());
    }
}
