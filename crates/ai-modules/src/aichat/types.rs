//! types.ts の移植

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ChatHistoryItem {
    pub role: String,
    pub content: String,
    /// 発言者のMisskeyユーザーID。長期記憶抽出時の帰属判定に使う
    #[serde(rename = "speakerUserId")]
    pub speaker_user_id: Option<String>,
    /// 引用など、会話相手本人の発言ではない参考文脈か
    #[serde(rename = "contextOnly")]
    pub context_only: Option<bool>,
    /// 発言を履歴へ追加した時刻(ms)
    pub at: Option<i64>,
    /// LLMにだけ見せる、発言の配送経路に関するシステム補足
    #[serde(rename = "systemNote")]
    pub system_note: Option<String>,
    /// 生成時の外部文脈。記録がない旧モデル応答は出典不明。
    #[serde(
        rename = "externalContentSeen",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub external_content_seen: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TimelineContextNote {
    pub text: Option<String>,
    /// 返信チェーンの著者。第三者文脈の判定にだけ使い、プロンプトへは出さない
    #[serde(rename = "userId")]
    pub user_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TimelineContext {
    pub before: Option<Vec<TimelineContextNote>>,
    pub after: Option<Vec<TimelineContextNote>>,
    /// メンション/返信が属する返信チェーンの祖先ノート
    #[serde(rename = "replyChain")]
    pub reply_chain: Option<Vec<TimelineContextNote>>,
    /// 会話相手の最近のノート
    #[serde(rename = "userRecent")]
    pub user_recent: Option<Vec<TimelineContextNote>>,
}

#[derive(Debug, Clone)]
pub struct Base64File {
    pub r#type: String,
    pub base64: String,
    pub url: Option<String>,
}

/// LLM呼び出しへの入力一式 (TS AiChat parity)
#[derive(Debug, Clone, Default)]
pub struct AiChat {
    pub question: String,
    pub prompt: String,
    pub api: String,
    pub key: String,
    pub from_mention: bool,
    pub friend_name: Option<String>,
    pub grounding: Option<bool>,
    pub history: Option<Vec<ChatHistoryItem>>,
    pub timeline_context: Option<TimelineContext>,
    /// PLAYBOOK.md から読み込んだ交流ルール
    pub playbook_text: Option<String>,
    /// 好感度ティアと隔離された1行メモ
    pub affinity_context: Option<String>,
    /// provenance付きのユーザープロフィール要約と関連memory
    pub memory_context: Option<String>,
    /// Web検索・URLコンテキストツールをこのターンで許可するか
    pub allow_web_tools: Option<bool>,
    /// `[[IGNORE]]` / `[[REACT_ONLY]]` / `[[RETRACT_PREVIOUS]]` センチネル出力を許可するか
    pub allow_sentinels: Option<bool>,
    /// このターンの発言が割り込み等の特殊経路で届いた場合のシステム補足
    pub turn_notice: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ApiErrorResponse {
    pub error: bool,
    pub error_code: Option<i64>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ProviderTextSuccess {
    pub text: String,
    pub metadata_suffix: String,
    /// module capability が生成した Drive file 等の返信添付物
    pub attachments: Vec<ProviderAttachment>,
}

#[derive(Debug, Clone)]
pub struct ProviderAttachment {
    pub id: String,
    pub filename: Option<String>,
    pub role: Option<String>,
}

pub enum ProviderDetailedResponse {
    Success(ProviderTextSuccess),
    Error(ApiErrorResponse),
    Null,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OpenaiContentPart {
    Text {
        r#type: String,
        text: String,
    },
    ImageUrl {
        r#type: String,
        image_url: OpenaiImageUrl,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenaiImageUrl {
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenaiToolCall {
    pub id: String,
    pub r#type: String,
    pub function: OpenaiToolCallFunction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenaiToolCallFunction {
    pub name: String,
    pub arguments: String,
}

/// OpenAI メッセージ (system/user/assistant/tool を1つの untagged enum で)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "role")]
pub enum OpenaiMessage {
    #[serde(rename = "system")]
    System { content: OpenaiContent },
    #[serde(rename = "user")]
    User { content: OpenaiContent },
    #[serde(rename = "assistant")]
    Assistant {
        content: Option<OpenaiContent>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tool_calls: Option<Vec<OpenaiToolCall>>,
    },
    #[serde(rename = "tool")]
    Tool {
        tool_call_id: String,
        content: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OpenaiContent {
    Text(String),
    Parts(Vec<OpenaiContentPart>),
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenaiFunctionTool {
    pub r#type: String,
    pub function: OpenaiFunctionToolDef,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenaiFunctionToolDef {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub parameters: serde_json::Value,
}
