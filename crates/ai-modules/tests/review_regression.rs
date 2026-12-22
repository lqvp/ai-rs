use ai_modules::aichat::chat_handler::extract_retract_previous_marker;
use ai_modules::aichat::structured_llm::strip_thinking_tags;
use ai_modules::aichat::tool_context::WebToolContext;
use ai_modules::aichat::types::{OpenaiToolCall, OpenaiToolCallFunction};
use ai_modules::aichat::web::private_url::is_allowed_public_url;
use ai_modules::chart::{render_chart, Chart};
use ai_modules::maze::{gen_maze, MazeComplexity};

#[test]
fn strip_multiple_thinking_blocks_preserves_middle_text() {
    assert_eq!(
        strip_thinking_tags("前<think>思考1</think>中<think>思考2</think>後"),
        "前中後"
    );
    assert_eq!(
        strip_thinking_tags("A<THINK>x</THINK>B<Thought>y</Thought>C"),
        "ABC"
    );
}

#[test]
fn strip_thinking_tags_handles_unicode_without_panicking() {
    let input = "İ<think>αβγ</think>東京<think>δ</think>終";
    let out = strip_thinking_tags(input);
    assert_eq!(out, "İ東京終");
}

#[test]
fn retract_previous_marker_is_removed_from_reply() {
    let (retract, text) =
        extract_retract_previous_marker("[[RETRACT_PREVIOUS]]\nすみません、言い直します。");
    assert!(retract);
    assert_eq!(text, "すみません、言い直します。");
}

#[test]
fn retract_previous_marker_alone_is_not_a_retraction() {
    let (retract, text) = extract_retract_previous_marker("[[RETRACT_PREVIOUS]]");
    assert!(!retract);
    assert!(text.is_empty());
}

#[test]
fn read_source_offset_is_character_based() {
    let mut ctx = WebToolContext::new();
    let source = ctx.cache_source("あいうえおかきくけこ");
    let out = ctx.read_source(&serde_json::json!({
        "sourceId": source.id,
        "offset": 3,
        "maxCharacters": 3,
    }));
    assert!(out.contains("えおか"), "unexpected output: {out}");
    assert!(out.contains("totalChars: 10"), "unexpected output: {out}");
}

#[test]
fn register_result_truncates_japanese_without_panicking() {
    let mut ctx = WebToolContext::new();
    let call = OpenaiToolCall {
        id: "c1".to_string(),
        r#type: "function".to_string(),
        function: OpenaiToolCallFunction {
            name: "exa_search".to_string(),
            arguments: "{\"query\":\"x\"}".to_string(),
        },
    };
    let raw = "あ".repeat(5000);
    let (result, _) = ctx.register_result(&call, &raw);
    assert!(result.contains("truncated for context"));
}

#[test]
fn public_url_validation_rejects_non_http_and_private_forms() {
    assert!(!is_allowed_public_url("file:///etc/passwd"));
    assert!(!is_allowed_public_url("http://2130706433/"));
    assert!(!is_allowed_public_url("http://100.64.0.1/"));
    assert!(is_allowed_public_url("https://example.com/path"));
}

#[test]
fn chart_mismatched_dataset_lengths_does_not_panic() {
    let chart = Chart {
        title: None,
        datasets: vec![vec![1.0, 2.0, 3.0], vec![1.0]],
    };
    let png = render_chart(&chart);
    assert_ne!(png.len(), 0);
}

#[test]
fn maze_generation_is_robust_for_many_seeds() {
    for seed in 0..300 {
        let maze = gen_maze(&format!("seed-{seed}"), None);
        assert_ne!(maze.len(), 0);
    }
}

#[test]
fn maze_ai_100x100_does_not_stack_overflow() {
    for seed in 0..5 {
        let maze = gen_maze(&format!("ai-{seed}"), Some(MazeComplexity::Ai));
        assert_eq!(maze.len(), 100);
    }
}
