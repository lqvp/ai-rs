//! ai-store: SQLite 永続化層。
//!
//! 設計書 §7.1: `rusqlite` (bundled) + 読み書きとも単一の専用 OS スレッドに直列化。
//! 呼び出し側は async な `Store` ハンドル経由でチャンネルにリクエストを投げる。

pub mod migrate;
pub mod schema;

pub mod models {
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ContextDoc {
        pub module: String,
        pub key: Option<String>,
        pub is_chat: bool,
        pub target_id: String,
        pub data: Option<serde_json::Value>,
        pub created_at: i64,
        pub expires_at: Option<i64>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct TimerDoc {
        pub id: String,
        pub module: String,
        pub fire_at: i64,
        pub data: Option<serde_json::Value>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct FriendUser {
        pub id: String,
        #[serde(default)]
        pub username: String,
        #[serde(default)]
        pub host: Option<String>,
        #[serde(default)]
        pub name: Option<String>,
        #[serde(default)]
        pub birthday: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct FriendDoc {
        pub user_id: String,
        pub user: FriendUser,
        #[serde(default)]
        pub love: i64,
        #[serde(default)]
        pub married: bool,
        #[serde(default)]
        pub name: Option<String>,
        #[serde(default)]
        pub last_interacted_at: i64,
        #[serde(default)]
        pub per_modules_data: Option<serde_json::Value>,
        #[serde(default)]
        pub today_love_increments: i64,
        #[serde(default)]
        pub last_love_incremented_at: Option<String>,
        #[serde(default)]
        pub transfer_code: Option<String>,
        #[serde(default)]
        pub reversi_strength: Option<i64>,
    }
}

use models::{ContextDoc, FriendDoc, FriendUser, TimerDoc};
use rusqlite::Connection;
use std::path::Path;
use std::thread::JoinHandle;
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("store thread is gone")]
    ThreadGone,
    #[error("{0}")]
    Other(String),
    /// コマンドがパニックした (スレッドは生きている)
    #[error("store command panicked: {0}")]
    Panicked(String),
}

type BoxedTask = Box<dyn FnOnce(&Connection) -> Result<(), StoreError> + Send>;

enum Command {
    Exec(BoxedTask),
    Shutdown,
}

type CommandSender =
    mpsc::UnboundedSender<(Command, Option<oneshot::Sender<Result<(), StoreError>>>)>;

/// async 呼び出し用ハンドル。内部は単一スレッドに直列化される。
#[derive(Clone)]
pub struct Store {
    tx: CommandSender,
}

pub struct StoreHandle {
    pub store: Store,
    join: JoinHandle<()>,
    shutdown_tx: CommandSender,
}

impl Store {
    /// 書き込み/読み込みを問わず任意の処理をストアスレッドで実行する。
    pub async fn exec<F>(&self, f: F) -> Result<(), StoreError>
    where
        F: FnOnce(&Connection) -> Result<(), StoreError> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send((Command::Exec(Box::new(f)), Some(tx)))
            .map_err(|_| StoreError::ThreadGone)?;
        rx.await.map_err(|_| StoreError::ThreadGone)??;
        Ok(())
    }

    /// 読み出し系ヘルパー: 値を返すクエリ用。
    pub async fn query<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel::<Result<T, StoreError>>();
        let wrapper = move |conn: &Connection| {
            let result = f(conn);
            // 送信失敗 (呼び出し側キャンセル) は無視
            let _ = tx.send(result);
            Ok(())
        };
        self.tx
            .send((Command::Exec(Box::new(wrapper)), None))
            .map_err(|_| StoreError::ThreadGone)?;
        rx.await.map_err(|_| StoreError::ThreadGone)?
    }
}

/// SQLite を開き、単一スレッドのストアを起動する。
pub fn open(path: &Path) -> Result<StoreHandle, StoreError> {
    let conn = Connection::open(path)?;
    apply_pragmas(&conn)?;
    schema::create_tables(&conn)?;
    schema::migrate(&conn)?;
    Ok(spawn(conn))
}

/// インメモリ (テスト用)。
pub fn open_in_memory() -> Result<StoreHandle, StoreError> {
    let conn = Connection::open_in_memory()?;
    apply_pragmas(&conn)?;
    schema::create_tables(&conn)?;
    schema::migrate(&conn)?;
    Ok(spawn(conn))
}

fn apply_pragmas(conn: &Connection) -> Result<(), StoreError> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(())
}

