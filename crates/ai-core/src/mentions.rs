//! 先頭メンション解析。TS 版 `src/utils/mentions.ts` の移植。
//! mention / reply イベントの二重処理防止に使う (TS 版 ai.ts のロジック)。

/// テキスト先頭の連続するメンションを解析し、残りの本文を返す。
/// TS 版 scanLeadingMentions + bodyAfterLeadingMentions。
pub fn scan_leading_mentions(text: &str) -> (Vec<(String, Option<String>)>, &str) {
    let trimmed = text.trim_start();
    let mut mentions = Vec::new();
    let mut rest = trimmed;

    while let Some((username, host, len)) = parse_mention_at_start(rest) {
        mentions.push((username, host));
        rest = rest[len..].trim_start();
    }
    (mentions, rest)
}

/// `@user` / `@user@host` を先頭からパース。TS 版 LEADING_MENTION_PATTERN:
/// `/^@([A-Za-z0-9_]+)(?:@([A-Za-z0-9][A-Za-z0-9.-]*))?/`
fn parse_mention_at_start(text: &str) -> Option<(String, Option<String>, usize)> {
    let bytes = text.as_bytes();
    if bytes.first() != Some(&b'@') {
        return None;
    }
    let mut i = 1;
    let user_start = i;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    if i == user_start {
        return None;
    }
    let username = text[user_start..i].to_string();

    // 任意の @host 部
    let mut host = None;
    if i < bytes.len() && bytes[i] == b'@' {
        let host_start = i + 1;
        let mut j = host_start;
        // 最初の1文字は [A-Za-z0-9]
        if j < bytes.len() && bytes[j].is_ascii_alphanumeric() {
            j += 1;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'.' || bytes[j] == b'-')
            {
                j += 1;
            }
            host = Some(text[host_start..j].to_string());
            i = j;
        }
    }
    Some((username, host, i))
}

/// 先頭メンションにボット自身が含まれるか。TS 版 hasLeadingMentionOf。
/// ローカルホスト名との比較は大文字小文字を区別しない (TS 版互換)。
pub fn has_leading_mention_of(text: &str, username: &str, local_host: &str) -> bool {
    let (mentions, _) = scan_leading_mentions(text);
    mentions.iter().any(|(user, host)| {
        if !user.eq_ignore_ascii_case(username) {
            return false;
        }
        match host {
            // ホスト省略 = ローカルユーザー
            None => true,
            // ローカルホスト名と一致すればローカルユーザー扱い
            Some(h) => h.eq_ignore_ascii_case(local_host),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_leading_mentions() {
        let (mentions, body) = scan_leading_mentions("@ai 2d6振って");
        assert_eq!(mentions.len(), 1);
        assert_eq!(mentions[0].0, "ai");
        assert_eq!(body, "2d6振って");

        let (mentions, _) = scan_leading_mentions("  @ai@misskey.example.com 占い");
        assert_eq!(mentions[0].1.as_deref(), Some("misskey.example.com"));
    }

    #[test]
    fn body_without_mention_is_not_leading() {
        let (mentions, _) = scan_leading_mentions("占い @ai");
        assert_eq!(
            mentions,
            [] as [(
                std::string::String,
                std::option::Option<std::string::String>
            ); 0]
        );
    }

    #[test]
    fn has_leading_mention() {
        assert!(has_leading_mention_of("@ai 占い", "ai", "example.com"));
        assert!(has_leading_mention_of(
            "@ai@example.com 占い",
            "ai",
            "example.com"
        ));
        // リモートユーザーの同名はローカル扱いしない
        assert!(!has_leading_mention_of(
            "@ai@other.example 占い",
            "ai",
            "example.com"
        ));
        // 先頭でなければ false
        assert!(!has_leading_mention_of(
            "ねえ @ai 占い",
            "ai",
            "example.com"
        ));
    }
}
