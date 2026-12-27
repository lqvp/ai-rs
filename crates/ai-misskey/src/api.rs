//! Misskey API client。設計書 §5.1。
//!
//! - 非冪等な `notes/create` は自動リトライしない (二重投稿防止)
//! - connect_timeout / total timeout の分離
//! - 429/5xx は Retry-After 尊重の指数バックオフ (冪等な操作のみ)

use crate::types::{CreateNote, DriveFile, EmojiInfo, Note, Reaction, ServerMeta, User};
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use std::time::Duration;

const DEFAULT_USER_AGENT: &str = "Misskey-Ai-Bot(https://github.com/lqvp/ai-rs)";

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("api error (status {status}): {body}")]
    Api { status: u16, body: String },
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Other(String),
}

#[derive(Clone)]
pub struct ApiClient {
    http: reqwest::Client,
    api_url: String,
    token: SecretString,
    force_non_public: bool,
    default_visibility: Option<String>,
}

#[derive(serde::Deserialize)]
struct CreatedNote {
    #[serde(rename = "createdNote")]
    created_note: Note,
}

impl ApiClient {
    pub fn new(
        api_url: &str,
        token: SecretString,
        user_agent: Option<&str>,
    ) -> Result<Self, ApiError> {
        let http = crate::bundled_roots_client_builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .user_agent(user_agent.unwrap_or(DEFAULT_USER_AGENT))
            .build()?;
        Ok(Self {
            http,
            api_url: api_url.trim_end_matches('/').to_string(),
            token,
            force_non_public: false,
            default_visibility: None,
        })
    }

    #[must_use]
    pub fn with_posting_policy(
        mut self,
        force_non_public: bool,
        default_visibility: Option<String>,
    ) -> Self {
        self.force_non_public = force_non_public;
        self.default_visibility = default_visibility;
        self
    }

