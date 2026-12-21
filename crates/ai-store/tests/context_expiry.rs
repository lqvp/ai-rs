use ai_store::models::ContextDoc;
use ai_store::open_in_memory;

#[tokio::test]
async fn find_contexts_ignores_expired_rows() {
    let handle = open_in_memory().unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let expired = ContextDoc {
        module: "test".to_string(),
        key: None,
        is_chat: false,
        target_id: "note-1".to_string(),
        data: None,
        created_at: now - 10_000,
        expires_at: Some(now - 1_000),
    };
    handle.store.save_context(&expired).await.unwrap();
    assert!(handle
        .store
        .find_contexts("note-1", false)
        .await
        .unwrap()
        .is_empty());

    let active = ContextDoc {
        module: "test".to_string(),
        key: None,
        is_chat: false,
        target_id: "note-1".to_string(),
        data: None,
        created_at: now,
        expires_at: Some(now + 60_000),
    };
    handle.store.save_context(&active).await.unwrap();
    assert_eq!(
        handle
            .store
            .find_contexts("note-1", false)
            .await
            .unwrap()
            .len(),
        1
    );
    handle.shutdown().await;
}
