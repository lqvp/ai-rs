//! 日本語テキスト正規化。TS 版 `src/utils/japanese.ts` / `includes.ts` の移植。

pub(crate) const KANA_MAP: &[(&str, &str)] = &[
    ("ガ", "ｶﾞ"),
    ("ギ", "ｷﾞ"),
    ("グ", "ｸﾞ"),
    ("ゲ", "ｹﾞ"),
    ("ゴ", "ｺﾞ"),
    ("ザ", "ｻﾞ"),
    ("ジ", "ｼﾞ"),
    ("ズ", "ｽﾞ"),
    ("ゼ", "ｾﾞ"),
    ("ゾ", "ｿﾞ"),
    ("ダ", "ﾀﾞ"),
    ("ヂ", "ﾁﾞ"),
    ("ヅ", "ﾂﾞ"),
    ("デ", "ﾃﾞ"),
    ("ド", "ﾄﾞ"),
    ("バ", "ﾊﾞ"),
    ("ビ", "ﾋﾞ"),
    ("ブ", "ﾌﾞ"),
    ("ベ", "ﾍﾞ"),
    ("ボ", "ﾎﾞ"),
    ("パ", "ﾊﾟ"),
    ("ピ", "ﾋﾟ"),
    ("プ", "ﾌﾟ"),
    ("ペ", "ﾍﾟ"),
    ("ポ", "ﾎﾟ"),
    ("ヴ", "ｳﾞ"),
    ("ヷ", "ﾜﾞ"),
    ("ヺ", "ｦﾞ"),
    ("ア", "ｱ"),
    ("イ", "ｲ"),
    ("ウ", "ｳ"),
    ("エ", "ｴ"),
    ("オ", "ｵ"),
    ("カ", "ｶ"),
    ("キ", "ｷ"),
    ("ク", "ｸ"),
    ("ケ", "ｹ"),
    ("コ", "ｺ"),
    ("サ", "ｻ"),
    ("シ", "ｼ"),
    ("ス", "ｽ"),
    ("セ", "ｾ"),
    ("ソ", "ｿ"),
    ("タ", "ﾀ"),
    ("チ", "ﾁ"),
    ("ツ", "ﾂ"),
    ("テ", "ﾃ"),
    ("ト", "ﾄ"),
    ("ナ", "ﾅ"),
    ("ニ", "ﾆ"),
    ("ヌ", "ﾇ"),
    ("ネ", "ﾈ"),
    ("ノ", "ﾉ"),
    ("ハ", "ﾊ"),
    ("ヒ", "ﾋ"),
    ("フ", "ﾌ"),
    ("ヘ", "ﾍ"),
    ("ホ", "ﾎ"),
    ("マ", "ﾏ"),
    ("ミ", "ﾐ"),
    ("ム", "ﾑ"),
    ("メ", "ﾒ"),
    ("モ", "ﾓ"),
    ("ヤ", "ﾔ"),
    ("ユ", "ﾕ"),
    ("ヨ", "ﾖ"),
    ("ラ", "ﾗ"),
    ("リ", "ﾘ"),
    ("ル", "ﾙ"),
    ("レ", "ﾚ"),
    ("ロ", "ﾛ"),
    ("ワ", "ﾜ"),
    ("ヲ", "ｦ"),
    ("ン", "ﾝ"),
    ("ァ", "ｧ"),
    ("ィ", "ｨ"),
    ("ゥ", "ｩ"),
    ("ェ", "ｪ"),
    ("ォ", "ｫ"),
    ("ッ", "ｯ"),
    ("ャ", "ｬ"),
    ("ュ", "ｭ"),
    ("ョ", "ｮ"),
    ("ー", "ｰ"),
];

/// カタカナをひらがなに変換 (U+30A1-U+30F6 を -0x60)。
pub fn katakana_to_hiragana(s: &str) -> String {
    s.chars()
        .map(|c| {
            let code = c as u32;
            if (0x30a1..=0x30f6).contains(&code) {
                char::from_u32(code - 0x60).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

/// 半角カタカナを全角カタカナに変換 (TS 版 hankakuToZenkaku)。
/// 濁点結合 (ｶﾞ → ガ) を先に処理する。
pub fn hankaku_to_zenkaku(s: &str) -> String {
    // 逆引き: hankaku -> zenkaku。2文字の半角 (濁点付き) を優先。
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        // 2 文字の半角パターンを先に試す
        if i + 1 < chars.len() {
            let two: String = chars[i..=i + 1].iter().collect();
            if let Some((zen, _)) = KANA_MAP.iter().find(|(_, han)| *han == two) {
                out.push_str(zen);
                i += 2;
                continue;
            }
        }
        let one: String = chars[i].to_string();
        if let Some((zen, _)) = KANA_MAP.iter().find(|(_, han)| *han == one) {
            out.push_str(zen);
        } else {
            out.push(chars[i]);
        }
        i += 1;
    }
    out
}

/// TS 版 includes: 半角→全角・カタカナ→ひらがな・小文字化してから部分一致。
pub fn includes_normalized(text: &str, words: &[&str]) -> bool {
    let normalized = katakana_to_hiragana(&hankaku_to_zenkaku(text)).to_lowercase();
    words.iter().any(|w| {
        let word = katakana_to_hiragana(w).to_lowercase();
        normalized.contains(&word)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn katakana_becomes_hiragana() {
        assert_eq!(katakana_to_hiragana("オミクジ"), "おみくじ");
        assert_eq!(katakana_to_hiragana("ウラナイ"), "うらない");
    }

    #[test]
    fn hankaku_becomes_zenkaku() {
        assert_eq!(hankaku_to_zenkaku("ｳﾗﾅｲ"), "ウラナイ");
        assert_eq!(hankaku_to_zenkaku("ｶﾞ"), "ガ");
    }

    #[test]
    fn includes_normalizes() {
        assert!(includes_normalized("おみくじ引きたい", &["おみくじ"]));
        assert!(includes_normalized("オミクジ", &["おみくじ"]));
        assert!(includes_normalized("ｵﾐｸｼﾞ", &["おみくじ"]));
        // fortune は「うらな」でマッチする (カタカナでも)
        assert!(includes_normalized("ウラナイして", &["うらな"]));
        assert!(!includes_normalized("全然関係ない", &["おみくじ"]));
    }
}
