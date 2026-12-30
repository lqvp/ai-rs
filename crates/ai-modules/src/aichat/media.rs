//! services/media.ts の移植。ノート添付画像の base64 取得 (マルチモーダル入力用)。

use std::net::IpAddr;

use super::types::Base64File;

const MAX_FILES: usize = 4;

fn canonical_image_type(t: &str) -> String {
    let lower = t.to_lowercase();
    match lower.as_str() {
        "image/x-webp" => "image/webp".to_string(),
        "image/jpg" => "image/jpeg".to_string(),
        _ => lower,
    }
}

fn supported(t: &str) -> bool {
    matches!(t, "image/jpeg" | "image/png" | "image/webp" | "image/gif")
}

/// マジックバイトから画像タイプを検出 (TS detectImageType parity)
fn detect_image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 4 {
        return None;
    }
    if bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return Some("image/jpeg");
    }
    if bytes[0] == 0x89 && bytes[1] == 0x50 && bytes[2] == 0x4e && bytes[3] == 0x47 {
        return Some("image/png");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if &bytes[0..4] == b"GIF8" {
        return Some("image/gif");
    }
    // avif/heic は対象外 (TS parity — SUPPORTED_IMAGE_TYPES に含まれない)
    None
}

struct ImageFileInfo {
    original_url: Option<String>,
    thumbnail_url: Option<String>,
}

fn pick_image_file_info(file: &serde_json::Value) -> Option<ImageFileInfo> {
    let raw_type = file.get("type").and_then(|v| v.as_str())?;
    let declared = canonical_image_type(raw_type);
    if !declared.starts_with("image/") || declared == "image/svg+xml" {
        return None;
    }
    Some(ImageFileInfo {
        original_url: file
            .get("url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(std::string::ToString::to_string),
        thumbnail_url: file
            .get("thumbnailUrl")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(std::string::ToString::to_string),
    })
}

const MAX_BYTES: usize = 20 * 1024 * 1024; // 20MB (TS url2base64 parity)

/// RFC1918 は LAN 内 Misskey インスタンス運用を壊さないよう対象外。
fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_link_local() || ip.is_unspecified(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unicast_link_local() || ip.is_unspecified(),
    }
}

fn url_is_blocked(url: &reqwest::Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return true;
    }
    match url.host() {
        Some(url::Host::Domain(host)) => {
            host.trim_end_matches('.').eq_ignore_ascii_case("localhost")
        }
        Some(url::Host::Ipv4(ip)) => is_blocked_ip(ip.into()),
        Some(url::Host::Ipv6(ip)) => is_blocked_ip(ip.into()),
        None => true,
    }
}

fn ipv4_in_prefix(ip: std::net::Ipv4Addr, network: [u8; 4], prefix: u8) -> bool {
    let ip = u32::from(ip);
    let net = u32::from(std::net::Ipv4Addr::new(
        network[0], network[1], network[2], network[3],
    ));
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    ip & mask == net & mask
}

fn ipv6_in_prefix(ip: std::net::Ipv6Addr, network: std::net::Ipv6Addr, prefix: u8) -> bool {
    let ip = u128::from(ip);
    let net = u128::from(network);
    let mask = if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - prefix)
    };
    ip & mask == net & mask
}

