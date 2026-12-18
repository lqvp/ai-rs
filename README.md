# ai-rs

[lqvp/ai](https://github.com/lqvp/ai) (Misskey Bot / AiOS 藍) の Rust フル再実装。

## ステータス

**Phase 0 (骨格) 実装中**。現在動作するもの:

- Cargo workspace + ports & adapters 構成 (`ai-core` / `ai-config` / `ai-store` / `ai-misskey` / `ai-modules` / `ai`)
- 厳格 TOML 設定 (段階的厳格化) + `${env:}` / `${config:}` 値参照 + `AI_CONFIG` 対応
- SQLite 永続化 (rusqlite 単一スレッド + WAL) + `memory.json` マイグレーション
- 内製 Misskey クライアント (API 15 endpoint + Streaming + MFM ビルダ/最小パーサ)
- モジュールフレームワーク (`&self` + 内部可変 + CancellationToken 連動タスク管理)
- capability ポート (aichat 自然言語モジュール実行基盤の抽象)
- モジュール: `core` (部分), `ping`

設計書: `lqvp/ai` 側の検討経緯に基づく (DESIGN.md v4)。

## ビルド

```sh
cargo build --workspace
cargo test --workspace
```

## 動かす

`config.toml` を用意 (TS 版 `example.config.toml` 互換のトップレベル構造):

```toml
[server]
host = "https://your-misskey.example.com"

[bot]
token = "your-access-token"
master = "your-username"
memoryDir = "data"
```

```sh
cargo run -p ai
# または設定パスを指定
AI_CONFIG=/path/to/config.toml cargo run -p ai
```

## Docker

```sh
docker build -t ai-rs .
docker run -v ./data:/data -v ./config.toml:/config.toml:ro ai-rs
```

## ロードマップ (設計書 §10)

- [x] Phase 0: 骨格 + 技術スパイク基盤
- [ ] Phase 1: 単純モジュール一括移植 (dice/fortune/time-signal/timer/...)
- [ ] Phase 2: 中規模モジュール (keyword/talk/reminder/...)
- [ ] Phase 3: 描画基盤 (`ai-render`) + maze/chart/kiatsu
- [ ] Phase 4: reversi
- [ ] Phase 5: earthquake_warning (`ai-earthquake` + actor)
- [ ] Phase 6: weather
- [ ] Phase 7: aichat
- [ ] Phase 8: 本番移行
 (feat: Phase 0 — workspace骨格・コアランタイム・Misskeyクライアント・SQLite永続化)
