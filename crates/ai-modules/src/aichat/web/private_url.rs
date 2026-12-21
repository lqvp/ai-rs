//! utils/private-url.ts の移植。SSRF防止のプライベートURL判定。

fn hostname_of(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    Some(
        parsed
            .host_str()?
            .to_lowercase()
            .trim_end_matches('.')
            .to_string(),
    )
}

fn ipv6_to_ipv4(ipv6: &str) -> Option<String> {
    if !ipv6.starts_with("::ffff:") {
        return None;
    }
    let tail = &ipv6["::ffff:".len()..];
    if tail.contains('.') {
        return Some(tail.to_string());
    }
    let groups: Vec<&str> = tail.split(':').collect();
    if groups.len() != 2 {
        return None;
    }
    let mut octets = Vec::new();
    for group in groups {
        if group.len() > 4 || !group.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(group, 16).ok()?;
        octets.push((value >> 8) & 0xff);
        octets.push(value & 0xff);
    }
    Some(
        octets
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>()
            .join("."),
    )
}

fn is_private_ipv4(octets: &[u32]) -> bool {
    // TS parity — 厳密には loopback/private/link-local のみ
    let a = octets[0];
    let b = octets[1];
    if octets.iter().any(|o| *o > 255) {
        return false;
    }
    a == 127
        || a == 10
        || a == 0
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 169 && b == 254)
        // CGNAT (RFC 6598) / ベンチマーク / 予約・マルチキャスト
        || (a == 100 && (64..=127).contains(&b))
        || (a == 198 && (18..=19).contains(&b))
        || (a == 192 && b == 0)
        || a >= 224
}

fn is_private_ipv6(normalized: &str) -> bool {
    if !normalized.contains(':') {
        return false;
    }
    let first_hextet =
        u32::from_str_radix(normalized.split(':').next().unwrap_or("0"), 16).unwrap_or(0);
    normalized == "::"
        || normalized == "::1"
        || (0xfe80..=0xfebf).contains(&first_hextet)
        || normalized.to_lowercase().starts_with("fc")
        || normalized.to_lowercase().starts_with("fd")
        || normalized.to_lowercase().starts_with("64:ff9b:")
        || normalized.to_lowercase().starts_with("2001:db8:")
        // 6to4 (2002::/16) — 任意の IPv4 を埋め込めるためプライベート判定をすり抜ける
        || (0x2002..=0x2002).contains(&first_hextet)
        || normalized.to_lowercase().starts_with("::ffff:0:")
}

/// プライベート/ローカルURLか (TS parity — SSRF防止)
pub fn is_private_url(url: &str) -> bool {
    let Some(hostname) = hostname_of(url) else {
        return false;
    };
    if hostname == "localhost"
        || hostname.ends_with(".localhost")
        || hostname == "metadata.google.internal"
        || hostname.ends_with(".metadata.google.internal")
    {
        return true;
    }

    let ipv4_re = regex::Regex::new(r"^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$").unwrap();
    if let Some(caps) = ipv4_re.captures(&hostname) {
        let octets: Vec<u32> = (1..=4)
            .filter_map(|i| caps.get(i).and_then(|m| m.as_str().parse().ok()))
            .collect();
        if octets.len() == 4 {
            return is_private_ipv4(&octets);
        }
    }

    // ipv6 (TS parity)
    let normalized = hostname.trim_start_matches('[').trim_end_matches(']');
    if let Some(ipv4) = ipv6_to_ipv4(normalized) {
        return is_private_url(&format!("http://{ipv4}/"));
    }
    is_private_ipv6(normalized)
}

/// 外部へ取得を依頼してよい URL か。スキーム・ホストの存在・プライベート
/// アドレスをまとめて検証する (DNS 再結合までは解決しない)。
pub fn is_allowed_public_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return false;
    }
    !is_private_url(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_detection() {
        assert!(is_private_url("http://localhost/x"));
        assert!(is_private_url("http://127.0.0.1/x"));
        assert!(is_private_url("http://192.168.1.1/x"));
        assert!(is_private_url("http://10.0.0.1/x"));
        assert!(is_private_url("http://[::1]/x"));
        assert!(!is_private_url("https://example.com/x"));
        assert!(!is_private_url("https://8.8.8.8/x"));
        assert!(is_private_url("http://100.64.0.1/x"));
        assert!(is_private_url("http://[64:ff9b::7f00:1]/x"));
        assert!(!is_allowed_public_url("file:///etc/passwd"));
        assert!(!is_allowed_public_url("http://2130706433/"));
        assert!(is_allowed_public_url("https://example.com/x"));
    }
}
