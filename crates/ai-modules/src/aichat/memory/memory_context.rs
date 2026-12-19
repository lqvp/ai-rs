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

pub async fn build_memory_prompt_context(
    store: &AichatMemoryStore,
    options: &BuildMemoryContextOptions,
) -> String {
    let Ok(file) = store.load().await else {
        return String::new();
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
    format_memory_prompt_context(&MemoryPromptParams {
        profile_summary: if options.include_private {
            file.profile_summaries.get(&options.user_id)
        } else {
            None
        },
        user_entries: &retrieved.user_entries,
        observations: &retrieved.observations,
        now_ms: options.now,
    })
}
