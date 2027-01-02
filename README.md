# ai-rs

[lqvp/ai](https://github.com/lqvp/ai) (Misskey Bot / AiOS 藍) の Rust フル再実装。

## ステータス

**全モジュール移植済み**。TypeScript 版 `src/modules/registry.ts` に登録されている 33 モジュールをすべて搭載し、同じ登録順 (反応優先度) で動作する。

現在の構成:

- Cargo workspace + ports & adapters 構成 (`ai-core` / `ai-config` / `ai-store` / `ai-misskey` / `ai-modules` / `ai-render` / `ai`)
- 厳格 TOML 設定 + `${env:}` / `${config:}` 値参照 + `AI_CONFIG` 対応
- SQLite 永続化 (rusqlite 単一スレッド + WAL) + `memory.json` からの自動マイグレーション
- 内製 Misskey API/Streaming クライアントと MFM ビルダ/構文検出
- モジュールフレームワーク (`&self` + 内部可変 + CancellationToken 連動タスク管理)
- capability ポート (aichat からモジュール機能を LLM ツールとして実行)
- pure Rust 画像レンダリング (迷路、投稿数チャート、気圧表、地震マップ)
- musl 静的ビルド + distroless nonroot の Docker イメージ

## できること

### AI 会話・自律行動

- OpenAI 互換 API によるメンション会話 (`aichat`)
- `PLAYBOOK.md` / prompts による人格・振る舞い調整
- 長期記憶、親愛度、思考中リアクション、会話の連投合流・引き際制御
- タイムライン散策 (wander)、スルーを含む人間らしい自律リアクション/返信/投稿、引用/フォロー、定期の独り言
- capability オーケストレーターによる自然言語のモジュール実行
- Misskey 操作ツールと外部 MCP ツール呼び出し (streamable HTTP / stdio)
- `@user@host` のリモートユーザー解決と直近投稿の要約、読み取り/書き込みの分離、T1 grounding、確認待ちの永続化と write の exactly-once 台帳、自律機能の kill switch
- Gemini-Web2API の MCP サーバー (`gemini_web2api`) による master 向けの Web 検索・画像生成・音楽生成・動画生成・Deep Research
- 生成メディアの汎用 Misskey アップロード (`misskey_upload_file`) と、`misskey_create_note` の `fileIds` による添付。生成メディアは `memoryDir/media` に 1 時間だけ一時保存する
- InstaBox の hosted MCP によるクラウド Linux VM（root、Docker、apt、スナップショット）の利用。無料プランでは Linux のみで、macOS/Xcode は Pro が必要
- 複数ツール呼び出しの並列実行、誤返信の自己削除・再返信 (`[[RETRACT_PREVIOUS]]`)
- 定期的な自己振り返り (growth journal) で最近の会話・記憶・改善依頼から改善メモを生成
- バックグラウンドのサブエージェントで長い調査・計算を任せ、先に返信して結果を後から投稿
- master 確認付きの高権限 Misskey 操作（通常の master ターンでのノート作成・生成メディア添付は確認なし）

### ゲーム・ユーティリティ

- リバーシ、数当て、数取り、迷路、ダイス、おみくじ
- タイマー、リマインダー、天気予報、顔文字/絵文字生成
- 呼び名設定、親愛度に応じた会話反応、記憶引継ぎ
- `info` による稼働情報、`modules` による搭載モジュール一覧

### 自動投稿・インスタンス補助

- ランダム投稿、アンケート、日付変わり投稿、スリープ復帰報告
- タイムライン固有名詞の学習投稿、新着カスタム絵文字まとめ
- インスタンス投稿数チャート、サーバー負荷監視、新リリース通知
- 初投稿歓迎、フォロバ、誕生日/バレンタイン応答

### 防災

- Wolfx / P2P / 気象庁 XML による EEW、地震情報、津波、南海トラフ等特別情報
- 震源・震度情報マップ、震度速報マップ、EEW 波到達予測マップ
- 気圧低下警報と気圧予報表 (`kiatsu`)
- 強震モニタ揺れ検知・観測値オーバーレイは `kyoshinEnabled` ゲート付き (公開/連合 bot では有効化禁止)

TypeScript 版との詳細な違い、モジュール一覧、既知の制約は [docs/typescript-comparison.md](docs/typescript-comparison.md) を参照。

## 必要なもの

- Rust stable (ローカル実行/開発時)
- Misskey 互換サーバーと bot アカウントのアクセストークン
- aichat を使う場合は OpenAI 互換 API のキー/エンドポイント

Node.js、pnpm、MeCab、native canvas は不要。

## 設定

`config.toml` を用意する。主要な設定例は [example.config.toml](example.config.toml)。

最小例:

```toml
[server]
host = "https://your-misskey.example.com"

[bot]
token = "your-access-token"
master = "your-username"
memoryDir = "data"
```

bot と Misskey が同じホストで動いている場合は、`internalHost` で API/WebSocket の接続先だけを内部 URL にできる。`host` はアカウントのホスト表記や URL 生成に使われるため変更しない。

```toml
[server]
host = "https://your-misskey.example.com"
internalHost = "http://host.docker.internal:3123" # Docker コンテナからホストの Misskey へ
```

`internalHost` は公開側の `host` と同じ Misskey を指すことを確認して使う。`http://` を指定するとトークンや URL プレビューのクエリが平文で流れるため、同一ホストや信頼できるネットワーク内に限る。Linux の Docker Engine では `host.docker.internal` が自動で解決されないため、`docker run` では `--add-host=host.docker.internal:host-gateway` を、Compose では `extra_hosts` を追加する。

aichat を使う場合:

```toml
[llm.openai]
apiKey = "sk-..."
# baseUrl = "https://api.openai.com/v1"
# model = "gpt-4o-mini"

[aichat]
enabled = true
# playbookPath = "data/PLAYBOOK.md" # 省略時は memoryDir/PLAYBOOK.md
# playbookMaxChars = 12000         # 省略時の上限は 12000 字

[aichat.selfImprovement]
enabled = true
intervalHours = 12
# outputPath = "data/aichat-growth.md"
# requestsPath = "data/REQUESTS.md"
# injectToPrompt = true

[aichat.subagent]
enabled = true
maxConcurrent = 2
timeoutSeconds = 300
# maxRounds = 0              # 0 で無制限（未設定は既定 6）
```

設定は起動時に検証される。トップレベルの未知セクション、各セクションの未知キー、型違いはすべてエラーになり、bot は起動しない。TS 版のキー名をそのまま書くと起動エラーになるため、キー名は `example.config.toml` を基準にする（主な違いは [docs/typescript-comparison.md](docs/typescript-comparison.md) を参照）。`token = "${env:MISSKEY_TOKEN}"` のような環境変数参照も使える。

エラー通知には `[sentry]` を使う。`enabled = true` と `dsn` を設定すると、Rustrak などの Sentry 互換エンドポイントへ ERROR レベルのイベントとパニックを送る（トレースは送らない）。`environment` は任意。DSN が欠落・不正な場合は警告して Sentry だけ無効化し、起動は継続する。

```toml
[sentry]
enabled = true
dsn = "https://public-key@rustrak.example.com/1"
environment = "production"
```

### 生成・検索ツール (Gemini-Web2API MCP)

`gemini_web2api` の MCP サーバー (streamable HTTP) は master 限定で、`web_search` / `generate_image` / `generate_music` / `create_video_task` / `get_video_status` / `start_deep_research` / `get_deep_research` を allowlist で公開しています。画像は MCP の image content としてツール結果の後に LLM に渡され、音声・動画・resource は MIME タイプや長さなどのメタデータをテキストに残します。設定例は [example.config.toml](example.config.toml)、設計は [docs/adr/0009-gemini-web2api-mcp.md](docs/adr/0009-gemini-web2api-mcp.md) です。以前の AIO Sandbox サポートは削除済みで、[docs/adr/0007-aio-sandbox.md](docs/adr/0007-aio-sandbox.md) は歴史記録です。旧 `tools/agent-toolbox/` は自作 MCP サーバーの実装として残しています。

## 動かす

```sh
cargo run -p ai
# または設定パスを指定
AI_CONFIG=/path/to/config.toml cargo run -p ai
```

`memoryDir` に TS 版の `memory.json` がある場合は初回起動時に SQLite (`memory.sqlite3`) へ自動インポートされる。インポート後も `memory.json` は残るが、Rust 版の正データは SQLite で、JSON へは書き戻さない。

## Docker

```sh
docker build -t ai-rs .
docker run --add-host=host.docker.internal:host-gateway -v ./data:/data -v ./config.toml:/config.toml:ro ai-rs
```

ランタイムは musl 静的バイナリ + distroless nonroot。シェル・パッケージマネージャ・Node.js は入らない。stdio MCP を同コンテナで動かす用途には向かないため、remote MCP (streamable HTTP) を使う。

## 開発・検証

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace --release
```

CI は fmt / clippy(-D warnings) / doc(-D warnings) / test / boot smoke / release build を実行する。詳しい開発規約は [AGENTS.md](AGENTS.md)。

## ドキュメント

- [TypeScript 版との違いと機能一覧](docs/typescript-comparison.md)
- [地震レンダラー設計書](docs/earthquake-renderer-design.md) — 実装済み機能の設計背景・データソース・法的制約
- [Phase 0 技術スパイク報告](docs/spikes.md) — 描画/MCP/形態素解析の初期検証記録 (歴史資料)
