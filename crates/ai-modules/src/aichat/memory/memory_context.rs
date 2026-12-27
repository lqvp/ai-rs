//! memory/memory-context.ts の移植。

use super::memory_prompt::{format_memory_prompt_context, MemoryPromptParams};
use super::memory_retriever::retrieve_relevant_memories;
use super::memory_store::AichatMemoryStore;

pub struct BuildMemoryContextOptions {
    pub user_id: String,
    pub query_text: String,
    pub max_user_entries: usize,
    pub max_observations: usize,
    pub include_private: bool,
    pub now: i64,
}

#[derive(Default)]
pub struct MemoryPromptContext {
    pub text: String,
    pub has_shared_observations: bool,
}

pub async fn build_memory_prompt_context(
    store: &AichatMemoryStore,
    options: &BuildMemoryContextOptions,
) -> MemoryPromptContext {
    let Ok(file) = store.load().await else {
        return MemoryPromptContext::default();
    };
    let retrieved = retrieve_relevant_memories(
        &file.entries,
        &options.user_id,
        &options.query_text,
        options.now,
        options.max_user_entries,
        options.max_observations,
        options.include_private,
    );
    let text = format_memory_prompt_context(&MemoryPromptParams {
        profile_summary: if options.include_private {
            file.profile_summaries.get(&options.user_id)
        } else {
            None
        },
        user_entries: &retrieved.user_entries,
        observations: &retrieved.observations,
        now_ms: options.now,
    });
    MemoryPromptContext {
        text,
        has_shared_observations: !retrieved.observations.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aichat::memory::observation::create_bot_action_observation;

    #[tokio::test]
    async fn shared_observation_provenance_follows_injected_content() {
        let path =
            std::env::temp_dir().join(format!("aichat-memory-{}.json", uuid::Uuid::new_v4()));
        let store = AichatMemoryStore::new(path.clone());
        let now = chrono::Utc::now().timestamp_millis();
        let observation = create_bot_action_observation(
            "wander_reply",
            "The telescope is ready for tonight.",
            "note123",
            now,
            14,
            "public",
        )
        .expect("public observation");
        store.upsert_entries(vec![observation]).await;

        let mut options = BuildMemoryContextOptions {
            user_id: "master".to_string(),
            query_text: "telescope".to_string(),
            max_user_entries: 4,
            max_observations: 2,
            include_private: false,
            now,
        };
        let included = build_memory_prompt_context(&store, &options).await;
        options.max_observations = 0;
        let excluded = build_memory_prompt_context(&store, &options).await;
        std::fs::remove_file(path).expect("remove test memory");

        assert!(included
            .text
            .contains("The telescope is ready for tonight."));
        assert!(included.has_shared_observations);
        assert_eq!(excluded.text, "");
        assert!(!excluded.has_shared_observations);
    }
}
