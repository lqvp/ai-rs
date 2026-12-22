//! emoji-react モジュール。TS 版 `src/modules/emoji-react/index.ts` の移植。
//! homeTimeline のノートに自動でリアクションする。

use ai_core::{Friend, InstallOutcome, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};

const MAX_NOTE_AGE_MS: i64 = 60 * 60 * 1_000;
const RATE_LIMIT_WINDOW_MS: i64 = 60 * 60 * 1_000;
const MAX_REACTIONS_PER_HOUR: usize = 6;
const RECENT_EMOJI_WINDOW: usize = 3;
const SKIP_PROBABILITY: f64 = 0.7;
const MIN_REACTION_DELAY_MS: u64 = 2_000;
const MAX_REACTION_DELAY_MS: u64 = 15_000;

pub struct EmojiReactModule;

impl EmojiReactModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

/// テキスト中のカスタム絵文字 `:name:` を抽出 (TS 版の正規表現相当)。
/// `(?<=^|\s):([a-zA-Z0-9_+-]+?):(?=\s|$)` — 空白または先頭/終端に囲まれたもののみ。
fn extract_custom_emojis(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let at_boundary = i == 0 || chars[i - 1].is_whitespace();
        if at_boundary && chars[i] == ':' {
            // 閉じコロンを探す
            let mut j = i + 1;
            let mut name = String::new();
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '+' | '-'))
            {
                name.push(chars[j]);
                j += 1;
            }
            let closed = j < chars.len() && chars[j] == ':' && !name.is_empty();
            let end_boundary =
                j + 1 >= chars.len() || chars.get(j + 1).is_some_and(|c| c.is_whitespace());
            if closed && end_boundary {
                out.push(format!(":{name}:"));
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn is_stale(created_at_ms: i64, now_ms: i64) -> bool {
    now_ms.saturating_sub(created_at_ms) > MAX_NOTE_AGE_MS
}

fn is_late_night_jst(now_ms: i64) -> bool {
    use chrono::Timelike;
    chrono::DateTime::from_timestamp_millis(now_ms)
        .is_some_and(|dt| dt.with_timezone(&chrono_tz::Asia::Tokyo).hour() < 6)
}

fn skip_by_chance(roll: f64) -> bool {
    roll < SKIP_PROBABILITY
}

fn is_rate_limited(now_ms: i64, reaction_times_ms: &[i64]) -> bool {
    let cutoff = now_ms.saturating_sub(RATE_LIMIT_WINDOW_MS);
    reaction_times_ms.iter().filter(|&&t| t >= cutoff).count() >= MAX_REACTIONS_PER_HOUR
}

fn is_recently_used(emoji: &str, recent_emojis: &[String]) -> bool {
    recent_emojis
        .iter()
        .rev()
        .take(RECENT_EMOJI_WINDOW)
        .any(|e| e == emoji)
}

fn reaction_delay_ms(roll: f64) -> u64 {
    let clamped = roll.clamp(0.0, 1.0);
    let span = MAX_REACTION_DELAY_MS - MIN_REACTION_DELAY_MS;
    MIN_REACTION_DELAY_MS + (span as f64 * clamped).round() as u64
}

fn janken_counter(emoji: &str) -> Option<&'static str> {
    let normalized: String = emoji
        .chars()
        .filter(|c| *c != '\u{fe0f}' && !matches!(c, '\u{1f3fb}'..='\u{1f3ff}'))
        .collect();
    match normalized.as_str() {
        "✊" => Some("🖐"),
        "✌" => Some("✊"),
        "🖐" | "✋" => Some("✌"),
        _ => None,
    }
}

fn react(
    ctx: &ModuleContext,
    note_id: &str,
    reaction: &str,
    immediate: bool,
    history: Arc<Mutex<ReactionHistory>>,
    reservation_id: u64,
    now_ms: i64,
) {
    let delay_ms = if immediate {
        0
    } else {
        reaction_delay_ms(rand::random::<f64>())
    };
    let api = ctx.runtime.api.clone();
    let note_id = note_id.to_string();
    let reaction = reaction.to_string();
    ctx.spawn(async move {
        if delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
        let r = ai_misskey::Reaction::parse(&reaction);
        match api.create_reaction(&note_id, &r).await {
            Ok(()) => {
                if let Ok(mut h) = history.lock() {
                    h.complete(reservation_id, now_ms, &reaction);
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "emoji-react failed");
                // 失敗した予約だけを取り消し、成功済みの履歴は変えない
                if let Ok(mut h) = history.lock() {
                    h.cancel(reservation_id);
                }
            }
        }
    });
}

