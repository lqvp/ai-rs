//! Friend — TS 版 `src/friend.ts` の移植。
//! 親愛度 (love) のレート制限・perModulesData・転送コードのロジックを持つ。
//!
//! store の FriendDoc はデータの入れ物で、こちらは振る舞いを実装する。

use ai_store::models::FriendDoc;
use ai_store::{Store, StoreError};

/// TS 版の getDate() 相当: 親愛度レート制限の日付キー (Asia/Tokyo の YYYY-MM-DD)。
fn today_date_key() -> String {
    // ai-core は chrono-tz に依存したくないため、UTC+9 固定で計算する
    // (JST はサマータイムなしで常に UTC+9)
    let jst = chrono::Utc::now() + chrono::Duration::hours(9);
    jst.format("%Y-%m-%d").to_string()
}

/// Friend ドキュメントと store への参照を束ねた操作オブジェクト。
/// 各メソッドは doc を更新して即座に永続化する (TS 版の save() 呼び出しと同じ)。
pub struct Friend {
    pub doc: FriendDoc,
    store: Store,
}

impl Friend {
    pub fn new(doc: FriendDoc, store: Store) -> Self {
        Self { doc, store }
    }

    /// 新規 friend を作成して永続化する (TS 版はメッセージ受信時に作られる)。
    pub async fn create(
        store: &Store,
        user: ai_store::models::FriendUser,
    ) -> Result<Self, StoreError> {
        // TS 版の new Friend({ user }) は既存ドキュメントを保持する upsert。
        // 既存行がある場合はユーザー情報だけ更新し、love/name/perModulesData を
        // 初期値で上書きしない。
        if store.get_friend(&user.id).await?.is_some() {
            let user_for_update = user.clone();
            let updated = store
                .update_friend(&user.id, move |doc| {
                    doc.user = user_for_update;
                    Some(doc.clone())
                })
                .await?;
            if let Some(Some(doc)) = updated {
                return Ok(Self::new(doc, store.clone()));
            }
        }
        let doc = FriendDoc {
            user_id: user.id.clone(),
            user,
            love: 0,
            married: false,
            name: None,
            last_interacted_at: chrono::Utc::now().timestamp_millis(),
            per_modules_data: None,
            today_love_increments: 0,
            last_love_incremented_at: None,
            transfer_code: None,
            reversi_strength: None,
        };
        store.save_friend(&doc).await?;
        Ok(Self::new(doc, store.clone()))
    }

    /// user_id からロード。未登録なら None。
    pub async fn load(store: &Store, user_id: &str) -> Result<Option<Self>, StoreError> {
        Ok(store
            .get_friend(user_id)
            .await?
            .map(|doc| Self::new(doc, store.clone())))
    }

    pub fn user_id(&self) -> &str {
        &self.doc.user_id
    }

    pub fn name(&self) -> Option<&str> {
        self.doc.name.as_deref()
    }

    pub fn love(&self) -> i64 {
        self.doc.love
    }

    pub fn married(&self) -> bool {
        self.doc.married
    }

    pub async fn save(&self) -> Result<(), StoreError> {
        self.store.save_friend(&self.doc).await
    }

    /// モジュール毎のデータを取得 (なければ作って永続化)。
    /// 作成を伴う場合はストアスレッド上で不可分に行い、
    /// スナップショット保存による他フィールドの巻き戻しを防ぐ。
    pub async fn get_per_modules_data(
        &mut self,
        module: &str,
    ) -> Result<serde_json::Value, StoreError> {
        let needs_save = match &self.doc.per_modules_data {
            None => true,
            Some(m) => m.get(module).is_none(),
        };
        if needs_save {
            let module_owned = module.to_string();
            let module_for_closure = module_owned.clone();
            let updated = self
                .store
                .update_friend(&self.doc.user_id, move |doc| {
                    let map = doc
                        .per_modules_data
                        .get_or_insert_with(|| serde_json::json!({}));
                    // 旧データがオブジェクトでない場合は初期化する
                    // (配列や文字列へのインデックス代入はパニックになる)
                    if !map.is_object() {
                        *map = serde_json::json!({});
                    }
                    if map.get(&module_for_closure).is_none() {
                        map[&module_for_closure] = serde_json::json!({});
                    }
                    doc.per_modules_data.clone()
                })
                .await?;
            if let Some(per_modules) = updated {
                self.doc.per_modules_data = per_modules;
            }
        }
        Ok(self
            .doc
            .per_modules_data
            .as_ref()
            .and_then(|m| m.get(module).cloned())
            .unwrap_or_else(|| serde_json::json!({})))
    }

