//! wander.ts の移植。TL散策 (wander) — タイムラインを眺めて自律的に
//! リアクション/返信/投稿する機能。意思決定パース・ゲート・予算まで TS parity。

use serde::{Deserialize, Serialize};

pub const TIMELINE_KINDS: [&str; 4] = ["home", "local", "hybrid", "global"];

#[derive(Debug, Clone)]
pub struct WanderConfig {
    pub enabled: bool,
    pub timeline: String,
    pub notes_limit: usize,
    pub active_hours_start: i64,
    pub active_hours_end: i64,
    pub min_gap_minutes: i64,
    pub min_runs_per_hour: Option<i64>,
    pub max_runs_per_hour: Option<i64>,
    pub min_affinity: i64,
    pub max_note_age_minutes: i64,
    pub user_cooldown_minutes: i64,
    pub react_user_cooldown_minutes: i64,
    pub enable_posts: bool,
    pub post_min_interval_minutes: i64,
    pub enable_polls: bool,
    pub max_polls_per_day: i64,
    pub min_post_noop_ratio: f64,
}

impl Default for WanderConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            timeline: "hybrid".to_string(),
            notes_limit: 30,
            active_hours_start: 9,
            active_hours_end: 23,
            min_gap_minutes: 10,
            min_runs_per_hour: None,
            max_runs_per_hour: None,
            min_affinity: 0,
            max_note_age_minutes: 60,
            user_cooldown_minutes: 120,
            react_user_cooldown_minutes: 30,
            enable_posts: false,
            post_min_interval_minutes: 180,
            enable_polls: false,
            max_polls_per_day: 1,
            min_post_noop_ratio: 0.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WanderPollSpec {
    pub choices: Vec<String>,
    #[serde(default)]
    pub multiple: bool,
}

#[derive(Debug, Clone, Default)]
pub struct WanderDecision {
    pub reactions: Vec<(usize, String)>,
    pub bookmarks: Vec<usize>,
    pub renote: Option<WanderRenoteDecision>,
    pub follow: Option<usize>,
    pub reply: Option<WanderReplyDecision>,
    pub post: Option<WanderPostDecision>,
}

#[derive(Debug, Clone)]
pub struct WanderRenoteDecision {
    pub index: usize,
    /// Some なら引用リノート、None なら通常リノート。
    pub text: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WanderReplyDecision {
    pub index: usize,
    pub text: String,
    pub reaction: Option<String>,
    pub delta: i64,
}

#[derive(Debug, Clone)]
pub struct WanderPostDecision {
    pub text: String,
    pub poll: Option<WanderPollSpec>,
}

/// 散策意思決定のパース (TS parseWanderDecision parity)
pub fn parse_wander_decision(obj: &serde_json::Value, candidate_count: usize) -> WanderDecision {
    let mut reactions = Vec::new();
    if let Some(arr) = obj.get("reactions").and_then(|r| r.as_array()) {
        for item in arr {
            let index = item
                .get("index")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(-1);
            let emoji = item
                .get("emoji")
                .and_then(|e| e.as_str())
                .map(|e| e.trim().to_string())
                .filter(|e| !e.is_empty());
            if index >= 0 && (index as usize) < candidate_count {
                if let Some(emoji) = emoji {
                    let index = index as usize;
                    if !reactions.iter().any(|(i, _): &(usize, String)| *i == index) {
                        reactions.push((index, emoji));
                    }
                }
            }
        }
    }

    let mut bookmarks = Vec::new();
    let mut push_bookmark = |item: &serde_json::Value| {
        let index = item
            .get("index")
            .and_then(serde_json::Value::as_i64)
            .or_else(|| item.as_i64())
            .unwrap_or(-1);
        if index >= 0 && (index as usize) < candidate_count {
            let index = index as usize;
            if !bookmarks.contains(&index) {
                bookmarks.push(index);
            }
        }
    };
    if let Some(arr) = obj.get("bookmarks").and_then(|b| b.as_array()) {
        for item in arr {
            push_bookmark(item);
        }
    } else if let Some(item) = obj.get("bookmarks").filter(|b| b.is_object() || b.is_i64()) {
        push_bookmark(item);
    }
    if let Some(item) = obj.get("bookmark").filter(|b| b.is_object() || b.is_i64()) {
        push_bookmark(item);
    }

    let renote = obj.get("renote").and_then(|r| {
        if r.is_array() {
            return None;
        }
        let index = r
            .get("index")
            .and_then(serde_json::Value::as_i64)
            .or_else(|| r.as_i64())?;
        if index < 0 || index as usize >= candidate_count {
            return None;
        }
        let text = r
            .get("text")
            .and_then(|t| t.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        Some(WanderRenoteDecision {
            index: index as usize,
            text,
        })
    });

    let follow = obj
        .get("follow")
        .and_then(|f| {
            f.get("index")
                .and_then(serde_json::Value::as_i64)
                .or_else(|| f.as_i64())
        })
        .and_then(|index| {
            (index >= 0 && (index as usize) < candidate_count).then_some(index as usize)
        });

    let reply = obj.get("reply").and_then(|r| {
        if r.is_array() || !r.is_object() {
            return None;
        }
        let index = r.get("index").and_then(serde_json::Value::as_i64)?;
        if index < 0 || index as usize >= candidate_count {
            return None;
        }
        let text = r
            .get("text")
            .and_then(|t| t.as_str())
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())?;
        let delta = r
            .get("delta")
            .and_then(serde_json::Value::as_f64)
            .filter(|d| d.is_finite())
            .map_or(0, |d| (d.trunc() as i64).clamp(-1, 1));
        let reaction = r
            .get("reaction")
            .and_then(|e| e.as_str())
            .map(|e| e.trim().to_string())
            .filter(|e| !e.is_empty());
        Some(WanderReplyDecision {
            index: index as usize,
            text,
            reaction,
            delta,
        })
    });

    let post = obj.get("post").and_then(|p| {
        if p.is_array() || !p.is_object() {
            return None;
        }
        let text = p
            .get("text")
            .and_then(|t| t.as_str())
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())?;
        let poll = p.get("poll").and_then(|poll_obj| {
            if poll_obj.is_array() || !poll_obj.is_object() {
                return None;
            }
            let choices_arr = poll_obj.get("choices")?.as_array()?;
            let mut seen = std::collections::HashSet::new();
            let choices: Vec<String> = choices_arr
                .iter()
                .filter_map(|c| c.as_str())
                .map(|c| c.trim().chars().take(30).collect::<String>())
                .filter(|c| !c.is_empty())
                .filter(|c| seen.insert(c.clone()))
                .take(4)
                .collect();
            if choices.len() >= 2 {
                Some(WanderPollSpec {
                    choices,
                    multiple: poll_obj
                        .get("multiple")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false),
                })
            } else {
                None
            }
        });
        Some(WanderPostDecision { text, poll })
    });

    WanderDecision {
        reactions,
        bookmarks,
        renote,
        follow,
        reply,
        post,
    }
}

