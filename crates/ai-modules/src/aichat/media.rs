//! services/media.ts の移植。ノート添付画像の base64 取得 (マルチモーダル入力用)。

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

/// 軽量プライベートアドレスガード (TS isBlockedLocalAddress parity)。
/// localhost/ループバック/リンクローカルを拒否。RFC1918 は LAN 内
/// Misskey インスタンス運用を壊さないよう対象外 (TS parity)
fn is_blocked_local_address(hostname: &str) -> bool {
    let normalized = hostname
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_lowercase();
    if normalized == "localhost" || normalized == "::1" {
        return true;
    }
    if normalized == "0.0.0.0" {
        return true;
    }
    if normalized.starts_with("127.") {
        return true;
    }
    if normalized.starts_with("169.254.") {
        return true;
    }
    if normalized.starts_with("fe80:") {
        return true;
    }
    false
}

fn url_is_blocked(url: &str) -> bool {
    match reqwest::Url::parse(url) {
        Ok(parsed) => parsed.host_str().is_none_or(is_blocked_local_address),
        Err(_) => true,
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

    // リダイレクト先もローカルアドレスでないか検証する (TS beforeRedirect parity)
    let client = ai_misskey::bundled_roots_client_builder()
        .timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if url_is_blocked(attempt.url().as_str()) {
                attempt.error("refusing to follow redirect to local address")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .ok()?;
    for url in attempts {
        if url_is_blocked(&url) {
            tracing::warn!(%url, "refusing to fetch note file from local address");
            continue;
        }
        let Ok(resp) = client.get(&url).send().await else {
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