#[derive(Debug, PartialEq)]
struct PendingReservation {
    id: u64,
    at_ms: i64,
    emoji: String,
}

#[derive(Default)]
struct ReactionHistory {
    successful_times_ms: Vec<i64>,
    /// 完了済みの直近絵文字。予約ID順で並べ、未完了の予約と統合して直近3件を判定する。
    recent_emojis: Vec<(u64, String)>,
    pending: Vec<PendingReservation>,
    next_id: u64,
}

impl ReactionHistory {
    fn try_reserve(
        &mut self,
        reaction: &str,
        immediate: bool,
        now_ms: i64,
        roll: f64,
    ) -> Option<u64> {
        let cutoff = now_ms.saturating_sub(RATE_LIMIT_WINDOW_MS);
        self.successful_times_ms.retain(|&t| t >= cutoff);
        self.pending.retain(|p| p.at_ms >= cutoff);
        let mut active_times = self.successful_times_ms.clone();
        active_times.extend(self.pending.iter().map(|p| p.at_ms));
        if is_rate_limited(now_ms, &active_times) {
            return None;
        }
        // じゃんけん連鎖の即時返しはゲームの応答なのでスキップ抽選の対象外
        if !immediate && skip_by_chance(roll) {
            return None;
        }
        // じゃんけん連鎖の即時返しは同じ絵文字を続けるため例外にする
        let mut recent_with_pending = self.recent_emojis.clone();
        recent_with_pending.extend(self.pending.iter().map(|p| (p.id, p.emoji.clone())));
        recent_with_pending.sort_by_key(|(id, _)| *id);
        let recent: Vec<String> = recent_with_pending
            .into_iter()
            .map(|(_, emoji)| emoji)
            .collect();
        if !immediate && is_recently_used(reaction, &recent) {
            return None;
        }
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        self.pending.push(PendingReservation {
            id,
            at_ms: now_ms,
            emoji: reaction.to_string(),
        });
        Some(id)
    }

    fn complete(&mut self, id: u64, now_ms: i64, reaction: &str) {
        self.pending.retain(|p| p.id != id);
        self.successful_times_ms.push(now_ms);
        self.recent_emojis.push((id, reaction.to_string()));
        self.recent_emojis.sort_by_key(|(id, _)| *id);
        // 古い予約が後から完了しても直近3件の判定に影響しないよう、余裕を持って保持する。
        while self.recent_emojis.len() > 64 {
            self.recent_emojis.remove(0);
        }
    }

    fn cancel(&mut self, id: u64) {
        self.pending.retain(|p| p.id != id);
    }
}

fn try_react(
    history: &Arc<Mutex<ReactionHistory>>,
    ctx: &ModuleContext,
    note_id: &str,
    reaction: &str,
    immediate: bool,
    now_ms: i64,
) {
    let Ok(mut h) = history.lock() else {
        return;
    };
    let Some(reservation_id) = h.try_reserve(reaction, immediate, now_ms, rand::random::<f64>())
    else {
        return;
    };
    drop(h);
    react(
        ctx,
        note_id,
        reaction,
        immediate,
        Arc::clone(history),
        reservation_id,
        now_ms,
    );
}

#[async_trait]
impl Module for EmojiReactModule {
    fn name(&self) -> &'static str {
        "emoji-react"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        let wander_enabled = ctx
            .runtime
            .config
            .aichat_wander()
            .and_then(|w| w.enabled)
            .unwrap_or(false);
        let guardrails = ctx.runtime.config.aichat_guardrails();
        let dry_run = guardrails.and_then(|g| g.dry_run).unwrap_or(false);
        let reaction_feature = guardrails
            .and_then(|g| g.features.as_ref())
            .and_then(|v| v.as_table())
            .and_then(|t| t.get("wanderReaction"))
            .and_then(toml::Value::as_bool)
            .unwrap_or(true);
        if wander_enabled
            && reaction_feature
            && !dry_run
            && crate::aichat::aichat_install_enabled(&ctx.runtime.config)
        {
            tracing::info!(
                "[aichat.wander] が有効なため emoji-react の自動リアクションは開始しません"
            );
            return Ok(InstallOutcome::Disabled);
        }

        let mut conn = ctx
            .runtime
            .stream
            .use_shared_connection("homeTimeline")
            .await;