/// リアクション予算のサンプリング (TS sampleReactionBudget parity)
pub fn sample_reaction_budget(rng: f64) -> usize {
    // TS: weighted — 大半は1-2、稀に多め
    if rng < 0.5 {
        1
    } else if rng < 0.85 {
        2
    } else if rng < 0.97 {
        3
    } else {
        4
    }
}

/// 重み付きシャッフル (TS weightedShuffle parity)
pub fn weighted_shuffle<T: Clone>(
    items: &[T],
    weights: &[f64],
    mut rng: impl FnMut() -> f64,
) -> Vec<T> {
    let mut keyed: Vec<(f64, T)> = items
        .iter()
        .zip(weights.iter())
        .map(|(item, w)| {
            let weight = w.max(0.0001);
            // Efraimidis-Spirakis
            let key = rng().powf(1.0 / weight);
            (key, item.clone())
        })
        .collect();
    keyed.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    keyed.into_iter().map(|(_, item)| item).collect()
}

/// 添付ファイル情報のテキスト化 (TS attachmentText parity)
pub fn attachment_text(file_type: Option<&str>, comment: Option<&str>) -> Option<String> {
    match (file_type, comment) {
        (Some(t), Some(c)) if !c.trim().is_empty() => Some(format!("{t} ({c})")),
        (Some(t), _) => Some(t.to_string()),
        (None, Some(c)) if !c.trim().is_empty() => Some(c.to_string()),
        _ => None,
    }
}

pub fn is_image_attachment(file_type: Option<&str>) -> bool {
    file_type.is_some_and(|t| t.starts_with("image/"))
}

/// 散策ノートのユーザー向けテキスト構築用コンテキストテキスト (TS timelineContextText parity)
pub fn timeline_context_text(
    local_only: bool,
    visibility: Option<&str>,
    text: Option<&str>,
) -> Option<String> {
    super::note_context::context_note_text(local_only, visibility, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_decision_basic() {
        let obj = serde_json::json!({
            "reactions": [{"index": 0, "emoji": "👍"}, {"index": 99, "emoji": "❌"}],
            "bookmarks": [{"index": 1}, {"index": 1}, {"index": 99}],
            "renote": {"index": 2, "text": " いい話 "},
            "follow": {"index": 0},
            "reply": {"index": 1, "text": "いいですね", "delta": 1, "reaction": "❤️"},
            "post": {"text": "独り言", "poll": {"choices": ["a", "b", "a"], "multiple": true}}
        });
        let d = parse_wander_decision(&obj, 3);
        assert_eq!(d.reactions.len(), 1);
        assert_eq!(d.bookmarks, vec![1]);
        assert_eq!(d.renote.as_ref().map(|r| r.index), Some(2));
        assert_eq!(
            d.renote.as_ref().and_then(|r| r.text.as_deref()),
            Some("いい話")
        );
        assert_eq!(d.follow, Some(0));
        assert!(d.reply.is_some());
        let post = d.post.unwrap();
        let poll = post.poll.unwrap();
        assert_eq!(poll.choices.len(), 2); // dedupe "a"
        assert!(poll.multiple);
    }

    #[test]
    fn parse_decision_dedupes_and_accepts_shorthands() {
        let obj = serde_json::json!({
            "reactions": [
                {"index": 0, "emoji": "👍"},
                {"index": 0, "emoji": "❤️"},
                {"index": 5, "emoji": "😺"}
            ],
            "bookmarks": [1, 2, 2, -1, 99],
            "renote": {"index": 1, "text": "   "},
            "follow": 0
        });
        let d = parse_wander_decision(&obj, 3);
        assert_eq!(d.reactions, vec![(0, "👍".to_string())]);
        assert_eq!(d.bookmarks, vec![1, 2]);
        assert_eq!(d.renote.as_ref().map(|r| r.index), Some(1));
        assert_eq!(d.renote.as_ref().and_then(|r| r.text.clone()), None);
        assert_eq!(d.follow, Some(0));

        let out_of_range = serde_json::json!({
            "reactions": [{"index": -1, "emoji": "👍"}],
            "renote": {"index": 9, "text": "x"},
            "follow": 9
        });
        let d = parse_wander_decision(&out_of_range, 0);
        assert!(d.reactions.is_empty());
        assert!(d.renote.is_none());
        assert!(d.follow.is_none());
    }
}
