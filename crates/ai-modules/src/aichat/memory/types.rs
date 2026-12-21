//! memory/types.ts の移植。長期記憶エントリの型定義。

use serde::{Deserialize, Serialize};

pub type MemoryScope = String; // 'user' | 'interaction' | 'bot'
pub type MemoryKind = String; // 'fact' | 'preference' | ...
pub type MemoryStatus = String; // 'active' | 'superseded' | 'archived'

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemorySource {
    pub extraction: String,
    #[serde(rename = "noteIds")]
    pub note_ids: Option<Vec<String>>,
    #[serde(rename = "conversationKey")]
    pub conversation_key: Option<String>,
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: String,
    #[serde(rename = "schemaVersion")]
    pub schema_version: i64,
    pub scope: MemoryScope,
    #[serde(rename = "userId")]
    pub user_id: Option<String>,
    pub kind: MemoryKind,
    pub content: String,
    #[serde(rename = "memoryKey")]
    pub memory_key: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub importance: i64,
    pub confidence: f64,
    #[serde(rename = "firstSeenAt")]
    pub first_seen_at: i64,
    #[serde(rename = "lastConfirmedAt")]
    pub last_confirmed_at: i64,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
    #[serde(rename = "expiresAt")]
    pub expires_at: Option<i64>,
    pub status: MemoryStatus,
    pub visibility: Option<String>,
    #[serde(rename = "supersededBy")]
    pub superseded_by: Option<String>,
    #[serde(rename = "archivedAt")]
    pub archived_at: Option<i64>,
    pub source: MemorySource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserProfileSummary {
    #[serde(rename = "userId")]
    pub user_id: String,
    pub content: String,
    pub revision: i64,
    #[serde(rename = "generatedAt")]
    pub generated_at: i64,
    #[serde(rename = "sourceEntryIds", default)]
    pub source_entry_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryExtractionState {
    #[serde(rename = "historyLength")]
    pub history_length: usize,
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BotState {
    #[serde(rename = "lastObservationTopics")]
    pub last_observation_topics: Option<Vec<String>>,
    #[serde(rename = "updatedAt")]
    pub updated_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AichatMemoryFile {
    pub version: i64,
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
    #[serde(default)]
    pub entries: Vec<MemoryEntry>,
    #[serde(rename = "profileSummaries", default)]
    pub profile_summaries: std::collections::HashMap<String, UserProfileSummary>,
    #[serde(rename = "extractionStates", default)]
    pub extraction_states: std::collections::HashMap<String, MemoryExtractionState>,
    #[serde(rename = "memoryOptOutUsers", default)]
    pub memory_opt_out_users: std::collections::HashMap<String, i64>,
    #[serde(rename = "legacyImportCompletedAt")]
    pub legacy_import_completed_at: Option<i64>,
    #[serde(rename = "botState")]
    pub bot_state: Option<BotState>,
}

pub fn create_empty_memory_file() -> AichatMemoryFile {
    AichatMemoryFile {
        version: 1,
        updated_at: 0,
        entries: Vec::new(),
        profile_summaries: std::collections::HashMap::default(),
        extraction_states: std::collections::HashMap::default(),
        memory_opt_out_users: std::collections::HashMap::default(),
        legacy_import_completed_at: None,
        bot_state: None,
    }
}

#[derive(Debug, Clone)]
pub struct MemoryCandidate {
    pub scope: MemoryScope,
    pub kind: MemoryKind,
    pub content: String,
    pub memory_key: String,
    pub tags: Vec<String>,
    pub importance: i64,
    pub confidence: f64,
    pub evidence: String,
    pub expires_at: Option<i64>,
}
