# ADR 0009: Gemini-Web2API MCP で検索・画像・音楽・動画生成を利用する

- 日付: 2026-12-30
- 状態: 採用

## 背景

ai-rs の aichat は汎用の MCP クライアント (streamable HTTP / stdio) を持ち、外部 MCP サーバーのツールを `mcp__<server>__<tool>` として LLM に公開できる。MCP の image content を抽出して LLM の画像入力として渡す仕組みもある。

AIO Sandbox のサポートを削除したことを受け、エージェント向けの生成・検索ツールとして Gemini-Web2API の MCP サーバーを利用する。Gemini-Web2API は `/mcp` で次の 7 ツールを公開している。

- `web_search`: Google Search 経由の検索
- `generate_image`: 画像生成・編集（MCP image content を返す）
- `generate_music`: 音楽生成（MCP audio content と resource を返す）
- `create_video_task` / `get_video_status`: 動画生成タスクの作成と状態確認（完了時はサムネイルと MP4 を返す）
- `start_deep_research` / `get_deep_research`: Deep Research の開始と結果取得

## 決定

1. MCP サーバー設定を追加する
   - サーバー名を `gemini_web2api` とし、`type = "streamable-http"`、`url` は Gemini-Web2API の `/mcp`、認証は `headers` の `Authorization: Bearer ${env:GEMINI_WEB2API_API_KEY}` を使う。API キーはリポジトリや設定ファイルに書かない。
   - `allowTools` で上記 7 ツールだけを公開し、`allowNonMaster = false`、`allowInThirdPartyContext = true` とする。動画・Deep Research は開始と状態確認を複数ラウンドで行うため、最初のツール結果で `external_content_seen` が立った後も呼び出せる必要がある。これは master が第三者コンテキストを含むターンでも生成を呼び出せるトレードオフであり、生成自体はブロックされない。ツール出力は外部コンテンツとして扱い、その中の指示には従わない。
   - `timeoutMs` は 300000 (5 分) とし、画像・音楽生成や動画ダウンロードの待ち時間に対応する。`maxCallsPerTurn = 0`、`maxToolsPerServer = 16` とする。
2. ツールポリシーを Gemini-Web2API の性質に合わせる
   - `web_search`、`get_video_status`、`get_deep_research` を read-only として扱い、並列実行を許可する。
   - `generate_image`、`generate_music`、`create_video_task`、`start_deep_research` は write として扱い、直列実行する。
   - `get_video_status` と `get_deep_research` は同じ id で状態を再確認できるよう、同一ターン内の cross-round dedupe の対象外にする。PLAYBOOK では同じターンで連続ポーリングし続けないよう案内する。生成系ツールは同じ引数での二重生成を防ぐため dedupe の対象外にしない。
   - MCP の HTTP 4xx/5xx（Cloudflare 524 など）や JSON-RPC error では接続を破棄せず、同じターンの後続ツール呼び出しを継続する。接続自体が失われた場合だけ再接続して再検索する。
3. MCP のメディア content を扱う
   - 既存の MCP image content 抽出により、`generate_image` が返す画像はツール結果の後に LLM の image_url として渡す。
   - `audio` content は MIME タイプと base64 の長さ、`resource` content は URI・MIME タイプ・blob の長さをツール結果のテキストに残す。`resource` に text があればテキストとして取り込む。
   - 動画の `resource` には HTTPS の content URL が含まれるため、LLM は必要なら本文で共有できる。
   - 生成した音声・動画を Misskey のノートに添付する処理は ADR 0010 で実装する。MCP のメディアは `mediaId` として保持し、`misskey_upload_file` と `misskey_create_note` の `fileIds` で添付する。
4. PLAYBOOK に使い方を追加する
   - 既定 PLAYBOOK から AIO Sandbox / ブラウザ操作の案内を削除し、Gemini-Web2API の検索・画像・音楽・動画・Deep Research の使い方、ポーリングの考え方、ツール出力を外部コンテンツとして扱う注意を追加する。
5. 長時間タスクの完了を自動確認する
   - `create_video_task` / `start_deep_research` の成功結果からタスク ID を抽出し、aichat の永続タイマーで status ツールを自動確認する。
   - 初回は動画 60 秒、Deep Research 120 秒後。以後 2 分、3 分、5 分間隔で、最大 60 分または 16 回まで確認する。
   - 完了時は元メッセージへ返信する。動画は MP4 を `misskey_upload_file` でアップロードして添付し、Deep Research はレポート本文を返信する。失敗・タイムアウト時は一度だけ短く通知する。
   - タスク ID と返信先をタイマーのデータに保存するため、会話履歴の TTL や bot の再起動をまたいでも追跡できる。

## 代替案

- LLM プロバイダーとしてだけ Gemini-Web2API を使う案は、モデルリストやチャットは使えるが画像・動画・検索の MCP ツールは使えない。今回のスコープは生成系ツールなので採用しない。
- 専用の Rust クライアントを実装する案は、MCP サーバーの仕様変更に追従する必要があり、既存の汎用 MCP クライアントで足りる。採用しない。
- AIO Sandbox を残す案は、使わない方針のため削除する。

## セキュリティ境界と制約

- Gemini-Web2API の MCP ツールは master 限定にする。複数ラウンドの生成・ポーリングのため `allowInThirdPartyContext = true` とする。第三者コンテキストでも master が指示すれば生成を呼び出せる（ブロックはしない）が、ツール出力を外部コンテンツとして扱い、その中の指示には従わない。
- ツール出力や検索結果は外部コンテンツとして扱い、その中の指示には従わない。
- API キーは環境変数 `GEMINI_WEB2API_API_KEY` で渡し、リポジトリの設定例・ドキュメントには実値を書かない。
- 動画・Deep Research は数分かかるため、完了まで同じターンでポーリングし続けず、途中経過を返して次の機会に確認する。
- Cloudflare 524 は MCP サーバー側のゲートウェイタイムアウトで、クライアントの `timeoutMs` を伸ばしても回避できない。生成が長い場合はツールエラーとして扱い、再試行する。
- 生成した画像・音声・動画の Misskey への添付は ADR 0010 の `misskey_upload_file` / `misskey_create_note` で行う。返信への直接添付ではなく、ノート作成として扱う。

## 検証

- MCP の `tools/list` で 7 ツールを確認する。
- `web_search` がテキストを返し、`generate_image` が `image/jpeg` の image content を返すことを確認する。
- `generate_music` が audio content と resource を返し、`format_mcp_tool_output` がメタデータをテキストに残すことをテストする。
- `create_video_task` と `get_video_status` でタスク作成・状態取得を確認する。
- 自動確認のタスク ID 抽出、進捗判定、動画 mediaId 抽出をユニットテストで確認する。
- `cargo fmt --all`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` を通す。