fn is_blocked_public_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || ip.is_multicast()
                || ipv4_in_prefix(ip, [0, 0, 0, 0], 8)
                || ipv4_in_prefix(ip, [100, 64, 0, 0], 10)
                || ipv4_in_prefix(ip, [192, 0, 0, 0], 24)
                || ipv4_in_prefix(ip, [192, 0, 2, 0], 24)
                || ipv4_in_prefix(ip, [192, 88, 99, 0], 24)
                || ipv4_in_prefix(ip, [198, 18, 0, 0], 15)
                || ipv4_in_prefix(ip, [198, 51, 100, 0], 24)
                || ipv4_in_prefix(ip, [203, 0, 113, 0], 24)
                || ipv4_in_prefix(ip, [240, 0, 0, 0], 4)
        }
        IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unicast_link_local()
                || ip.is_unique_local()
                || ip.is_multicast()
                || ipv6_in_prefix(ip, std::net::Ipv6Addr::UNSPECIFIED, 96)
                || ipv6_in_prefix(
                    ip,
                    std::net::Ipv6Addr::new(0x0064, 0xff9b, 0, 0, 0, 0, 0, 0),
                    96,
                )
                || ipv6_in_prefix(
                    ip,
                    std::net::Ipv6Addr::new(0x0064, 0xff9b, 1, 0, 0, 0, 0, 0),
                    48,
                )
                || ipv6_in_prefix(ip, std::net::Ipv6Addr::new(0x0100, 0, 0, 0, 0, 0, 0, 0), 64)
                || ipv6_in_prefix(ip, std::net::Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 32)
                || ipv6_in_prefix(ip, std::net::Ipv6Addr::new(0x2001, 2, 0, 0, 0, 0, 0, 0), 48)
                || ipv6_in_prefix(
                    ip,
                    std::net::Ipv6Addr::new(0x2001, 0x10, 0, 0, 0, 0, 0, 0),
                    28,
                )
                || ipv6_in_prefix(
                    ip,
                    std::net::Ipv6Addr::new(0x2001, 0x20, 0, 0, 0, 0, 0, 0),
                    28,
                )
                || ipv6_in_prefix(
                    ip,
                    std::net::Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 0),
                    32,
                )
                || ipv6_in_prefix(ip, std::net::Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16)
                || ipv6_in_prefix(ip, std::net::Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 0), 10)
        }
    }
}

fn url_is_blocked_public(url: &reqwest::Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return true;
    }
    match url.host() {
        Some(url::Host::Domain(host)) => {
            host.trim_end_matches('.').eq_ignore_ascii_case("localhost")
        }
        Some(url::Host::Ipv4(ip)) => is_blocked_public_ip(ip.into()),
        Some(url::Host::Ipv6(ip)) => is_blocked_public_ip(ip.into()),
        None => true,
    }
}

struct PublicMediaResolver;

impl reqwest::dns::Resolve for PublicMediaResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let allowed: Vec<_> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|addr| !is_blocked_public_ip(addr.ip()))
                .collect();
            if allowed.is_empty() {
                return Err(std::io::Error::other("no permitted media destination").into());
            }
            Ok(Box::new(allowed.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

pub struct FetchedMedia {
    pub data: Vec<u8>,
    pub content_type: String,
}

/// アップロード用に URL からメディアを取得する。プライベートネットワーク宛ての
/// URL とリダイレクトは拒否する (SSRF 対策)。
pub async fn fetch_media_url(url: &str, max_bytes: usize) -> Result<FetchedMedia, String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| "URL が不正です。".to_string())?;
    if url_is_blocked_public(&parsed) {
        return Err("この URL からは取得できません。".to_string());
    }
    let client = ai_misskey::bundled_roots_client_builder()
        .no_proxy()
        .dns_resolver(PublicMediaResolver)
        .timeout(std::time::Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                attempt.error("too many redirects")
            } else if url_is_blocked_public(attempt.url()) {
                attempt.error("refusing to follow redirect to local address")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(|_| "HTTP クライアントを作成できませんでした。".to_string())?;
    let response = client
        .get(parsed)
        .send()
        .await
        .map_err(|_| "URL の取得に失敗しました。".to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "URL の取得に失敗しました (status {})。",
            response.status()
        ));
    }
    let limit = max_bytes.max(1);
    if response
        .content_length()
        .is_some_and(|length| length as usize > limit)
    {
        return Err("ファイルがサイズ上限を超えています。".to_string());
    }
    let content_type_header = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(';').next().unwrap_or("").trim().to_lowercase())
        .filter(|value| !value.is_empty());
    use futures_util::StreamExt;
    let mut stream = response.bytes_stream();
    let mut data: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| "URL の取得に失敗しました。".to_string())?;
        if data.len() + chunk.len() > limit {
            return Err("ファイルがサイズ上限を超えています。".to_string());
        }
        data.extend_from_slice(&chunk);
    }
    if data.is_empty() {
        return Err("取得したファイルが空です。".to_string());
    }
    let content_type = content_type_header
        .filter(|value| value != "application/octet-stream")
        .or_else(|| detect_image_type(&data).map(std::string::ToString::to_string))
        .unwrap_or_else(|| "application/octet-stream".to_string());
    Ok(FetchedMedia { data, content_type })
}

