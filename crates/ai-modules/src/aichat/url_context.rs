//! url-context.ts の移植。URL プレビューと YouTube URL 収集。

use super::types::{AiChat, TimelineContext};
use super::web::private_url::is_private_url;

pub const MAX_URLS_PER_TURN: usize = 3;
pub const URL_PATTERN: &str = r"(https?://[a-zA-Z0-9!?/+_~=:;.,*&@#$%'-]+)";

const YOUTUBE_HOSTS: [&str; 7] = [
    "youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "music.youtube.com",
    "youtu.be",
    "www.youtu.be",
    "www.youtube-nocookie.com",
];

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

pub fn is_youtube_url(url: &str) -> bool {
    hostname_of(url)
        .map(|h| YOUTUBE_HOSTS.contains(&h.as_str()))
        .unwrap_or(false)
}

/// YouTube URL の正規化 (TS parity — watch?v= 形式へ統一)
pub fn normalize_youtube_url(url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(url) {
        let host = parsed.host_str().unwrap_or("");
        let mut video_id = String::new();
        if host.contains("youtu.be") {
            video_id = parsed
                .path()
                .trim_start_matches('/')
                .split('/')
                .next()
                .unwrap_or("")
                .to_string();
        } else if host.contains("youtube.com") {
            video_id = parsed
                .query_pairs()
                .find(|(k, _)| k == "v")
                .map(|(_, v)| v.to_string())
                .unwrap_or_default();
        }
        if !video_id.is_empty() {
            return format!("https://www.youtube.com/watch?v={video_id}");
        }
    }
    url.to_string()
}

pub fn extract_urls(text: &str) -> Vec<String> {
    let re = regex::Regex::new(URL_PATTERN).unwrap();
    re.find_iter(text).map(|m| m.as_str().to_string()).collect()
}

pub struct UrlPreviewResult {
    pub youtube_urls: Vec<String>,
    pub has_youtube_url: bool,
    pub fallback_url_info: String,
}

/// Misskey サーバーの /url プレビュー (utils/url2json.ts parity)
async fn fetch_url_preview(server_host: &str, url: &str) -> Result<serde_json::Value, String> {
    let client = ai_misskey::bundled_roots_client_builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(format!("{server_host}/url"))
        .query(&[("url", url), ("lang", "ja-JP")])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    response
        .json::<serde_json::Value>()
        .await
        .map_err(|e| e.to_string())
}

/// 質問文と会話履歴から YouTube URL とプレビュー文を集める (TS collectUrlInfo parity)
pub async fn collect_url_info(ai_chat: &AiChat, server_host: &str) -> UrlPreviewResult {
    let mut youtube_urls: Vec<String> = Vec::new();
    let mut has_youtube_url = false;
    let mut fallback_url_info = String::new();

    for url in extract_urls(&ai_chat.question)
        .iter()
        .take(MAX_URLS_PER_TURN)
    {
        if is_youtube_url(url) {
            let normalized = normalize_youtube_url(url);
            youtube_urls.push(normalized);
            has_youtube_url = true;
            continue;
        }

        if is_private_url(url) {
            continue;
        }
        let result = fetch_url_preview(server_host, url).await;
        let Ok(preview) = result else {
            fallback_url_info += &format!("補足として提供されたURLは無効でした:URL=>{url}\n");
            continue;
        };
        let title = preview.get("title").and_then(|t| t.as_str());
        if let Some(title) = title {
            let sitename = preview
                .get("sitename")
                .and_then(|s| s.as_str())
                .unwrap_or("");
            let description = preview
                .get("description")
                .and_then(|d| d.as_str())
                .unwrap_or("");
            let sensitive = preview
                .get("sensitive")
                .and_then(|s| s.as_bool())
                .unwrap_or(false);
            let preview_url = preview.get("url").and_then(|u| u.as_str()).unwrap_or(url);
            fallback_url_info += &format!(
                "補足として提供されたURLの情報は次の通り:URL=>{preview_url}サイト名({sitename})、"
            );
            if !sensitive {
                fallback_url_info += &format!(
                    "タイトル({title})、説明({description})、質問にあるURLとサイト名・タイトル・説明を組み合わせ、回答の参考にすること。\n"
                );
            } else {
                fallback_url_info += "これはセンシティブなURLの可能性があるため、質問にあるURLとサイト名のみで、回答の参考にすること(使わなくても良い)。\n";
            }
        }
    }

    if let Some(history) = &ai_chat.history {
        if let Some(first_user) = history.iter().find(|e| e.role == "user") {
            for url in extract_urls(&first_user.content) {
                if is_youtube_url(&url) {
                    let normalized = normalize_youtube_url(&url);
                    if !youtube_urls.contains(&normalized) {
                        youtube_urls.push(normalized);
                        has_youtube_url = true;
                    }
                }
            }
        }
    }

    UrlPreviewResult {
        youtube_urls,
        has_youtube_url,
        fallback_url_info,
    }
}

/// 投稿文脈をプロンプト用文字列にする (TS formatTimelineContext parity)
pub fn format_timeline_context(context: Option<&TimelineContext>) -> String {
    let Some(context) = context else {
        return String::new();
    };
    let mut text = "\n\n【ユーザー投稿履歴文脈情報】\n".to_string();
    text += "これらの情報は、返信チェーンや会話相手の最近の投稿で、メインの投稿への返信を生成する際の話題の流れや雰囲気を把握する参考程度に留めてください。メインの投稿に対する返信であることを忘れないでください。\n";

    if let Some(before) = &context.before {
        for (index, note) in before.iter().enumerate() {
            let label = if before.len() > 1 {
                format!("({})", index + 1)
            } else {
                String::new()
            };
            text += &format!(
                "以前の投稿{label}: {}\n",
                note.text.clone().unwrap_or_default()
            );
        }
    }
    if let Some(after) = &context.after {
        for (index, note) in after.iter().enumerate() {
            let label = if after.len() > 1 {
                format!("({})", index + 1)
            } else {
                String::new()
            };
            text += &format!(
                "その後の投稿{label}: {}\n",
                note.text.clone().unwrap_or_default()
            );
        }
    }
    if let Some(reply_chain) = &context.reply_chain {
        for (index, note) in reply_chain.iter().enumerate() {
            let label = if reply_chain.len() > 1 {
                format!("({})", index + 1)
            } else {
                String::new()
            };
            text += &format!(
                "返信チェーンの投稿{label}: {}\n",
                note.text.clone().unwrap_or_default()
            );
        }
    }
    if let Some(user_recent) = &context.user_recent {
        for (index, note) in user_recent.iter().enumerate() {
            let label = if user_recent.len() > 1 {
                format!("({})", index + 1)
            } else {
                String::new()
            };
            text += &format!(
                "相手の最近の投稿{label}: {}\n",
                note.text.clone().unwrap_or_default()
            );
        }
    }
    text
}
