//! モジュール共通ユーティリティ。

use rand::rand_core::{Infallible, TryRng};

/// 完全に決定論的なシード付き RNG (xorshift128+)。
///
/// 占いなど「同じシードなら再起動後も同じ結果」を要求される用途向け。
/// rand crate の SmallRng はアルゴリズムがバージョン間で変わり得るため、
/// ここではアルゴリズムを自前で固定する。暗号用途には使わない。
pub struct SeededRng {
    state: [u64; 2],
}

impl SeededRng {
    /// 文字列シードから決定論的に初期化 (FNV-1a で 2 レーン展開)。
    pub fn from_seed(seed: &str) -> Self {
        let lane = |prefix: u64| -> u64 {
            let mut hash: u64 = 0xcbf29ce484222325 ^ prefix;
            for b in seed.as_bytes() {
                hash ^= u64::from(*b);
                hash = hash.wrapping_mul(0x100000001b3);
            }
            // splitmix64 で最終攪拌
            hash = hash.wrapping_add(0x9e3779b97f4a7c15);
            hash = (hash ^ (hash >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            hash = (hash ^ (hash >> 27)).wrapping_mul(0x94d049bb133111eb);
            hash ^ (hash >> 31)
        };
        let s0 = lane(0);
        let mut s1 = lane(1);
        if s0 == 0 && s1 == 0 {
            s1 = 1; // xorshift は全零状態を許容しない
        }
        Self { state: [s0, s1] }
    }
}

impl SeededRng {
    fn next_u64_inner(&mut self) -> u64 {
        let mut x = self.state[0];
        let y = self.state[1];
        self.state[0] = y;
        x ^= x << 23;
        self.state[1] = x ^ y ^ (x >> 17) ^ (y >> 26);
        self.state[1].wrapping_add(y)
    }
}

impl TryRng for SeededRng {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        Ok((self.next_u64_inner() >> 32) as u32)
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        Ok(self.next_u64_inner())
    }

    fn try_fill_bytes(&mut self, mut dst: &mut [u8]) -> Result<(), Self::Error> {
        while !dst.is_empty() {
            let bytes = self.next_u64_inner().to_le_bytes();
            let n = dst.len().min(8);
            dst[..n].copy_from_slice(&bytes[..n]);
            dst = &mut dst[n..];
        }
        Ok(())
    }
}

/// TS 版 `services/clock.ts` の todayKey 相当: Asia/Tokyo での `YYYY/MM/DD`。
/// 実行環境の TZ に依存しない。
pub fn today_key() -> String {
    chrono::Utc::now()
        .with_timezone(&chrono_tz::Asia::Tokyo)
        .format("%Y/%m/%d")
        .to_string()
}

/// Asia/Tokyo での現在の年月日時分秒曜日。
pub struct ZonedParts {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 (日) - 6 (土)
    pub weekday: u32,
}

pub fn zoned_parts() -> ZonedParts {
    use chrono::{Datelike, Timelike};
    let now = chrono::Utc::now().with_timezone(&chrono_tz::Asia::Tokyo);
    ZonedParts {
        year: now.year(),
        month: now.month(),
        day: now.day(),
        hour: now.hour(),
        minute: now.minute(),
        second: now.second(),
        weekday: now.weekday().num_days_from_sunday(),
    }
}

/// TS 版 monthDayKey: `MM-DD` 形式 (誕生日比較用)。
pub fn month_day_key() -> String {
    let p = zoned_parts();
    format!("{:02}-{:02}", p.month, p.day)
}

pub fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// TS 版 daysLeftInYear: 当年の残り日数 (当日を含む、TS 挙動に合わせる)。
pub fn days_left_in_year() -> i64 {
    let parts = zoned_parts();
    let total: i64 = if is_leap_year(parts.year) { 366 } else { 365 };
    let jan1 = chrono::NaiveDate::from_ymd_opt(parts.year, 1, 1).unwrap();
    let today = chrono::NaiveDate::from_ymd_opt(parts.year, parts.month, parts.day).unwrap();
    let day_of_year = (today - jan1).num_days();
    total - day_of_year
}

const WEEKDAYS_JA: &[&str] = &["日", "月", "火", "水", "木", "金", "土"];

/// TS 版 formatJapaneseDate: `2026年 12月 19日 (金)` 形式。
pub fn format_japanese_date() -> String {
    let p = zoned_parts();
    format!(
        "{}年 {}月 {}日 ({})",
        p.year, p.month, p.day, WEEKDAYS_JA[p.weekday as usize]
    )
}

/// TS 版 msUntilNextHour: Asia/Tokyo で次に `hour` 時 0 分になるまでのミリ秒。
pub fn ms_until_next_hour(hour: u32) -> u64 {
    use chrono::{Duration, NaiveTime};
    let now_utc = chrono::Utc::now();
    let now = now_utc.with_timezone(&chrono_tz::Asia::Tokyo);
    let today = now.date_naive();
    let target_time = NaiveTime::from_hms_opt(hour, 0, 0).unwrap();
    // 既に過ぎていれば翌日
    let target_date = if now.time() >= target_time {
        today + Duration::days(1)
    } else {
        today
    };
    // ターゲットを JST の日時として UTC に変換
    let target_jst = target_date
        .and_time(target_time)
        .and_local_timezone(chrono_tz::Asia::Tokyo)
        .single()
        .unwrap();
    let diff = target_jst.with_timezone(&chrono::Utc) - now_utc;
    diff.num_milliseconds().max(0) as u64
}

/// TS 版 Message.extractedText の近似: メンションとハッシュタグを除いた本文。
/// オーケストレーターの canonical コマンド判定に使う。
pub fn extracted_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for token in text.split_whitespace() {
        if token.starts_with('@') || token.starts_with('#') {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(token);
    }
    out.trim().to_string()
}

/// Unicode scalar value 数で切り詰める (バイト境界での panic を避ける)。
pub fn truncate_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

/// TS 版 `capabilities/mode.ts` の isOrchestratorEnabled 相当。
///
/// **Phase 7 (aichat 移植) までは常に false を返す**: aichat モジュールが
/// TS capabilities/mode.ts parity — orchestrator.enabled + aichat有効 +
/// OpenAI互換プロバイダ設定の3条件。
pub fn is_orchestrator_enabled(config: &ai_config::Config) -> bool {
    let Some(aichat) = &config.aichat else {
        return false;
    };
    if aichat.enabled == Some(false) {
        return false;
    }
    let orchestrator_on = aichat.orchestrator.as_ref().and_then(|o| o.enabled) == Some(true);
    if !orchestrator_on {
        return false;
    }
    // OpenAI 互換プロバイダの鍵またはベースURLがあるか
    let Some(openai) = config.llm_openai() else {
        return false;
    };
    let non_empty = |v: &Option<String>| v.as_ref().is_some_and(|s| !s.trim().is_empty());
    non_empty(&openai.api_key) || non_empty(&openai.base_url)
}

pub fn is_full_orchestrator_mode(config: &ai_config::Config) -> bool {
    if !is_orchestrator_enabled(config) {
        return false;
    }
    config.aichat_orchestrator().and_then(|o| o.mode) == Some(ai_config::OrchestratorMode::Full)
}

/// オーケストレーター有効時、canonical コマンドでなければ mention フックを通さない
/// (TS 版各モジュール冒頭のガード)。
pub fn passes_orchestrator_gate(
    config: &ai_config::Config,
    extracted: &str,
    canonical: bool,
) -> bool {
    if is_full_orchestrator_mode(config) {
        return false;
    }
    if is_orchestrator_enabled(config) && !canonical {
        let _ = extracted;
        return false;
    }
    true
}

/// メンションへの返信投稿。TS 版 Message.reply の visibility 継承ルール:
/// 返信は元ノートの visibility / visibleUserIds を継承する
/// (specified など公開範囲が狭いノートへの返信が届かない事故を防ぐ)。
pub async fn reply_note(
    ctx: &ai_core::ModuleContext,
    msg: &ai_core::Message,
    text: String,
    cw: Option<String>,
) -> Result<ai_misskey::Note, ai_misskey::ApiError> {
    let visible_user_ids = if msg.visible_user_ids.is_empty() {
        None
    } else {
        Some(msg.visible_user_ids.clone())
    };
    let mut extra = serde_json::Map::new();
    if let Some(ids) = visible_user_ids {
        extra.insert(
            "visibleUserIds".to_string(),
            serde_json::Value::Array(ids.into_iter().map(serde_json::Value::String).collect()),
        );
    }
    ctx.runtime
        .api
        .create_note(ai_misskey::CreateNote {
            text: Some(text),
            cw,
            reply_id: Some(msg.id.clone()),
            visibility: msg.visibility.clone(),
            extra,
            ..Default::default()
        })
        .await
}

/// 正規化つき includes (TS 版 msg.includes 相当)。
/// 半角→全角・カタカナ→ひらがな・小文字化してから部分一致する。
pub fn msg_includes(text: &str, words: &[&str]) -> bool {
    ai_core::text::includes_normalized(text, words)
}

/// reply_note に追加パラメータ (renoteId 等) を flatten で載せる版。
pub async fn reply_note_with(
    ctx: &ai_core::ModuleContext,
    msg: &ai_core::Message,
    text: String,
    extra: Option<serde_json::Value>,
) -> Result<ai_misskey::Note, ai_misskey::ApiError> {
    let visible_user_ids = if msg.visible_user_ids.is_empty() {
        None
    } else {
        Some(msg.visible_user_ids.clone())
    };
    let mut extra_map = extra
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    if let Some(ids) = visible_user_ids {
        extra_map.insert(
            "visibleUserIds".to_string(),
            serde_json::to_value(ids).unwrap_or_default(),
        );
    }
    let note = ai_misskey::CreateNote {
        text: Some(text),
        reply_id: Some(msg.id.clone()),
        visibility: msg.visibility.clone(),
        extra: extra_map,
        ..Default::default()
    };
    ctx.runtime.api.create_note(note).await
}

/// TS 版 `utils/or.ts` の denoise。余分な部分を取り除く。
fn denoise(text: &str, word: &str) -> String {
    let mut text = text.trim().to_string();

    if text.starts_with('@') {
        // 先頭のメンションを除去
        let stripped = text.trim_start_matches('@');
        let mut end = 0;
        for (i, c) in stripped.char_indices() {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                end = i + c.len_utf8();
            } else {
                break;
            }
        }
        text = stripped[end..].trim().to_string();
    }