    /// 汎用 API 呼び出し。`idempotent` が true の場合のみ 429/5xx をリトライする。
    pub async fn api<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        params: &serde_json::Value,
        idempotent: bool,
    ) -> Result<T, ApiError> {
        let url = format!("{}/{endpoint}", self.api_url);
        let mut body = serde_json::Map::new();
        body.insert(
            "i".to_string(),
            serde_json::Value::String(self.token.expose_secret().to_string()),
        );
        if let serde_json::Value::Object(map) = params {
            body.extend(map.clone());
        }

        let max_attempts = if idempotent { 3 } else { 1 };
        let mut attempt = 0;
        loop {
            attempt += 1;
            let response = self
                .http
                .post(&url)
                .json(&serde_json::Value::Object(body.clone()))
                .send()
                .await;

            let response = match response {
                Ok(r) => r,
                Err(e) => {
                    if idempotent && attempt < max_attempts && (e.is_timeout() || e.is_connect()) {
                        tokio::time::sleep(backoff(attempt, None)).await;
                        continue;
                    }
                    return Err(ApiError::Http(e));
                }
            };

            let status = response.status();
            if status.is_success() {
                let text = response.text().await?;
                if text.is_empty() {
                    return Ok(serde_json::from_str("null")?);
                }
                return Ok(serde_json::from_str(&text)?);
            }

            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok());
            let body_text = response.text().await.unwrap_or_default();

            let retriable = status.as_u16() == 429 || status.is_server_error();
            if idempotent && retriable && attempt < max_attempts {
                tokio::time::sleep(backoff(attempt, retry_after)).await;
                continue;
            }
            return Err(ApiError::Api {
                status: status.as_u16(),
                body: body_text,
            });
        }
    }

    /// 投稿。**非冪等なので自動リトライしない**。
    /// 強制非公開モードかどうか (postNotPublic config 由来)
    pub fn force_non_public(&self) -> bool {
        self.force_non_public
    }

    /// `extra` に投稿ポリシーが参照する `visibility` / `replyId` は指定できない。
    pub async fn create_note(&self, param: CreateNote) -> Result<Note, ApiError> {
        for key in ["visibility", "replyId"] {
            if param.extra.contains_key(key) {
                return Err(ApiError::Other(format!(
                    "notes/create: use the typed field for {key}, not extra"
                )));
            }
        }
        let mut param = param;
        // リプライは元投稿の公開範囲を継承するため visibility を上書きしない (TS 版互換)
        if param.reply_id.is_none() && self.force_non_public {
            match param.visibility.as_deref() {
                None | Some("public") => param.visibility = Some("home".to_string()),
                _ => {}
            }
        }
        if param.visibility.is_none() {
            param.visibility = self.default_visibility.clone();
        }
        let value = serde_json::to_value(&param)?;
        let res: CreatedNote = self.api("notes/create", &value, false).await?;
        Ok(res.created_note)
    }

    pub async fn show_note(&self, note_id: &str) -> Result<Note, ApiError> {
        self.api("notes/show", &serde_json::json!({"noteId": note_id}), true)
            .await
    }

    pub async fn delete_note(&self, note_id: &str) -> Result<(), ApiError> {
        let _: serde_json::Value = self
            .api(
                "notes/delete",
                &serde_json::json!({"noteId": note_id}),
                false,
            )
            .await?;
        Ok(())
    }

    pub async fn create_reaction(
        &self,
        note_id: &str,
        reaction: &Reaction,
    ) -> Result<(), ApiError> {
        let _: serde_json::Value = self
            .api(
                "notes/reactions/create",
                &serde_json::json!({"noteId": note_id, "reaction": reaction.to_api_string()}),
                false,
            )
            .await?;
        Ok(())
    }

    pub async fn delete_reaction(&self, note_id: &str) -> Result<(), ApiError> {
        let _: serde_json::Value = self
            .api(
                "notes/reactions/delete",
                &serde_json::json!({"noteId": note_id}),
                false,
            )
            .await?;
        Ok(())
    }

    pub async fn show_user(&self, user_id: &str) -> Result<User, ApiError> {
        self.api("users/show", &serde_json::json!({"userId": user_id}), true)
            .await
    }

    pub async fn me(&self) -> Result<User, ApiError> {
        self.api("i", &serde_json::json!({}), true).await
    }

    pub async fn meta(&self) -> Result<ServerMeta, ApiError> {
        self.api("meta", &serde_json::json!({}), true).await
    }

    pub async fn follow(&self, user_id: &str) -> Result<(), ApiError> {
        let _: serde_json::Value = self
            .api(
                "following/create",
                &serde_json::json!({"userId": user_id}),
                false,
            )
            .await?;
        Ok(())
    }

    pub async fn unfollow(&self, user_id: &str) -> Result<(), ApiError> {
        let _: serde_json::Value = self
            .api(
                "following/delete",
                &serde_json::json!({"userId": user_id}),
                false,
            )
            .await?;
        Ok(())
    }

    pub async fn create_chat_message(&self, user_id: &str, text: &str) -> Result<(), ApiError> {
        let _: serde_json::Value = self
            .api(
                "chat/messages/create-to-user",
                &serde_json::json!({"toUserId": user_id, "text": text}),
                false,
            )
            .await?;
        Ok(())
    }

    /// ページネーション対応の timeline 取得。`until_id` で過去へ遡る。
    pub async fn timeline(
        &self,
        limit: u32,
        until_id: Option<&str>,
    ) -> Result<Vec<Note>, ApiError> {
        let mut params = serde_json::json!({"limit": limit});
        if let Some(id) = until_id {
            params["untilId"] = serde_json::Value::String(id.to_string());
        }
        self.api("notes/timeline", &params, true).await
    }

    pub async fn hybrid_timeline(
        &self,
        limit: u32,
        until_id: Option<&str>,
    ) -> Result<Vec<Note>, ApiError> {
        let mut params = serde_json::json!({"limit": limit});
        if let Some(id) = until_id {
            params["untilId"] = serde_json::Value::String(id.to_string());
        }
        self.api("notes/hybrid-timeline", &params, true).await
    }

    pub async fn admin_emoji_list(
        &self,
        limit: u32,
        since_id: Option<&str>,
    ) -> Result<Vec<EmojiInfo>, ApiError> {
        let mut params = serde_json::json!({"limit": limit});
        if let Some(id) = since_id {
            params["sinceId"] = serde_json::Value::String(id.to_string());
        }
        self.api("admin/emoji/list", &params, true).await
    }

    /// ドライブへのアップロード (multipart)。冪等ではないのでリトライしない。
    pub async fn upload_drive_file(
        &self,
        data: Vec<u8>,
        filename: &str,
        content_type: &str,
    ) -> Result<DriveFile, ApiError> {
        let url = format!("{}/drive/files/create", self.api_url);
        let part = reqwest::multipart::Part::bytes(data)
            .file_name(filename.to_string())
            .mime_str(content_type)
            .map_err(|e| ApiError::Other(e.to_string()))?;
        let form = reqwest::multipart::Form::new()
            .text("i", self.token.expose_secret().to_string())
            .part("file", part);
        let response = self.http.post(&url).multipart(form).send().await?;
        let status = response.status();
        if !status.is_success() {
            return Err(ApiError::Api {
                status: status.as_u16(),
                body: response.text().await.unwrap_or_default(),
            });
        }
        Ok(serde_json::from_str(&response.text().await?)?)
    }

    pub async fn reversi_match(&self, user_id: &str) -> Result<(), ApiError> {
        let _: serde_json::Value = self
            .api(
                "reversi/match",
                &serde_json::json!({"userId": user_id}),
                false,
            )
            .await?;
        Ok(())
    }
}

