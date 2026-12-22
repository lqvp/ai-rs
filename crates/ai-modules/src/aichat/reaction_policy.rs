//! 人間らしいリアクション挙動のための純粋な判断ロジック。
//! 日ごとの気分・時間帯・間合い・絵文字の多様性・追いリプの適否を扱う。

use serde::{Deserialize, Serialize};

/// 直近何件のリアクション絵文字を「繰り返し」とみなすか。
pub const RECENT_EMOJI_WINDOW: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DailyMood {
    pub day: String,
    pub energy: f64,
    pub label: String,
}

pub fn jst_day_key(now_ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(now_ms).map_or_else(
        || "unknown".to_string(),
        |dt| {
            dt.with_timezone(&chrono_tz::Asia::Tokyo)
                .format("%Y-%m-%d")
                .to_string()
        },
    )
}

pub fn jst_hour(now_ms: i64) -> u32 {
    chrono::DateTime::from_timestamp_millis(now_ms).map_or(12, |dt| {
        use chrono::Timelike;
        dt.with_timezone(&chrono_tz::Asia::Tokyo).hour()
    })
}

/// 時間帯による反応量の係数。深夜は控えめ、夜はやや多め。
pub fn time_of_day_factor(hour: u32) -> f64 {
    match hour {
        0..=5 => 0.35,
        6..=8 => 0.75,
        9..=18 => 1.0,
        19..=22 => 1.1,
        _ => 0.6,
    }
}

/// 気分 (energy) と時間帯から、行動の起こりやすさを決める係数。
fn mood_time_factor(mood_energy: f64, hour: u32) -> f64 {
    (0.5 + 0.5 * mood_energy.clamp(0.0, 1.0)) * time_of_day_factor(hour)
}

/// 自律投稿の実効確率。気分と時間帯でスケールし、上限 0.5 を超えない。
pub fn scaled_post_probability(effective_prob: f64, mood_energy: f64, hour: u32) -> f64 {
    let base = effective_prob.clamp(0.0, 1.0);
    (base * mood_time_factor(mood_energy, hour)).clamp(0.0, 0.5)
}

/// 返信の実行可否に掛ける軽い確率バイアス。低エネルギー・深夜は控えめ。
/// 既存の can_reply / reply_max_age / クールダウンを通過した後にだけ使う。
pub fn reply_probability_bias(mood_energy: f64, hour: u32) -> f64 {
    mood_time_factor(mood_energy, hour).clamp(0.25, 1.0)
}

/// その日の気分を1回だけ決める。energy は 0.35..=1.0。
pub fn sample_daily_mood(now_ms: i64, rng: f64) -> DailyMood {
    let energy = 0.35 + rng.clamp(0.0, 1.0) * 0.65;
    let label = if energy < 0.5 {
        "しずか"
    } else if energy < 0.7 {
        "のんびり"
    } else if energy < 0.88 {
        "ふつう"
    } else {
        "おしゃべり"
    };
    DailyMood {
        day: jst_day_key(now_ms),
        energy,
        label: label.to_string(),
    }
}

/// 1ティックで付けてよいリアクションの上限。
/// 0 は「今日は/今は反応しない」を意味する。
pub fn reaction_budget(max_per_run: usize, mood_energy: f64, hour: u32, rng: f64) -> usize {
    if max_per_run == 0 {
        return 0;
    }
    let sampled = super::wander::sample_reaction_budget(rng);
    let factor = mood_energy.clamp(0.0, 1.5) * time_of_day_factor(hour);
    let scaled = (sampled as f64 * factor).floor() as usize;
    scaled.min(max_per_run)
}

/// 投稿を読んでからリアクションするまでの間合い (ms)。
/// 本文が長いほど少し時間をかけ、人間らしく揺らぎを持たせる。
pub fn reading_delay_ms(text_chars: usize, min_seconds: u64, max_seconds: u64, jitter: f64) -> u64 {
    let min_ms = min_seconds.saturating_mul(1000);
    let max_ms = max_seconds.saturating_mul(1000).max(min_ms);
    let base = 1_500u64.saturating_add((text_chars as u64).saturating_mul(110));
    let clamped = base.clamp(min_ms, max_ms);
    let factor = 0.75 + jitter.clamp(0.0, 1.0) * 0.5;
    let jittered = ((clamped as f64) * factor) as u64;
    jittered.clamp(min_ms, max_ms)
}