    /// ストアスレッド上で最新の doc に対して不可分にマージする。
    /// ローカルスナップショットを丸ごと保存すると、並行して更新された
    /// 呼び名・親愛度を巻き戻してしまうため (TS 版は LokiJS の共有参照で
    /// この問題が起きない)。
    pub async fn set_per_modules_data(
        &mut self,
        module: &str,
        data: serde_json::Value,
    ) -> Result<(), StoreError> {
        let module_owned = module.to_string();
        let updated = self
            .store
            .update_friend(&self.doc.user_id, move |doc| {
                let map = doc
                    .per_modules_data
                    .get_or_insert_with(|| serde_json::json!({}));
                if !map.is_object() {
                    *map = serde_json::json!({});
                }
                map[module_owned] = data;
                doc.per_modules_data.clone()
            })
            .await?;
        if let Some(per_modules) = updated {
            self.doc.per_modules_data = per_modules;
        }
        Ok(())
    }

    /// 親愛度を上げる。1 日 3 まで、上限 100 (TS 版 incLove)。
    pub async fn inc_love(&mut self, amount: i64) -> Result<(), StoreError> {
        let today = today_date_key();
        let updated = self
            .store
            .update_friend(&self.doc.user_id, move |doc| {
                if doc.last_love_incremented_at.as_deref() != Some(&today) {
                    doc.today_love_increments = 0;
                }

                // 1 日に上げられる親愛度は最大 3
                if doc.last_love_incremented_at.as_deref() == Some(&today)
                    && doc.today_love_increments >= 3
                {
                    return None;
                }

                doc.love += amount;
                if doc.love > 100 {
                    doc.love = 100;
                }

                doc.last_love_incremented_at = Some(today);
                doc.today_love_increments += amount;
                Some(doc.clone())
            })
            .await?;
        if let Some(Some(doc)) = updated {
            self.doc = doc;
            tracing::info!("💗 {} +{}", self.doc.user_id, amount);
        }
        Ok(())
    }

    /// 親愛度を下げる。MAX なら下げない、下限 -30、マイナスで名前を忘れる (TS 版 decLove)。
    pub async fn dec_love(&mut self, amount: i64) -> Result<(), StoreError> {
        let updated = self
            .store
            .update_friend(&self.doc.user_id, move |doc| {
                if doc.love == 100 {
                    return None;
                }
                doc.love -= amount;
                if doc.love < -30 {
                    doc.love = -30;
                }
                if doc.love < 0 {
                    doc.name = None;
                }
                Some(doc.clone())
            })
            .await?;
        if let Some(Some(doc)) = updated {
            self.doc = doc;
            tracing::info!("💢 {} -{}", self.doc.user_id, amount);
        }
        Ok(())
    }

    pub async fn force_set_love(&mut self, amount: i64) -> Result<(), StoreError> {
        let updated = self
            .store
            .update_friend(&self.doc.user_id, move |doc| {
                doc.love = amount.clamp(-30, 100);
                Some(doc.clone())
            })
            .await?;
        if let Some(Some(doc)) = updated {
            self.doc = doc;
        }
        Ok(())
    }

    pub async fn update_name(&mut self, name: &str) -> Result<(), StoreError> {
        let name = name.to_string();
        let updated = self
            .store
            .update_friend(&self.doc.user_id, move |doc| {
                doc.name = Some(name);
                Some(doc.clone())
            })
            .await?;
        if let Some(Some(doc)) = updated {
            self.doc = doc;
        }
        Ok(())
    }

    pub async fn update_reversi_strength(
        &mut self,
        strength: Option<i64>,
    ) -> Result<(), StoreError> {
        let updated = self
            .store
            .update_friend(&self.doc.user_id, move |doc| {
                doc.reversi_strength = strength.map(|s| s.clamp(0, 5));
                Some(doc.clone())
            })
            .await?;
        if let Some(Some(doc)) = updated {
            self.doc = doc;
        }
        Ok(())
    }