fn backoff(attempt: u32, retry_after: Option<u64>) -> Duration {
    if let Some(secs) = retry_after {
        return Duration::from_secs(secs.min(60));
    }
    let base = 2u64.pow(attempt.min(5));
    let jitter = rand::random::<u64>() % 1000;
    Duration::from_millis(base * 500 + jitter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn create_note_rejects_policy_fields_in_extra_before_sending() {
        let server = MockServer::start().await;
        let api = ApiClient::new(&server.uri(), SecretString::from("test-token"), None)
            .unwrap()
            .with_posting_policy(true, None);
        for key in ["visibility", "replyId"] {
            let mut note = CreateNote::default();
            note.extra.insert(key.to_string(), serde_json::Value::Null);
            let result = api.create_note(note).await;
            assert!(matches!(result, Err(ApiError::Other(message)) if message.contains(key)));
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn create_note_preserves_posting_policy_and_extensions_on_the_wire() {
        let server = MockServer::start().await;
        let api = ApiClient::new(&server.uri(), SecretString::from("test-token"), None)
            .unwrap()
            .with_posting_policy(true, Some("followers".to_string()));

        for (note, expected) in [
            (
                CreateNote {
                    visibility: Some("public".to_string()),
                    ..Default::default()
                },
                json!({"i": "test-token", "visibility": "home"}),
            ),
            (
                CreateNote {
                    reply_id: Some("parent".to_string()),
                    visibility: Some("public".to_string()),
                    ..Default::default()
                },
                json!({"i": "test-token", "replyId": "parent", "visibility": "public"}),
            ),
            (
                CreateNote {
                    reply_id: Some("parent".to_string()),
                    ..Default::default()
                },
                json!({"i": "test-token", "replyId": "parent", "visibility": "followers"}),
            ),
            (
                CreateNote {
                    visibility: Some("specified".to_string()),
                    extra: [("visibleUserIds".to_string(), json!(["recipient"]))]
                        .into_iter()
                        .collect(),
                    ..Default::default()
                },
                json!({"i": "test-token", "visibility": "specified", "visibleUserIds": ["recipient"]}),
            ),
        ] {
            Mock::given(method("POST"))
                .and(path("/notes/create"))
                .and(body_json(expected))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "createdNote": {"id": "new-note"}
                })))
                .expect(1)
                .mount(&server)
                .await;
            assert_eq!(api.create_note(note).await.unwrap().id, "new-note");
        }
    }
}