/// リアクションとして妥当な「1つだけの絵文字」か。
/// カスタム絵文字 (`:name:`) または Unicode 絵文字1グラフェムのみ許可する。
pub fn is_single_reaction(emoji: &str) -> bool {
    let trimmed = emoji.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 100 {
        return false;
    }
    if let Some(inner) = trimmed.strip_prefix(':').and_then(|s| s.strip_suffix(':')) {
        return !inner.is_empty()
            && inner
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'));
    }
    use unicode_segmentation::UnicodeSegmentation;
    let mut graphemes = trimmed.graphemes(true);
    let Some(first) = graphemes.next() else {
        return false;
    };
    graphemes.next().is_none() && emojis::get(first).is_some()
}

fn reaction_key(emoji: &str) -> String {
    emoji.trim().to_lowercase()
}

/// 直近の絵文字を避けて選び直す。代替がなければ None (スキップ)。
pub fn choose_varied_reaction(
    chosen: &str,
    recent: &[String],
    fallbacks: &[String],
) -> Option<String> {
    let chosen = chosen.trim();
    if chosen.is_empty() {
        return None;
    }
    let key = reaction_key(chosen);
    let window = if recent.len() > RECENT_EMOJI_WINDOW {
        &recent[recent.len() - RECENT_EMOJI_WINDOW..]
    } else {
        recent
    };
    let is_recent = |e: &str| window.iter().any(|r| reaction_key(r) == reaction_key(e));
    if !is_recent(chosen) {
        return Some(chosen.to_string());
    }
    fallbacks
        .iter()
        .map(|f| f.trim())
        .find(|f| !f.is_empty() && reaction_key(f) != key && !is_recent(f))
        .map(str::to_string)
}

