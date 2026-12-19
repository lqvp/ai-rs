//! keyword-composition.ts の移植。覚えた単語の日次作文。
//! ランダム時刻スケジューリング (JST 日内一様) まで TS parity。

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn today_key() -> String {
    chrono::Utc::now()
        .with_timezone(&chrono_tz::Asia::Tokyo)
        .format("%Y-%m-%d")
        .to_string()
}

fn start_of_jst_day(now: i64) -> i64 {
    let jst_now = now + 9 * 60 * 60 * 1000;
    (jst_now / DAY_MS) * DAY_MS - 9 * 60 * 60 * 1000
}

fn scheduled_time_for_day_start(day_start: i64, random: f64) -> i64 {
    day_start + (random * DAY_MS as f64).floor() as i64
}

/// 作文プロンプトの構築 (TS buildKeywordCompositionPrompt parity)
pub fn build_keyword_composition_prompt(template: &str, keywords: &[String], ai_name: &str) -> String {
    template
        .replace("{{aiName}}", ai_name)
        .replace(
            "{{keywords}}",
            &keywords
                .iter()
                .map(|k| format!("「{k}」"))
                .collect::<Vec<_>>()
                .join("、"),
        )
        .trim()
        .to_string()
}

pub enum CompositionDecision {
    /// 投稿すべき — since_ms 以降の単語を集める
    Post { since_ms: i64, now_ms: i64 },
    /// スキップ (同日済み/時刻未到達)
    Skip,
}

/// 日次作文の判定 (TS maybePostKeywordComposition 前半の parity)。
/// 状態更新は呼び出し側が行う
pub fn evaluate_composition_timing(
    now_ms: i64,
    last_composition_date: Option<&str>,
    last_composition_at: Option<i64>,
    scheduled_composition_at: Option<i64>,
    random: f64,
) -> (CompositionDecision, Option<i64>) {
    let date_key = today_key();
    if last_composition_date == Some(date_key.as_str()) {
        return (CompositionDecision::Skip, scheduled_composition_at);
    }

    let today_start = start_of_jst_day(now_ms);
    let scheduled_at = match scheduled_composition_at {
        Some(s) => s,
        None => scheduled_time_for_day_start(today_start, random),
    };

    if now_ms < scheduled_at {
        return (CompositionDecision::Skip, Some(scheduled_at));
    }

    // 次回の予約を繰り上げ (TS parity)
    let next_scheduled = scheduled_time_for_day_start(today_start + DAY_MS, random);
    let since_ms = last_composition_at.unwrap_or(now_ms - DAY_MS);
    (
        CompositionDecision::Post {
            since_ms,
            now_ms,
        },
        Some(next_scheduled),
    )
}