fn spawn(conn: Connection) -> StoreHandle {
    let (tx, mut rx) =
        mpsc::unbounded_channel::<(Command, Option<oneshot::Sender<Result<(), StoreError>>>)>();
    let tx_clone = tx.clone();
    let join = std::thread::spawn(move || {
        while let Some((command, respond)) = rx.blocking_recv() {
            match command {
                Command::Exec(task) => {
                    // 1 件のコマンドのパニックでスレッドごと死ぬと永続化が
                    // 全面停止するため、個別に catch してエラーとして返す
                    // (Devin Review 指摘: 旧データの型不一致で全面停止)。
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task(&conn)))
                            .unwrap_or_else(|_| {
                                Err(StoreError::Panicked("store command panicked".to_string()))
                            });
                    if let Some(tx) = respond {
                        let _ = tx.send(result);
                    }
                }
                Command::Shutdown => break,
            }
        }
    });
    StoreHandle {
        store: Store { tx },
        join,
        shutdown_tx: tx_clone,
    }
}

impl StoreHandle {
    /// ストアスレッドを停止し join する。graceful shutdown 時に呼ぶ。
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send((Command::Shutdown, None));
        let _ = tokio::task::spawn_blocking(move || self.join.join()).await;
    }
}

// ---------------------------------------------------------------------------
// 型付きリポジトリ API (Store の上に薄く乗せる)
// ---------------------------------------------------------------------------

impl Store {
    pub async fn get_meta(&self, key: &str) -> Result<Option<String>, StoreError> {
        let key = key.to_string();
        self.query(move |conn| {
            let mut stmt = conn.prepare("SELECT value FROM meta WHERE key = ?1")?;
            let mut rows = stmt.query([key])?;
            Ok(rows
                .next()?
                .map(|row| row.get::<_, String>(0))
                .transpose()?)
        })
        .await
    }