    let strip_once = |t: &str, word: &str| {
        let mut t = t.to_string();
        while t.ends_with('！') || t.ends_with('!') {
            t.pop();
        }
        while t.ends_with('っ') {
            t.pop();
        }
        // 末尾の ー を除去。ただし期待ワードが ー で終わる場合は後で付け戻す
        while t.ends_with('ー') {
            t.pop();
        }
        if word.ends_with('ー') {
            t.push('ー');
        }
        if let Some(x) = t.strip_suffix('。') {
            t = x.to_string();
        }
        if let Some(x) = t.strip_suffix("です") {
            t = x.to_string();
        }
        while t.ends_with('.') || t.ends_with('…') {
            t.pop();
        }
        while t.ends_with('♪') || t.ends_with('♥') {
            t.pop();
        }
        if let Some(x) = t.strip_prefix('藍') {
            t = x.to_string();
        }
        if let Some(x) = t.strip_prefix("ちゃん") {
            t = x.to_string();
        }
        while t.ends_with('、') {
            t.pop();
        }
        t
    };

    let mut before = String::new();
    let mut after = text;
    while before != after {
        before = after.clone();
        after = strip_once(&after, word);
    }
    after
}

/// TS 版 `utils/or.ts` 相当。文字列マッチのみサポートし、
/// 正規化 (カタカナ→ひらがな・半角→全角) のうえで完全一致または denoise 後一致を見る。
pub fn or_match(text: &str, words: &[&str]) -> bool {
    // TS 版 or.ts と同じ変換順: 半角→全角を先に行い、その後カタカナ→ひらがな。
    // 逆順だと半角カタカナが全角カタカナに戻ってしまいひらがな化されない
    let normalized = ai_core::text::katakana_to_hiragana(&ai_core::text::hankaku_to_zenkaku(text));
    words.iter().any(|word| {
        let w = ai_core::text::katakana_to_hiragana(word);
        normalized == w || denoise(&normalized, &w) == w
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::RngExt;

    #[test]
    fn seeded_rng_is_deterministic() {
        let mut a = SeededRng::from_seed("2026/12/19@user1");
        let mut b = SeededRng::from_seed("2026/12/19@user1");
        for _ in 0..100 {
            assert_eq!(a.try_next_u64().unwrap(), b.try_next_u64().unwrap());
        }
    }

    #[test]
    fn seeded_rng_differs_by_seed() {
        let mut a = SeededRng::from_seed("2026/12/19@user1");
        let mut b = SeededRng::from_seed("2026/12/19@user2");
        assert_ne!(a.try_next_u64().unwrap(), b.try_next_u64().unwrap());
    }

    #[test]
    fn seeded_rng_works_with_rand() {
        let mut rng = SeededRng::from_seed("test");
        let v: usize = rng.random_range(0..100);
        assert!(v < 100);
    }

    #[test]
    fn extracted_text_strips_mentions_and_hashtags() {
        assert_eq!(extracted_text("@ai 2d6振って #game"), "2d6振って");
        assert_eq!(extracted_text("占い"), "占い");
    }

    #[test]
    fn today_key_format() {
        let key = today_key();
        assert_eq!(key.len(), 10);
        assert_eq!(&key[4..5], "/");
    }
}
