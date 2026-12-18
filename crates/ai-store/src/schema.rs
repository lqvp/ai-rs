//! テーブル定義。設計書 §7.1。

use rusqlite::Connection;

pub fn create_tables(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS contexts (
            module TEXT NOT NULL,
            key TEXT,
            is_chat INTEGER NOT NULL,
            target_id TEXT NOT NULL,
            data_json TEXT,
            created_at INTEGER NOT NULL,
            expires_at INTEGER
        );
        -- key は NULL になりうるため COALESCE した一意インデックスで重複を防ぐ
        CREATE UNIQUE INDEX IF NOT EXISTS idx_contexts_unique
            ON contexts (module, COALESCE(key, ''), target_id);
        CREATE INDEX IF NOT EXISTS idx_contexts_expires
            ON contexts (expires_at) WHERE expires_at IS NOT NULL;

        CREATE TABLE IF NOT EXISTS timers (
            id TEXT PRIMARY KEY,
            module TEXT NOT NULL,
            fire_at INTEGER NOT NULL,
            data_json TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_timers_fire_at ON timers (fire_at);

        CREATE TABLE IF NOT EXISTS friends (
            user_id TEXT PRIMARY KEY,
            user_json TEXT NOT NULL,
            love INTEGER NOT NULL DEFAULT 0,
            married INTEGER NOT NULL DEFAULT 0,
            name TEXT,
            last_interacted_at INTEGER NOT NULL DEFAULT 0,
            per_modules_data_json TEXT,
            today_love_increments INTEGER NOT NULL DEFAULT 0,
            last_love_incremented_at TEXT,
            transfer_code TEXT,
            reversi_strength INTEGER
        );

        CREATE TABLE IF NOT EXISTS module_data (
            module TEXT PRIMARY KEY,
            data_json TEXT NOT NULL
        );
        ",
    )
}

/// PRAGMA user_version ベースの加算マイグレーション。
/// v0 -> v1: friends に love 管理・転送・reversi のカラム追加 (既存 DB 用)
pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version < 1 {
        // ALTER TABLE はカラム存在チェックができないため、失敗は無視する
        // (CREATE TABLE で既に存在する fresh DB と両立させる)
        for stmt in [
            "ALTER TABLE friends ADD COLUMN today_love_increments INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE friends ADD COLUMN last_love_incremented_at TEXT",
            "ALTER TABLE friends ADD COLUMN transfer_code TEXT",
            "ALTER TABLE friends ADD COLUMN reversi_strength INTEGER",
        ] {
            let _ = conn.execute_batch(stmt);
        }
        conn.pragma_update(None, "user_version", 1)?;
    }
    Ok(())
}