    /// 転送コード発行 (TS 版 generateTransferCode)。暗号学的乱数。
    pub async fn generate_transfer_code(&mut self) -> Result<String, StoreError> {
        use rand::RngExt;
        use std::fmt::Write as _;
        let code = {
            let mut rng = rand::rng();
            let bytes: Vec<u8> = (0..16).map(|_| rng.random::<u8>()).collect();
            let mut code = String::with_capacity(32);
            for b in &bytes {
                write!(code, "{b:02x}").unwrap();
            }
            code
        };
        let code_for_doc = code.clone();
        let updated = self
            .store
            .update_friend(&self.doc.user_id, move |doc| {
                doc.transfer_code = Some(code_for_doc);
                Some(doc.clone())
            })
            .await?;
        if let Some(Some(doc)) = updated {
            self.doc = doc;
        }
        Ok(code)
    }

    /// 転送コードで記憶を引き継ぐ (TS 版 transferMemory)。合言葉は使い捨て。
    pub async fn transfer_memory(&mut self, code: &str) -> Result<bool, StoreError> {
        let Some(doc) = self
            .store
            .transfer_friend_memory(code, &self.doc.user_id)
            .await?
        else {
            return Ok(false);
        };
        self.doc = doc;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_store::models::FriendUser;

    async fn setup() -> (Store, Friend) {
        let handle = ai_store::open_in_memory().unwrap();
        let store = handle.store;
        store
            .upsert_friend(&FriendUser {
                id: "u1".to_string(),
                username: "test".to_string(),
                host: None,
                name: None,
                birthday: None,
            })
            .await
            .unwrap();
        let friend = Friend::load(&store, "u1").await.unwrap().unwrap();
        (store, friend)
    }

    #[tokio::test]
    async fn love_increments_limited_to_3_per_day() {
        let (_store, mut friend) = setup().await;
        friend.inc_love(1).await.unwrap();
        friend.inc_love(1).await.unwrap();
        friend.inc_love(1).await.unwrap();
        assert_eq!(friend.love(), 3);
        // 4 回目は無視される
        friend.inc_love(1).await.unwrap();
        assert_eq!(friend.love(), 3);
    }

    #[tokio::test]
    async fn love_caps_at_100() {
        let (_store, mut friend) = setup().await;
        friend.force_set_love(98).await.unwrap();
        friend.inc_love(3).await.unwrap();
        assert_eq!(friend.love(), 100);
    }

    #[tokio::test]
    async fn dec_love_forgets_name_when_negative() {
        let (_store, mut friend) = setup().await;
        friend.update_name("テスト").await.unwrap();
        friend.dec_love(1).await.unwrap();
        assert_eq!(friend.love(), -1);
        assert_eq!(friend.name(), None);
    }

    #[tokio::test]
    async fn dec_love_does_not_drop_from_max() {
        let (_store, mut friend) = setup().await;
        friend.force_set_love(100).await.unwrap();
        friend.dec_love(10).await.unwrap();
        assert_eq!(friend.love(), 100);
    }

    #[tokio::test]
    async fn per_modules_data_roundtrip() {
        let (store, mut friend) = setup().await;
        friend
            .set_per_modules_data(
                "valentine",
                serde_json::json!({"lastChocolated": "2026/02/14"}),
            )
            .await
            .unwrap();
        let data = friend.get_per_modules_data("valentine").await.unwrap();
        assert_eq!(data["lastChocolated"], "2026/02/14");
        // 再ロードしても残っている
        let mut reloaded = Friend::load(&store, "u1").await.unwrap().unwrap();
        let data = reloaded.get_per_modules_data("valentine").await.unwrap();
        assert_eq!(data["lastChocolated"], "2026/02/14");
    }

    #[tokio::test]
    async fn transfer_memory_moves_state_and_invalidates_code() {
        let (store, mut friend) = setup().await;
        friend.force_set_love(42).await.unwrap();
        friend.update_name("転送元").await.unwrap();
        let code = friend.generate_transfer_code().await.unwrap();

        // 別ユーザーを作成
        store
            .upsert_friend(&FriendUser {
                id: "u2".to_string(),
                username: "test2".to_string(),
                host: None,
                name: None,
                birthday: None,
            })
            .await
            .unwrap();
        let mut dest = Friend::load(&store, "u2").await.unwrap().unwrap();

        assert!(dest.transfer_memory(&code).await.unwrap());
        assert_eq!(dest.love(), 42);
        assert_eq!(dest.name(), Some("転送元"));

        // コードは使い捨て: 2 回目は失敗
        assert!(!dest.transfer_memory(&code).await.unwrap());
    }
}