        let task_ctx = ctx.clone();
        ctx.spawn(async move {
            let history = Arc::new(Mutex::new(ReactionHistory::default()));
            while let Some(event) = conn.recv().await {
                if event.event_type != "note" {
                    continue;
                }
                let body = &event.body;

                // リプライ・メンションっぽいもの・自分は除外 (TS 版と同じ)
                if body.get("reply").is_some_and(|v| !v.is_null()) {
                    continue;
                }
                let Some(text) = body.get("text").and_then(|v| v.as_str()) else {
                    continue;
                };
                if text.contains('@') {
                    continue;
                }
                let Some(user_id) = body.get("userId").and_then(|v| v.as_str()) else {
                    continue;
                };
                // 自分の投稿は除外 (TS 版 `note.userId === this.ai.account.id`)
                if Some(user_id) == task_ctx.runtime.self_user_id.as_deref() {
                    continue;
                }
                let Some(note_id) = body.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };

                let now_ms = chrono::Utc::now().timestamp_millis();
                if is_late_night_jst(now_ms) {
                    continue;
                }
                let created_at_ms = body
                    .get("createdAt")
                    .and_then(|v| v.as_str())
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.timestamp_millis());
                if created_at_ms.is_some_and(|t| is_stale(t, now_ms)) {
                    continue;
                }

                // リアクション設定チェック (reaction-config と同じキーを読む)
                let enabled = match Friend::load(&task_ctx.runtime.store, user_id).await {
                    Ok(Some(mut friend)) => {
                        crate::reaction_config::is_reaction_enabled(&mut friend).await
                    }
                    // friend が存在しない場合はデフォルトで有効 (TS 版 shouldReaction)
                    _ => true,
                };
                if !enabled {
                    continue;
                }

                // カスタム絵文字の厳密な検出。複数種類ある場合はキャンセル
                let custom = extract_custom_emojis(text);
                if !custom.is_empty() {
                    if !custom.iter().all(|e| e == &custom[0]) {
                        continue;
                    }
                    tracing::info!("custom emoji detected - {}", custom[0]);
                    try_react(&history, &task_ctx, note_id, &custom[0], false, now_ms);
                    continue;
                }

                // unicode 絵文字の検出 (twemoji-parser 相当)。
                // grapheme 単位で分割し emojis::lookup で判定する
                // (ZWJ 連結やバリエーションセレクタも grapheme としてまとめられる)。
                use unicode_segmentation::UnicodeSegmentation;
                let emojis: Vec<String> = text
                    .graphemes(true)
                    .filter(|g| emojis::get(g).is_some())
                    .map(std::string::ToString::to_string)
                    .collect();
                if !emojis.is_empty() {
                    if !emojis.iter().all(|e| e == &emojis[0]) {
                        continue;
                    }
                    let reaction = emojis[0].clone();
                    tracing::info!("emoji detected - {reaction}");

                    // じゃんけん連鎖 (TS 版の special cases)
                    if let Some(counter) = janken_counter(&reaction) {
                        try_react(&history, &task_ctx, note_id, counter, true, now_ms);
                        continue;
                    }
                    try_react(&history, &task_ctx, note_id, &reaction, false, now_ms);
                    continue;
                }

                // 食べ物・動物キーワード (正規化 includes)
                let rules: &[(&[&str], &str)] = &[
                    (&["ぴざ"], "🍕"),
                    (&["ぷりん"], "🍮"),
                    (&["寿司", "sushi"], "🍣"),
                    (&["らーめん", "ramen"], "🍜"),
                    (&["かれー", "curry"], "🍛"),
                    (&["はんばーがー", "hamburger"], "🍔"),
                    (&["ほっとけーき", "hotcake"], "🥞"),
                    (&["ぱすた", "pasta"], "🍝"),
                    (&["けーき", "cake"], "🍰"),
                    (&["たこ", "octopus"], "🐙"),
                    (&["ねこ", "cat"], "😺"),
                    (&["いぬ", "dog"], "🐶"),
                ];
                let mut matched = false;
                for (words, emoji) in rules {
                    // 「すし」は完全一致のみ (TS 版 `note.text === 'すし'`)
                    if *words == ["寿司", "sushi"] && text == "すし" {
                        try_react(&history, &task_ctx, note_id, emoji, false, now_ms);
                        matched = true;
                        break;
                    }
                    if crate::util::msg_includes(text, words) {
                        try_react(&history, &task_ctx, note_id, emoji, false, now_ms);
                        matched = true;
                        break;
                    }
                }
                if matched {
                    continue;
                }

                // bot の名前に反応
                let names = task_ctx.runtime.config.bot.names.clone();
                if !names.is_empty() {
                    let refs: Vec<&str> = names.iter().map(std::string::String::as_str).collect();
                    if crate::util::msg_includes(text, &refs) {
                        try_react(&history, &task_ctx, note_id, "🙌", false, now_ms);
                    }
                }
            }
        });

        Ok(InstallOutcome::Active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_emoji_extraction() {
        assert_eq!(extract_custom_emojis(":supi:"), vec![":supi:"]);
        assert_eq!(
            extract_custom_emojis("hi :ablobcat: there"),
            vec![":ablobcat:"]
        );
        // 空白に囲まれていないものは検出しない
        assert_eq!(
            extract_custom_emojis("x:supi:"),
            [] as [std::string::String; 0]
        );
        // 連続したもの
        assert_eq!(extract_custom_emojis(":a: :a:"), vec![":a:", ":a:"]);
    }

    #[test]
    fn stale_notes_are_skipped() {
        let now = 1_800_000_000_000;
        assert!(!is_stale(now, now));
        assert!(!is_stale(now - MAX_NOTE_AGE_MS, now));
        assert!(is_stale(now - MAX_NOTE_AGE_MS - 1, now));
        assert!(!is_stale(now + 1_000, now));
    }

    #[test]
    fn late_night_jst_is_skipped() {
        let midnight_jst = chrono::DateTime::parse_from_rfc3339("2025-12-31T15:00:00Z")
            .expect("valid timestamp")
            .timestamp_millis();
        assert!(is_late_night_jst(midnight_jst));
        assert!(is_late_night_jst(
            midnight_jst + 5 * 3_600_000 + 59 * 60_000
        ));
        assert!(!is_late_night_jst(midnight_jst + 6 * 3_600_000));
        assert!(!is_late_night_jst(midnight_jst - 3_600_000));
    }

    #[test]
    fn random_skip_threshold() {
        assert!(skip_by_chance(0.0));
        assert!(skip_by_chance(0.69));
        assert!(!skip_by_chance(0.7));
        assert!(!skip_by_chance(0.99));
    }

    #[test]
    fn rate_limit_after_six_in_hour() {
        let now = 1_800_000_000_000;
        let five: Vec<i64> = (1..=5).map(|i| now - i * 1_000).collect();
        assert!(!is_rate_limited(now, &five));
        let six: Vec<i64> = (1..=6).map(|i| now - i * 1_000).collect();
        assert!(is_rate_limited(now, &six));
        let seven: Vec<i64> = (1..=7).map(|i| now - i * 1_000).collect();
        assert!(is_rate_limited(now, &seven));
        let old: Vec<i64> = (0..7)
            .map(|i| now - RATE_LIMIT_WINDOW_MS - 1 - i * 1_000)
            .collect();
        assert!(!is_rate_limited(now, &old));
    }

    #[test]
    fn recently_used_emoji_is_skipped() {
        let recent = vec![
            "🍕".to_string(),
            "🍮".to_string(),
            "🍣".to_string(),
            "🍜".to_string(),
        ];
        assert!(is_recently_used("🍣", &recent));
        assert!(is_recently_used("🍜", &recent));
        // 直近3回より前のものは対象外
        assert!(!is_recently_used("🍕", &recent));
        assert!(!is_recently_used("🍕", &[]));
    }

    #[test]
    fn reaction_delay_is_between_two_and_fifteen_seconds() {
        assert_eq!(reaction_delay_ms(0.0), 2_000);
        assert_eq!(reaction_delay_ms(0.5), 8_500);
        assert_eq!(reaction_delay_ms(1.0), 15_000);
        assert_eq!(reaction_delay_ms(-1.0), 2_000);
        assert_eq!(reaction_delay_ms(2.0), 15_000);
    }

    #[test]
    fn janken_counter_normalizes_variation_and_skin_tone() {
        assert_eq!(janken_counter("🍕"), None);
        assert_eq!(janken_counter("✊"), Some("🖐"));
        assert_eq!(janken_counter("✌️"), Some("✊"));
        assert_eq!(janken_counter("🖐️"), Some("✌"));
        assert_eq!(janken_counter("✋🏻"), Some("✌"));
    }

    #[test]
    fn immediate_reaction_bypasses_skip_lottery_but_not_rate_limit() {
        let now = 1_800_000_000_000;
        let mut history = ReactionHistory::default();
        let id = history
            .try_reserve("🖐", true, now, 0.0)
            .expect("immediate reserve");
        history.complete(id, now, "🖐");
        let mut full = ReactionHistory {
            successful_times_ms: (0..MAX_REACTIONS_PER_HOUR)
                .map(|i| now - i as i64)
                .collect(),
            ..Default::default()
        };
        assert!(full.try_reserve("✊", true, now, 0.0).is_none());
        // 通常リアクションは抽選に負けると予約しない
        let mut normal = ReactionHistory::default();
        assert!(normal.try_reserve("🍕", false, now, 0.0).is_none());
        assert!(normal.try_reserve("🍕", false, now, 0.99).is_some());
    }

    #[test]
    fn cancel_releases_failed_reservation() {
        let now = 1_800_000_000_000;
        let mut history = ReactionHistory::default();
        let id = history
            .try_reserve("🍕", false, now, 0.99)
            .expect("reserve");
        history.cancel(id);
        assert_eq!(history.successful_times_ms, Vec::<i64>::new());
        assert_eq!(history.recent_emojis, Vec::<(u64, String)>::new());
        assert_eq!(history.pending, Vec::<PendingReservation>::new());
    }

    #[test]
    fn failed_reservation_keeps_successful_history_and_other_reservations() {
        let now = 1_800_000_000_000;
        let mut history = ReactionHistory::default();
        for emoji in ["🍕", "🍮", "🍣"] {
            let id = history
                .try_reserve(emoji, false, now, 0.99)
                .expect("reserve");
            history.complete(id, now, emoji);
        }
        let failed = history
            .try_reserve("🍜", false, now, 0.99)
            .expect("reserve");
        history.cancel(failed);
        let recent: Vec<&str> = history
            .recent_emojis
            .iter()
            .map(|(_, emoji)| emoji.as_str())
            .collect();
        assert_eq!(recent, vec!["🍕", "🍮", "🍣"]);
        assert_eq!(history.successful_times_ms.len(), 3);

        let a = history
            .try_reserve("🖐", true, now, 0.0)
            .expect("immediate a");
        let b = history
            .try_reserve("🖐", true, now, 0.0)
            .expect("immediate b");
        history.complete(b, now, "🖐");
        history.cancel(a);
        assert_eq!(
            history
                .recent_emojis
                .last()
                .map(|(_, emoji)| emoji.as_str()),
            Some("🖐")
        );
        assert_eq!(history.successful_times_ms.len(), 4);
    }

    #[test]
    fn out_of_order_completion_uses_reservation_order_for_recent_window() {
        let now = 1_800_000_000_000;
        let mut history = ReactionHistory::default();
        let pizza = history
            .try_reserve("🍕", false, now, 0.99)
            .expect("reserve pizza");
        let pudding = history
            .try_reserve("🍮", false, now, 0.99)
            .expect("reserve pudding");
        let sushi = history
            .try_reserve("🍣", false, now, 0.99)
            .expect("reserve sushi");
        let noodle = history
            .try_reserve("🍜", false, now, 0.99)
            .expect("reserve noodle");
        // 後発の 🍜 だけが先に成功しても、未完了の 🍕🍮🍣 を含めた
        // 予約ID順の直近3件は 🍮🍣🍜 なので、次の 🍜 はブロックされる。
        history.complete(noodle, now, "🍜");
        assert!(history.try_reserve("🍜", false, now, 0.99).is_none());
        history.complete(pizza, now, "🍕");
        history.complete(pudding, now, "🍮");
        history.complete(sushi, now, "🍣");
        // 古い予約が後から完了しても、予約ID順の直近3件は 🍮🍣🍜 のまま。
        assert!(history.try_reserve("🍜", false, now, 0.99).is_none());
    }

    #[test]
    fn pending_reservation_blocks_same_emoji_until_cancelled() {
        let now = 1_800_000_000_000;
        let mut history = ReactionHistory::default();
        let id = history
            .try_reserve("🍕", false, now, 0.99)
            .expect("reserve");
        assert!(history.try_reserve("🍕", false, now, 0.99).is_none());
        history.cancel(id);
        assert!(history.try_reserve("🍕", false, now, 0.99).is_some());
    }

    #[test]
    fn rate_limit_window_boundary_is_inclusive() {
        let now = 1_800_000_000_000;
        let exactly_one_hour_ago = vec![now - RATE_LIMIT_WINDOW_MS; MAX_REACTIONS_PER_HOUR];
        assert!(is_rate_limited(now, &exactly_one_hour_ago));
    }
}