    pub async fn set_meta(&self, key: &str, value: &str) -> Result<(), StoreError> {
        let key = key.to_string();
        let value = value.to_string();
        self.exec(move |conn| {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [key, value],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn get_module_data<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        module: &str,
    ) -> Result<Option<T>, StoreError> {
        let module = module.to_string();
        self.query(move |conn| {
            let mut stmt = conn.prepare("SELECT data_json FROM module_data WHERE module = ?1")?;
            let mut rows = stmt.query([module])?;
            let json: Option<String> = rows.next()?.map(|r| r.get(0)).transpose()?;
            match json {
                Some(j) => Ok(Some(serde_json::from_str(&j)?)),
                None => Ok(None),
            }
        })
        .await
    }

    pub async fn set_module_data<T: serde::Serialize + Send + 'static>(
        &self,
        module: &str,
        data: &T,
    ) -> Result<(), StoreError> {
        let module = module.to_string();
        let json = serde_json::to_string(data)?;
        self.exec(move |conn| {
            conn.execute(
                "INSERT INTO module_data (module, data_json) VALUES (?1, ?2)
                 ON CONFLICT(module) DO UPDATE SET data_json = excluded.data_json",
                [module, json],
            )?;
            Ok(())
        })
        .await
    }

    /// モジュールデータの read-modify-write をストアスレッド上で不可分に行う。
    /// 複数ノートの処理タスクが並行して走るため、load→mutate→save を
    /// 個別に行うと後勝ちで更新が消える (TS 版はシングルスレッドの
    /// イベントループ内で完結していた)。f には現在値 (なければ None) が渡る。
    pub async fn update_module_data<T, R, F>(&self, module: &str, f: F) -> Result<R, StoreError>
    where
        T: serde::Serialize + serde::de::DeserializeOwned + Send + 'static,
        F: FnOnce(Option<T>) -> (T, R) + Send + 'static,
        R: Send + 'static,
    {
        let module = module.to_string();
        self.query(move |conn| {
            let mut stmt = conn.prepare("SELECT data_json FROM module_data WHERE module = ?1")?;
            let mut rows = stmt.query([&module])?;
            let json: Option<String> = rows.next()?.map(|r| r.get(0)).transpose()?;
            let current: Option<T> = match json {
                Some(j) => Some(serde_json::from_str(&j)?),
                None => None,
            };
            let (new_data, result) = f(current);
            let new_json = serde_json::to_string(&new_data)?;
            conn.execute(
                "INSERT INTO module_data (module, data_json) VALUES (?1, ?2)
                 ON CONFLICT(module) DO UPDATE SET data_json = excluded.data_json",
                [&module, &new_json],
            )?;
            Ok(result)
        })
        .await
    }

    pub async fn insert_timer(&self, timer: &TimerDoc) -> Result<(), StoreError> {
        let timer = timer.clone();
        self.exec(move |conn| {
            conn.execute(
                "INSERT INTO timers (id, module, fire_at, data_json) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    timer.id,
                    timer.module,
                    timer.fire_at,
                    timer.data.map(|d| d.to_string()),
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn delete_timer(&self, id: &str) -> Result<(), StoreError> {
        let id = id.to_string();
        self.exec(move |conn| {
            conn.execute("DELETE FROM timers WHERE id = ?1", [id])?;
            Ok(())
        })
        .await
    }

    pub async fn due_timers(&self, now: i64) -> Result<Vec<TimerDoc>, StoreError> {
        self.query(move |conn| {
            let mut stmt = conn
                .prepare("SELECT id, module, fire_at, data_json FROM timers WHERE fire_at <= ?1")?;
            let rows = stmt.query_map([now], |row| {
                let data_json: Option<String> = row.get(3)?;
                Ok(TimerDoc {
                    id: row.get(0)?,
                    module: row.get(1)?,
                    fire_at: row.get(2)?,
                    data: data_json.and_then(|j| serde_json::from_str(&j).ok()),
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn upsert_friend(&self, user: &FriendUser) -> Result<(), StoreError> {
        let user = user.clone();
        let now = chrono::Utc::now().timestamp_millis();
        self.exec(move |conn| {
            let user_json = serde_json::to_string(&user)?;
            conn.execute(
                "INSERT INTO friends (user_id, user_json, last_interacted_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(user_id) DO UPDATE SET
                   user_json = excluded.user_json,
                   last_interacted_at = excluded.last_interacted_at",
                rusqlite::params![user.id, user_json, now],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn get_friend(&self, user_id: &str) -> Result<Option<FriendDoc>, StoreError> {
        let user_id = user_id.to_string();
        self.query(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT user_id, user_json, love, married, name, last_interacted_at, per_modules_data_json,
                        today_love_increments, last_love_incremented_at, transfer_code, reversi_strength
                 FROM friends WHERE user_id = ?1",
            )?;
            let mut rows = stmt.query([user_id])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            Ok(Some(friend_doc_from_row(row)?))
        })
        .await
    }

    /// FriendDoc の全フィールドを保存する (TS 版 friends.save 相当)。
    pub async fn save_friend(&self, doc: &FriendDoc) -> Result<(), StoreError> {
        let doc = doc.clone();
        self.exec(move |conn| save_friend_doc(conn, &doc)).await
    }

    /// 全 friend を列挙する (バレンタイン・誕生日巡回用)。
    pub async fn list_friends(&self) -> Result<Vec<FriendDoc>, StoreError> {
        self.query(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT user_id, user_json, love, married, name, last_interacted_at, per_modules_data_json,
                        today_love_increments, last_love_incremented_at, transfer_code, reversi_strength
                 FROM friends",
            )?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(friend_doc_from_row(row)?);
            }
            Ok(out)
        })
        .await
    }

    /// friend の read-modify-write をストアスレッド上で不可分に行う。
    /// 全書き込みが単一スレッドに直列化されているため、ここでの
    /// 読み出し→変更→保存は他の書き込みと競合しない
    /// (スナップショット保存による呼び名等の巻き戻しを防ぐ)。
    pub async fn update_friend<R, F>(&self, user_id: &str, f: F) -> Result<Option<R>, StoreError>
    where
        F: FnOnce(&mut FriendDoc) -> R + Send + 'static,
        R: Send + 'static,
    {
        let user_id = user_id.to_string();
        self.query(move |conn| {
            let Some(mut doc) = load_friend_doc(conn, &user_id)? else {
                return Ok(None);
            };
            let result = f(&mut doc);
            save_friend_doc(conn, &doc)?;
            Ok(Some(result))
        })
        .await
    }

    /// 誕生日が `-MM-DD` で終わる friend を引く (TS 版 findBornOn)。
    /// Misskey の誕生日は `YYYY-MM-DD` 形式で user_json に入っている。
    pub async fn find_friends_born_on(
        &self,
        month_day: &str,
    ) -> Result<Vec<FriendDoc>, StoreError> {
        let pattern = format!("%-{month_day}\"%");
        self.query(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT user_id, user_json, love, married, name, last_interacted_at, per_modules_data_json,
                        today_love_increments, last_love_incremented_at, transfer_code, reversi_strength
                 FROM friends WHERE user_json LIKE ?1",
            )?;
            let mut rows = stmt.query([pattern])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(friend_doc_from_row(row)?);
            }
            Ok(out)
        })
        .await
    }

    /// 転送コードで friend を引く (transferMemory 用)。
    pub async fn find_friend_by_transfer_code(
        &self,
        code: &str,
    ) -> Result<Option<FriendDoc>, StoreError> {
        let code = code.to_string();
        self.query(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT user_id, user_json, love, married, name, last_interacted_at, per_modules_data_json,
                        today_love_increments, last_love_incremented_at, transfer_code, reversi_strength
                 FROM friends WHERE transfer_code = ?1",
            )?;
            let mut rows = stmt.query([code])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            Ok(Some(friend_doc_from_row(row)?))
        })
        .await
    }

    /// 公開された転送コードを無効化する。該当コードがなければ false。
    pub async fn revoke_transfer_code(&self, code: &str) -> Result<bool, StoreError> {
        let code = code.to_string();
        self.query(move |conn| {
            let changed = conn.execute(
                "UPDATE friends SET transfer_code = NULL WHERE transfer_code = ?1",
                [code],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// 転送コードによる記憶の引き継ぎをストアスレッド上でまとめて行う。
    /// 転送元・転送先の全カラムをスナップショットで上書きせず、
    /// 転送対象のフィールドだけをコピーして合言葉を双方で無効化する。
    pub async fn transfer_friend_memory(
        &self,
        code: &str,
        dest_user_id: &str,
    ) -> Result<Option<FriendDoc>, StoreError> {
        let code = code.to_string();
        let dest_user_id = dest_user_id.to_string();
        self.query(move |conn| {
            let src = {
                let mut stmt = conn.prepare(
                    "SELECT user_id, user_json, love, married, name, last_interacted_at, per_modules_data_json,
                            today_love_increments, last_love_incremented_at, transfer_code, reversi_strength
                     FROM friends WHERE transfer_code = ?1",
                )?;
                let mut rows = stmt.query([code])?;
                let Some(row) = rows.next()? else {
                    return Ok(None);
                };
                friend_doc_from_row(row)?
            };
            let Some(mut dest) = load_friend_doc(conn, &dest_user_id)? else {
                return Ok(None);
            };
            let mut src = src;
            dest.name.clone_from(&src.name);
            dest.love = src.love;
            dest.married = src.married;
            dest.per_modules_data.clone_from(&src.per_modules_data);
            // 合言葉は使い捨て: 転送元・転送先の双方で無効化
            src.transfer_code = None;
            dest.transfer_code = None;
            save_friend_doc(conn, &src)?;
            save_friend_doc(conn, &dest)?;
            Ok(Some(dest))
        })
        .await
    }

    pub async fn save_context(&self, doc: &ContextDoc) -> Result<(), StoreError> {
        let doc = doc.clone();
        self.exec(move |conn| {
            // INSERT OR REPLACE: key が NULL の場合でも COALESCE 一意インデックスに
            // 衝突して置換される (ON CONFLICT 推論は式インデックスに使えないため)
            conn.execute(
                "INSERT OR REPLACE INTO contexts (module, key, is_chat, target_id, data_json, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    doc.module,
                    doc.key,
                    i64::from(doc.is_chat),
                    doc.target_id,
                    doc.data.map(|d| d.to_string()),
                    doc.created_at,
                    doc.expires_at,
                ],
            )?;
            Ok(())
        })
        .await
    }
}

// ---------------------------------------------------------------------------
// context 検索 (ai-core からの利用向け公開 API)
// ---------------------------------------------------------------------------

impl Store {
    /// target_id + is_chat に一致する返信待ちコンテキストを列挙する。
    pub async fn find_contexts(
        &self,
        target_id: &str,
        is_chat: bool,
    ) -> Result<Vec<ContextDoc>, StoreError> {
        let target_id = target_id.to_string();
        let now = chrono::Utc::now().timestamp_millis();
        self.query(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT module, key, is_chat, target_id, data_json, created_at, expires_at
                 FROM contexts
                 WHERE target_id = ?1 AND is_chat = ?2
                   AND (expires_at IS NULL OR expires_at > ?3)",
            )?;
            let rows = stmt.query_map(
                rusqlite::params![target_id, i64::from(is_chat), now],
                |row| {
                    let data_json: Option<String> = row.get(4)?;
                    Ok(ContextDoc {
                        module: row.get(0)?,
                        key: row.get(1)?,
                        is_chat: row.get::<_, i64>(2)? != 0,
                        target_id: row.get(3)?,
                        data: data_json.and_then(|j| serde_json::from_str(&j).ok()),
                        created_at: row.get(5)?,
                        expires_at: row.get(6)?,
                    })
                },
            )?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    /// key 単位で返信待ちコンテキストをすべて解除する (TS 版 unsubscribeReply 相当)。
    pub async fn remove_contexts_by_key(&self, module: &str, key: &str) -> Result<(), StoreError> {
        let module = module.to_string();
        let key = key.to_string();
        self.exec(move |conn| {
            conn.execute(
                "DELETE FROM contexts WHERE module = ?1 AND key = ?2",
                rusqlite::params![module, key],
            )?;
            Ok(())
        })
        .await
    }

    /// 返信待ちコンテキストを解除する。
    pub async fn remove_context(
        &self,
        module: &str,
        key: Option<&str>,
        target_id: &str,
    ) -> Result<(), StoreError> {
        let module = module.to_string();
        let key = key.map(std::string::ToString::to_string);
        let target_id = target_id.to_string();
        self.exec(move |conn| {
            if let Some(key) = key {
                conn.execute(
                    "DELETE FROM contexts WHERE module = ?1 AND key = ?2 AND target_id = ?3",
                    rusqlite::params![module, key, target_id],
                )?;
            } else {
                conn.execute(
                    "DELETE FROM contexts WHERE module = ?1 AND key IS NULL AND target_id = ?2",
                    rusqlite::params![module, target_id],
                )?;
            }
            Ok(())
        })
        .await
    }
}

impl Store {
    /// friend の呼び名を更新する。friend が未登録でもエラーにしない。
    pub async fn set_friend_name(&self, user_id: &str, name: &str) -> Result<(), StoreError> {
        let user_id = user_id.to_string();
        let name = name.to_string();
        self.exec(move |conn| {
            conn.execute(
                "UPDATE friends SET name = ?2 WHERE user_id = ?1",
                rusqlite::params![user_id, name],
            )?;
            Ok(())
        })
        .await
    }
}

/// コネクション上で friend を1件読む (store スレッド内の合成操作向け)。
fn load_friend_doc(conn: &Connection, user_id: &str) -> Result<Option<FriendDoc>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT user_id, user_json, love, married, name, last_interacted_at, per_modules_data_json,
                today_love_increments, last_love_incremented_at, transfer_code, reversi_strength
         FROM friends WHERE user_id = ?1",
    )?;
    let mut rows = stmt.query([user_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    Ok(Some(friend_doc_from_row(row)?))
}

/// コネクション上で FriendDoc の全フィールドを保存する。
fn save_friend_doc(conn: &Connection, doc: &FriendDoc) -> Result<(), StoreError> {
    let user_json = serde_json::to_string(&doc.user)?;
    let per_modules = doc
        .per_modules_data
        .as_ref()
        .map(serde_json::Value::to_string);
    conn.execute(
        "INSERT INTO friends (user_id, user_json, love, married, name, last_interacted_at,
                              per_modules_data_json, today_love_increments,
                              last_love_incremented_at, transfer_code, reversi_strength)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(user_id) DO UPDATE SET
           user_json = excluded.user_json,
           love = excluded.love,
           married = excluded.married,
           name = excluded.name,
           last_interacted_at = excluded.last_interacted_at,
           per_modules_data_json = excluded.per_modules_data_json,
           today_love_increments = excluded.today_love_increments,
           last_love_incremented_at = excluded.last_love_incremented_at,
           transfer_code = excluded.transfer_code,
           reversi_strength = excluded.reversi_strength",
        rusqlite::params![
            doc.user_id,
            user_json,
            doc.love,
            i64::from(doc.married),
            doc.name,
            doc.last_interacted_at,
            per_modules,
            doc.today_love_increments,
            doc.last_love_incremented_at,
            doc.transfer_code,
            doc.reversi_strength,
        ],
    )?;
    Ok(())
}

fn friend_doc_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FriendDoc> {
    let user_json: String = row.get(1)?;
    let per_modules: Option<String> = row.get(6)?;
    Ok(FriendDoc {
        user_id: row.get(0)?,
        user: serde_json::from_str(&user_json).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
        })?,
        love: row.get(2)?,
        married: row.get::<_, i64>(3)? != 0,
        name: row.get(4)?,
        last_interacted_at: row.get(5)?,
        per_modules_data: per_modules.and_then(|j| serde_json::from_str(&j).ok()),
        today_love_increments: row.get(7)?,
        last_love_incremented_at: row.get(8)?,
        transfer_code: row.get(9)?,
        reversi_strength: row.get(10)?,
    })
}