struct MediaResolver;

impl reqwest::dns::Resolve for MediaResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let allowed: Vec<_> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|addr| !is_blocked_ip(addr.ip()))
                .collect();
            if allowed.is_empty() {
                return Err(std::io::Error::other("no permitted media destination").into());
            }
            // 接続には検証済みのアドレスだけを渡し、名前を再解決しない。
            Ok(Box::new(allowed.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

async fn fetch_image_file(file: &ImageFileInfo, include_url: bool) -> Option<Base64File> {
    let mut attempts: Vec<String> = Vec::new();
    if let Some(thumb) = &file.thumbnail_url {
        if Some(thumb) != file.original_url.as_ref() {
            attempts.push(thumb.clone());
        }
    }
    if let Some(orig) = &file.original_url {
        attempts.push(orig.clone());
    } else if attempts.is_empty() {
        if let Some(thumb) = &file.thumbnail_url {
            attempts.push(thumb.clone());
        }
    }

    // プロキシ側で名前解決されると接続先のアドレスを検証できない。
    let client = ai_misskey::bundled_roots_client_builder()
        .no_proxy()
        .dns_resolver(MediaResolver)
        .timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                attempt.error("too many redirects")
            } else if url_is_blocked(attempt.url()) {
                attempt.error("refusing to follow redirect to local address")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .ok()?;
    for url in attempts {
        let Ok(parsed) = reqwest::Url::parse(&url) else {
            continue;
        };
        if url_is_blocked(&parsed) {
            tracing::warn!(%url, "refusing to fetch note file from local address");
            continue;
        }
        let Ok(resp) = client.get(parsed).send().await else {
            continue;
        };
        // サイズ上限 (TS 20MB parity) — ヘッダで超過が分かれば早期中断
        if resp
            .content_length()
            .is_some_and(|l| l as usize > MAX_BYTES)
        {
            continue;
        }
        use futures_util::StreamExt;
        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut too_large = false;
        let mut read_error = false;
        while let Some(chunk) = stream.next().await {
            let Ok(chunk) = chunk else {
                // 読み取り途中のエラー — 部分的な画像を成功扱いしない
                read_error = true;
                break;
            };
            if buf.len() + chunk.len() > MAX_BYTES {
                too_large = true;
                break;
            }
            buf.extend_from_slice(&chunk);
        }
        if too_large || read_error {
            continue;
        }
        let bytes = buf;
        let Some(detected) = detect_image_type(&bytes) else {
            continue;
        };
        if !supported(detected) {
            continue;
        }
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        return Some(Base64File {
            r#type: detected.to_string(),
            base64: b64,
            url: if include_url { Some(url) } else { None },
        });
    }
    None
}

/// DriveFile 一覧に含まれる画像を base64 化して返す (TS fetchImageFiles parity)
pub async fn fetch_image_files(
    drive_files: &[serde_json::Value],
    include_url: bool,
    max_files: usize,
) -> Vec<Base64File> {
    let files: Vec<ImageFileInfo> = drive_files
        .iter()
        .filter_map(pick_image_file_info)
        .take(max_files)
        .collect();
    let mut out = Vec::new();
    // TS は同時2件だが画像取得は直列でも実害が少ない (最大4件)
    for file in &files {
        if let Some(f) = fetch_image_file(file, include_url).await {
            out.push(f);
        }
    }
    out
}

/// ノートに添付された画像を base64 化して返す (TS fetchNoteFiles parity)
pub async fn fetch_note_files(
    api: &ai_misskey::ApiClient,
    note_id: &str,
    include_url: bool,
) -> Vec<Base64File> {
    fetch_note_files_with_limit(api, note_id, include_url, MAX_FILES).await
}

pub(super) async fn fetch_note_files_with_limit(
    api: &ai_misskey::ApiClient,
    note_id: &str,
    include_url: bool,
    max_files: usize,
) -> Vec<Base64File> {
    let note = api
        .api::<serde_json::Value>(
            "notes/show",
            &serde_json::json!({ "noteId": note_id }),
            true,
        )
        .await;
    let Ok(note) = note else {
        return Vec::new();
    };
    let files = note
        .get("files")
        .and_then(|f| f.as_array())
        .cloned()
        .unwrap_or_default();
    if files.is_empty() {
        return Vec::new();
    }
    fetch_image_files(&files, include_url, max_files.min(MAX_FILES)).await
}

/// 引用元ノートの添付画像を取得する。引用本文 (`fetch_quoted_note_context`) と
/// 同じく public 可視のノートだけを対象にし、localOnly や限定公開は取得しない。
pub async fn fetch_quoted_note_files(
    api: &ai_misskey::ApiClient,
    note_id: &str,
    include_url: bool,
) -> Vec<Base64File> {
    fetch_quoted_note_files_with_limit(api, note_id, include_url, MAX_FILES).await
}

pub(super) async fn fetch_quoted_note_files_with_limit(
    api: &ai_misskey::ApiClient,
    note_id: &str,
    include_url: bool,
    max_files: usize,
) -> Vec<Base64File> {
    let note = api
        .api::<serde_json::Value>(
            "notes/show",
            &serde_json::json!({ "noteId": note_id }),
            true,
        )
        .await;
    let Ok(note) = note else {
        return Vec::new();
    };
    let local_only = note
        .get("localOnly")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let visibility = note
        .get("visibility")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if local_only || !super::note_context::visibility_allows_source_for_target(visibility, "public")
    {
        tracing::info!(%note_id, "限定公開の引用元ノートの画像は取得しません");
        return Vec::new();
    }
    let files = note
        .get("files")
        .and_then(|f| f.as_array())
        .cloned()
        .unwrap_or_default();
    if files.is_empty() {
        return Vec::new();
    }
    fetch_image_files(&files, include_url, max_files.min(MAX_FILES)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::dns::Resolve;

    #[test]
    fn media_url_address_policy() {
        for url in [
            "http://LOCALHOST./",
            "http://0.0.0.0/",
            "http://127.0.0.1/",
            "http://169.254.1.2/",
            "http://[::]/",
            "http://[::1]/",
            "http://[febf::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:169.254.1.2]/",
            "ftp://example.org/",
        ] {
            assert!(url_is_blocked(&reqwest::Url::parse(url).unwrap()), "{url}");
        }
        for url in [
            "http://10.0.0.1/",
            "http://172.16.0.1/",
            "http://192.168.0.1/",
            "http://[::ffff:192.168.0.1]/",
            "https://example.org/",
        ] {
            assert!(!url_is_blocked(&reqwest::Url::parse(url).unwrap()), "{url}");
        }
    }

    #[test]
    fn upload_url_address_policy_blocks_special_use_ranges() {
        for url in [
            "http://100.79.113.17/",
            "http://100.100.100.200/",
            "http://198.18.0.1/",
            "http://192.0.0.1/",
            "http://240.0.0.1/",
            "http://0.1.2.3/",
            "http://[64:ff9b::1]/",
            "http://[64:ff9b:1::1]/",
            "http://[100::1]/",
            "http://[2001::1]/",
            "http://[2001:db8::1]/",
            "http://[2002::1]/",
            "http://[fec0::1]/",
            "http://[::ffff:100.79.113.17]/",
        ] {
            assert!(
                url_is_blocked_public(&reqwest::Url::parse(url).unwrap()),
                "{url}"
            );
        }
        for url in ["https://example.org/", "http://8.8.8.8/", "http://1.1.1.1/"] {
            assert!(
                !url_is_blocked_public(&reqwest::Url::parse(url).unwrap()),
                "{url}"
            );
        }
    }

    #[tokio::test]
    async fn media_resolver_filters_addresses_before_connecting() {
        let localhost = "localhost".parse().unwrap();
        let error = MediaResolver.resolve(localhost).await.err().unwrap();
        assert_eq!(error.to_string(), "no permitted media destination");

        let lan = "192.168.0.1".parse().unwrap();
        let addrs: Vec<_> = MediaResolver.resolve(lan).await.unwrap().collect();
        assert_eq!(
            addrs,
            ["192.168.0.1:0".parse::<std::net::SocketAddr>().unwrap()]
        );
    }
}
