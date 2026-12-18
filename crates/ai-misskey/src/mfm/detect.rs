//! `containsMfmSyntax` の移植。設計書 §5.2。
//!
//! TS 版は mfm-js の parse で「text / unicodeEmoji 以外のノード」が存在するかを
//! 見ているが、完全な MFM パーサは scope 外のため、以下の 2 層で近似する:
//!
//! 1. 構文を構成しうる記号の存在チェック (TS 版フォールバック regex と同一)
//! 2. 記号を含まなくてもノードになる構造の検出 (URL・カスタム絵文字 `:name:`)
//!
//! 用途は「ユーザー入力を MFM に埋め込んでよいか」の判定なので、
//! 偽陽性 (escape しすぎ) は安全側であり、近似を許容する。

use regex::Regex;
use std::sync::LazyLock;

/// TS 版 `CONTEXTUAL_MFM_MARKERS` と同一。
static CONTEXTUAL_MFM_MARKERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[#@*_~`\\$\[\]:]").unwrap());

/// URL らしき文字列 (mfm-js の url ノード相当)。
static URL_LIKE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://[^\s]+").unwrap());

/// テキストが MFM として解釈される構文、または周囲と結び付いて構文を作る記号を含むか判定。
pub fn contains_mfm_syntax(text: &str) -> bool {
    if CONTEXTUAL_MFM_MARKERS.is_match(text) {
        return true;
    }
    if URL_LIKE.is_match(text) {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_not_mfm() {
        assert!(!contains_mfm_syntax("こんにちは"));
        assert!(!contains_mfm_syntax("hello world 123"));
        assert!(!contains_mfm_syntax("😀 絵文字だけ"));
    }

    #[test]
    fn markers_are_mfm() {
        assert!(contains_mfm_syntax("#hashtag"));
        assert!(contains_mfm_syntax("@mention"));
        assert!(contains_mfm_syntax("*italic*"));
        assert!(contains_mfm_syntax("$[x2 text]"));
        assert!(contains_mfm_syntax("`code`"));
        assert!(contains_mfm_syntax("a~b"));
        assert!(contains_mfm_syntax("100% [sic]"));
    }

    #[test]
    fn urls_are_mfm() {
        assert!(contains_mfm_syntax("https://example.com を見て"));
        assert!(!contains_mfm_syntax("example.com を見て"));
    }
}
