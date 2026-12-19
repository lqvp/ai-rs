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
    declared_type: String,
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
        declared_type: declared,
        original_url: file
            .get("url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
        thumbnail_url: file
            .get("thumbnailUrl")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
    })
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

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .ok()?;
    for url in attempts {
        let Ok(resp) = client.get(&url).send().await else {
            continue;
        };
        let Ok(bytes) = resp.bytes().await else {
            continue;
        };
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
    fetch_image_files(&files, include_url, MAX_FILES).await
}
