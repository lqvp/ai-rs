//! conversation-horizon.ts の移植。会話の着地姿勢の評価。

use super::types::ChatHistoryItem;

const TEN_MINUTES_MS: i64 = 10 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HorizonPosture {
    Engage,
    WrapUp,
    ReactPreferred,
    StepBack,
}

pub struct ConversationHorizonMetrics {
    pub consecutive_bot_turns: usize,
    pub user_closing_signal: bool,
    pub user_retraction_signal: bool,
    pub multi_party_ratio: f64,
    pub posture: HorizonPosture,
    pub should_downgrade_visibility: bool,
    pub horizon_notice: Option<String>,
}

fn closing_signal_pattern() -> regex::Regex {
    regex::Regex::new(r"(?i)^(?:おやすみ(?:なさい)?|おつかれ(?:さま|様)?(?:でした)?|ありがとう(?:ございます|ございました)?|ありがと|了解(?:です|しました)?|りょうかい|おけ(?:です)?|おっけー?|ok|thx|thanks|またね|ばいばい|バイバイ|じゃね|じゃあね|ではまた|ほな|お先に|おわり|終わり|そっか|なるほど|わかった|わかりました)[!！。.~〜ー\s]*$").unwrap()
}

fn emoji_only_pattern() -> regex::Regex {
    regex::Regex::new(r"^[\p{Extended_Pictographic}\p{Emoji_Component}\s\u{FE0F}\u{200D}]+$")
        .unwrap()
}

fn retraction_pattern() -> regex::Regex {
    regex::Regex::new(r"(?:やっぱ(?:り)?(?:いいや|大丈夫|だいじょうぶ|なんでもない|何でもない|なし|やめ)|自己解決(?:した|しました)?|(?:送信|入力|書き)?間違えた|誤爆(?:した|しました)?|ミスった|なかったことに)").unwrap()
}

fn explicit_question_pattern() -> regex::Regex {
    regex::Regex::new(r"[?？]|教えて|調べて|って何|とは$|どう(?:思う|すれば|したら|やって)")
        .unwrap()
}

pub fn is_user_retraction_text(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 80 {
        return false;
    }
    retraction_pattern().is_match(trimmed)
}

pub fn is_user_closing_text(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 28 {
        return false;
    }
    if explicit_question_pattern().is_match(trimmed) {
        return false;
    }
    closing_signal_pattern().is_match(trimmed) || emoji_only_pattern().is_match(trimmed)
}

fn visibility_rank(visibility: &str) -> i64 {
    match visibility {
        "public" => 0,
        "home" => 1,
        "followers" => 2,
        _ => 3,
    }
}

/// 公開リプの home 格下げ (TS computeSafeReplyVisibility parity)
pub fn compute_safe_reply_visibility(
    parent_visibility: Option<&str>,
    downgrade_public_to_home: bool,
) -> Option<String> {
    let parent = parent_visibility?;
    if !downgrade_public_to_home {
        return Some(parent.to_string());
    }
    if visibility_rank(parent) < visibility_rank("home") {
        Some("home".to_string())
    } else {
        Some(parent.to_string())
    }
}

pub struct HorizonParams<'a> {
    pub history: Option<&'a [ChatHistoryItem]>,
    pub owner_user_id: Option<&'a str>,
    pub current_text: &'a str,
    pub is_direct_mention: bool,
    pub is_chat: bool,
    pub now_ms: i64,
    pub downgrade_public_after_turns: Option<usize>,
}

/// 会話着地姿勢の評価 (TS evaluateConversationHorizon parity)
pub fn evaluate_conversation_horizon(params: &HorizonParams) -> ConversationHorizonMetrics {
    let now_ms = params.now_ms;
    let history = params.history.unwrap_or(&[]);
    let downgrade_threshold = params.downgrade_public_after_turns.unwrap_or(3);

    let recent_window: Vec<&ChatHistoryItem> = history
        .iter()
        .filter(|item| {
            item.at
                .map(|at| now_ms - at <= TEN_MINUTES_MS)
                .unwrap_or(true)
        })
        .collect();
    let consecutive_bot_turns = recent_window
        .iter()
        .filter(|item| item.role == "model")
        .count();
    let total_bot_turns = history.iter().filter(|item| item.role == "model").count();

    let user_items: Vec<&ChatHistoryItem> = history
        .iter()
        .filter(|item| {
            item.role == "user" && item.context_only != Some(true) && item.speaker_user_id.is_some()
        })
        .collect();
    let non_owner_count = match params.owner_user_id {
        Some(owner) => user_items
            .iter()
            .filter(|item| item.speaker_user_id.as_deref() != Some(owner))
            .count(),
        None => 0,
    };
    let multi_party_ratio = if !user_items.is_empty() {
        non_owner_count as f64 / user_items.len() as f64
    } else {
        0.0
    };

    let user_retraction_signal = is_user_retraction_text(params.current_text);
    let user_closing_signal = is_user_closing_text(params.current_text);
    let has_explicit_question = explicit_question_pattern().is_match(params.current_text.trim());

    let mut posture = HorizonPosture::Engage;
    let mut horizon_notice: Option<String> = None;

    if user_retraction_signal && !has_explicit_question {
        posture = HorizonPosture::ReactPreferred;
        horizon_notice = Some(
            "ユーザーは直前の発言を取り消し・自己解決しています。長文で掘り下げず、[[REACT_ONLY]] または短い優しい相槌1文だけで静かに流してください。"
                .to_string(),
        );
    } else if !params.is_chat
        && !params.is_direct_mention
        && !has_explicit_question
        && multi_party_ratio >= 0.4
        && user_items.len() >= 3
    {
        posture = HorizonPosture::StepBack;
        horizon_notice = Some(
            "スレッド内で複数ユーザー同士の会話が進行しています。直接呼び出されていないため割り込まず、[[IGNORE]] または [[REACT_ONLY]] で静かに身を引くことを優先してください。"
                .to_string(),
        );
    } else if user_closing_signal && !has_explicit_question && total_bot_turns >= 1 {
        posture = HorizonPosture::ReactPreferred;
        horizon_notice = Some(
            "ユーザーの発言は会話の締めくくり・短い相槌です。新しい質問を投げず、[[REACT_ONLY]] で気持ちよく閉じるか、一言だけの短い挨拶で終えてください。"
                .to_string(),
        );
    } else if consecutive_bot_turns >= 5 && !has_explicit_question {
        posture = HorizonPosture::WrapUp;
        horizon_notice = Some(
            "連続した雑談が長く続いています。無理に新しい質問で会話を引き伸ばさず、相手が切り上げやすい自然な結び方を心がけてください。"
                .to_string(),
        );
    }

    let should_downgrade_visibility = !params.is_chat && total_bot_turns >= downgrade_threshold;

    ConversationHorizonMetrics {
        consecutive_bot_turns,
        user_closing_signal,
        user_retraction_signal,
        multi_party_ratio,
        posture,
        should_downgrade_visibility,
        horizon_notice,
    }
}