/// 自分の投稿が「返事を期待する問いかけ」かどうか。
/// リアクションは原則として会話の終端なので、追いリプはこれが真のときだけ検討する。
pub fn note_invites_follow_up(text: &str) -> bool {
    let trimmed = text.trim();
    // URL のクエリ文字列を疑問形と誤認しないよう URL を除いてから判定する
    let without_urls = regex::Regex::new(r"https?://\S+").map_or_else(
        |_| trimmed.to_string(),
        |re| re.replace_all(trimmed, " ").to_string(),
    );
    let t = without_urls.trim();
    if t.is_empty() {
        return false;
    }
    if t.contains('?') || t.contains('？') {
        return true;
    }
    const INVITES: [&str; 16] = [
        "教えて",
        "おしえて",
        "どう思う",
        "どうかな",
        "どっち",
        "感想",
        "意見",
        "答えて",
        "こたえて",
        "見てね",
        "読んで",
        "待ってる",
        "待ってます",
        "ませんか",
        "ましょう",
        "ない？",
    ];
    INVITES.iter().any(|p| t.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_reaction_accepts_one_emoji_or_custom() {
        assert!(is_single_reaction("👍"));
        assert!(is_single_reaction("❤️"));
        assert!(is_single_reaction(":ablobcat:"));
        assert!(!is_single_reaction("👍👍"));
        assert!(!is_single_reaction("good"));
        assert!(!is_single_reaction(""));
        assert!(!is_single_reaction(":bad name:"));
    }

    #[test]
    fn budget_scales_with_mood_and_hour() {
        // 深夜は0になりやすい
        assert_eq!(reaction_budget(3, 0.4, 3, 0.0), 0);
        // 元気な昼は上限まで
        assert_eq!(reaction_budget(2, 1.0, 12, 0.9), 2);
        assert_eq!(reaction_budget(0, 1.0, 12, 0.9), 0);
    }

    #[test]
    fn time_of_day_factor_boundaries() {
        assert_eq!(time_of_day_factor(0), 0.35);
        assert_eq!(time_of_day_factor(5), 0.35);
        assert_eq!(time_of_day_factor(6), 0.75);
        assert_eq!(time_of_day_factor(8), 0.75);
        assert_eq!(time_of_day_factor(9), 1.0);
        assert_eq!(time_of_day_factor(18), 1.0);
        assert_eq!(time_of_day_factor(19), 1.1);
        assert_eq!(time_of_day_factor(22), 1.1);
        assert_eq!(time_of_day_factor(23), 0.6);
    }

    #[test]
    fn post_probability_scales_with_mood_and_time_and_clamps() {
        // 元気な昼は素の確率のまま
        assert!((scaled_post_probability(0.25, 1.0, 12) - 0.25).abs() < 1e-12);
        // 低エネルギー・深夜は下がる
        let low_energy = scaled_post_probability(0.25, 0.35, 12);
        let night = scaled_post_probability(0.25, 1.0, 3);
        assert!(low_energy < 0.25);
        assert!(night < low_energy);
        // 上限 0.5 を超えない
        assert_eq!(scaled_post_probability(0.5, 1.0, 20), 0.5);
        assert_eq!(scaled_post_probability(1.0, 1.0, 12), 0.5);
        // 0 や範囲外はクランプされる
        assert_eq!(scaled_post_probability(0.0, 1.0, 12), 0.0);
        assert_eq!(scaled_post_probability(-1.0, 1.0, 12), 0.0);
        assert_eq!(scaled_post_probability(0.25, 2.0, 12), 0.25);
        assert!(scaled_post_probability(0.25, -1.0, 12) > 0.0);
    }

    #[test]
    fn reply_bias_scales_with_mood_and_time() {
        let high = reply_probability_bias(1.0, 12);
        let low = reply_probability_bias(0.35, 12);
        let night = reply_probability_bias(1.0, 3);
        assert_eq!(high, 1.0);
        assert_eq!(reply_probability_bias(1.0, 20), 1.0);
        assert!(low < high);
        assert!(night < high);
        assert!(night >= 0.25);
        assert_eq!(reply_probability_bias(0.0, 3), 0.25);
    }

    #[test]
    fn delay_is_clamped_and_jittered() {
        let short = reading_delay_ms(10, 2, 20, 0.5);
        assert!((2_000..=20_000).contains(&short));
        let long = reading_delay_ms(1_000, 2, 20, 0.5);
        assert!((2_000..=20_000).contains(&long));
        assert!(reading_delay_ms(10, 2, 20, 1.0) >= reading_delay_ms(10, 2, 20, 0.0));
        assert!((2_000..=20_000).contains(&reading_delay_ms(10, 2, 20, 0.0)));
        assert!((2_000..=20_000).contains(&reading_delay_ms(1_000, 2, 20, 1.0)));
        assert_eq!(reading_delay_ms(10, 5, 2, 0.5), 5_000);
    }

    #[test]
    fn reading_delay_respects_text_length_and_bounds() {
        // 返信の読む時間として使う場合も、本文が長いほど待ち上限を超えない
        let short = reading_delay_ms(5, 2, 20, 0.0);
        let long = reading_delay_ms(100, 2, 20, 0.0);
        assert_eq!(short, 2_000);
        assert!(short <= long);
        assert!(long <= 20_000);
        assert_eq!(reading_delay_ms(10, 0, 0, 0.5), 0);
    }

    #[test]
    fn varied_reaction_avoids_repeats() {
        let recent = vec![
            "😺".to_string(),
            "🍕".to_string(),
            "👍".to_string(),
            ":nya:".to_string(),
        ];
        // 直近3件のウィンドウ外にある古い絵文字は再利用できる
        assert_eq!(
            choose_varied_reaction("😺", &recent, &[]),
            Some("😺".into())
        );
        assert_eq!(
            choose_varied_reaction("👍", &recent, &["😺".into()]),
            Some("😺".into())
        );
        assert_eq!(
            choose_varied_reaction("👍", &recent, &["👍".into(), ":nya:".into()]),
            None
        );
    }

    #[test]
    fn follow_up_only_when_invited() {
        assert!(note_invites_follow_up("これどう思う？"));
        assert!(note_invites_follow_up("感想教えて"));
        assert!(!note_invites_follow_up("今日はいい天気だった"));
        assert!(!note_invites_follow_up(
            "これ見て https://example.com/watch?v=123"
        ));
        assert!(!note_invites_follow_up(""));
    }

    #[test]
    fn mood_is_deterministic_for_rng() {
        let a = sample_daily_mood(0, 0.2);
        let b = sample_daily_mood(0, 0.2);
        assert_eq!(a, b);
        assert!(a.energy >= 0.35 && a.energy <= 1.0);
        assert_ne!(a.label, "");
    }

    #[test]
    fn mood_energy_is_clamped_to_range() {
        assert_eq!(sample_daily_mood(0, -1.0).energy, 0.35);
        assert_eq!(sample_daily_mood(0, 2.0).energy, 1.0);
        assert_eq!(sample_daily_mood(0, 1.0).label, "おしゃべり");
    }
}
