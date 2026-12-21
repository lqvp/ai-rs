use ai_store::models::{FriendDoc, FriendUser};
use ai_store::open_in_memory;

#[tokio::test]
async fn friend_updates_do_not_overwrite_each_other() {
    let handle = open_in_memory().unwrap();
    let doc = FriendDoc {
        user_id: "u1".to_string(),
        user: FriendUser {
            id: "u1".to_string(),
            username: "u1".to_string(),
            host: None,
            name: None,
            birthday: None,
        },
        love: 0,
        married: false,
        name: None,
        last_interacted_at: 0,
        per_modules_data: None,
        today_love_increments: 0,
        last_love_incremented_at: None,
        transfer_code: None,
        reversi_strength: None,
    };
    handle.store.save_friend(&doc).await.unwrap();
    let mut a = ai_core::Friend::load(&handle.store, "u1")
        .await
        .unwrap()
        .unwrap();
    let mut b = ai_core::Friend::load(&handle.store, "u1")
        .await
        .unwrap()
        .unwrap();
    a.update_name("Alice").await.unwrap();
    b.inc_love(1).await.unwrap();
    let after = ai_core::Friend::load(&handle.store, "u1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.name(), Some("Alice"));
    assert_eq!(after.love(), 1);
    handle.shutdown().await;
}

#[tokio::test]
async fn transfer_memory_preserves_other_fields_and_clears_code() {
    let handle = open_in_memory().unwrap();
    for (id, name, love) in [("src", "Source", 42_i64), ("dst", "Dest", 7_i64)] {
        let doc = FriendDoc {
            user_id: id.to_string(),
            user: FriendUser {
                id: id.to_string(),
                username: id.to_string(),
                host: None,
                name: None,
                birthday: None,
            },
            love,
            married: id == "src",
            name: Some(name.to_string()),
            last_interacted_at: 0,
            per_modules_data: Some(serde_json::json!({"m": id})),
            today_love_increments: 2,
            last_love_incremented_at: Some("2026-01-01".to_string()),
            transfer_code: None,
            reversi_strength: Some(3),
        };
        handle.store.save_friend(&doc).await.unwrap();
    }
    let mut src = ai_core::Friend::load(&handle.store, "src")
        .await
        .unwrap()
        .unwrap();
    let code = src.generate_transfer_code().await.unwrap();
    let mut dst = ai_core::Friend::load(&handle.store, "dst")
        .await
        .unwrap()
        .unwrap();
    assert!(dst.transfer_memory(&code).await.unwrap());
    let src_after = ai_core::Friend::load(&handle.store, "src")
        .await
        .unwrap()
        .unwrap();
    let dst_after = ai_core::Friend::load(&handle.store, "dst")
        .await
        .unwrap()
        .unwrap();
    assert!(src_after.doc.transfer_code.is_none());
    assert_eq!(src_after.love(), 42);
    assert_eq!(src_after.doc.today_love_increments, 2);
    assert_eq!(src_after.doc.reversi_strength, Some(3));
    assert_eq!(dst_after.name(), Some("Source"));
    assert_eq!(dst_after.love(), 42);
    assert_eq!(
        dst_after.doc.per_modules_data,
        Some(serde_json::json!({"m": "src"}))
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn revoked_transfer_code_cannot_transfer_memory() {
    let handle = open_in_memory().unwrap();
    for id in ["src", "dst"] {
        handle
            .store
            .upsert_friend(&FriendUser {
                id: id.to_string(),
                username: id.to_string(),
                host: None,
                name: None,
                birthday: None,
            })
            .await
            .unwrap();
    }
    let mut src = ai_core::Friend::load(&handle.store, "src")
        .await
        .unwrap()
        .unwrap();
    let code = src.generate_transfer_code().await.unwrap();
    assert!(handle.store.revoke_transfer_code(&code).await.unwrap());
    assert!(!handle.store.revoke_transfer_code(&code).await.unwrap());

    let mut dst = ai_core::Friend::load(&handle.store, "dst")
        .await
        .unwrap()
        .unwrap();
    assert!(!dst.transfer_memory(&code).await.unwrap());
    handle.shutdown().await;
}
