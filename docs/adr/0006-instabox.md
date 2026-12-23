# ADR 0006: InstaBox の hosted MCP を藍に接続する

- 日付: 2026-12-23
- 状態: 採用

## 背景

agent-toolbox は `run_python` とワークスペースのファイル操作を提供するが、実行環境は bot 本体と同じ Linux コンテナ内に閉じている。root 権限、Docker、apt、OS 全体のツールチェーンが必要な作業や、Xcode のような OS 固有のビルドは、このローカル sandbox では行えない。

InstaBox はクラウドの Linux VM を API と hosted MCP サーバーで提供し、`exec`、ファイル読み書き、suspend/resume、スナップショット、削除、使用量確認を行える。藍はすでに MCP クライアントを持っているため、専用の sidecar や CLI ラッパーを増やさずに接続できる。

ただし、2026-12-23 時点のアカウントは free プランで、利用できるのは Linux VM のみである。macOS VM と Xcode は Pro プランが必要になる。

## 決定

1. **InstaBox の hosted MCP をそのまま接続する**
   - URL は `https://api.instabox.sh/mcp`（streamable-http）。
   - 認証は `X-API-Key: ${env:INSTABOX_API_KEY}`。API キーはリポジトリや PLAYBOOK に書かず、本番は docker compose の環境変数で渡す。
   - 専用キーは `ai-rs` という名前で作成し、必要なスコープ（`machines:read`、`machines:write`、`machines:delete`、`images:read`、`images:write`）だけを付与する。スナップショット削除は公開しないため `images:delete` は付けない。
2. **公開するツールを明示的に絞る**
   - `list_machines`、`get_machine`、`create_machine`、`exec`、`read_file`、`write_file`、`suspend_machine`、`resume_machine`、`delete_machine`、`save_snapshot`、`list_snapshots`、`get_usage`。
   - `allowNonMaster = false` と `allowInThirdPartyContext = false` を設定し、master 以外と第三者コンテキストでは MCP サーバー自体を公開しない。
   - `list_machines`、`get_machine`、`get_usage`、`list_snapshots`、`read_file` は ToolPolicy 上も read-only 扱いにし、1ターン2回の書き込み枠を消費しないようにする。`create_machine`、`exec`、`write_file`、`delete_machine`、`save_snapshot` などは write 扱いのままにする。
3. **MCP の `timeoutMs` を実際のリクエストタイムアウトに使う**
   - これまで ai-rs の MCP クライアントは HTTP 30 秒固定で、`timeoutMs` を保存するだけで使っていなかった。
   - InstaBox の `create_machine` は最大 600 秒、`exec` は `timeout_seconds` で最大 600 秒待てるため、`McpServerConfig.timeout_ms` を HTTP と stdio の両クライアントへ渡す。`initialize` / `tools/list` の discovery は固定30秒にし、`timeoutMs` は主に `tools/call` に掛ける。これでサーバー到達不能時にターンが長時間止まるのを防ぐ。
   - InstaBox には `timeoutMs = 620000` を設定する。それでも長い処理は `create_machine` を `wait: false` にして `get_machine` でポーリングし、`exec` はバックグラウンド起動とポーリング、または分割実行にする。
4. **PLAYBOOK で運用を明示する**
   - まず `get_usage` でプランと残量を確認する。
   - VM は必要なときだけ作り、`create_machine` は `wait: false`、確認は `get_machine`、不要になったら `delete_machine` で削除する。
   - VM に秘密情報を置かず、長い処理は分割・バックグラウンド化する。
   - 無料プランでは macOS/Xcode が使えないことを伝え、必要なら Pro プランを案内する。

## 代替案

- **agent-toolbox に InstaBox CLI/API のラッパーを追加する**: bot が自分でプラグインとして作れるが、hosted MCP と機能が重複し、認証情報を toolbox 側にも渡す必要がある。まず hosted MCP で足りるため採用しない。
- **専用の InstaBox MCP sidecar を自作する**: 許可ツールやコスト上限を厳密に制御できるが、認証・再試行・API 追従の運用が増える。必要になったら再検討する。
- **macOS 対応のために Pro プランへ自動で切り替える**: 課金を伴うため、設定やコードではなく運用者の判断にする。

## セキュリティ境界と制約

- InstaBox の API キーは VM の作成・削除・イメージ操作ができる。master 限定、第三者コンテキスト無効、ツール allowlist を必須にする。
- VM 内は bot が任意のコマンドを実行できる前提であり、信頼できない環境として扱う。秘密情報を置かず、`delete_machine` で不要な VM を残さない。
- free プランは 1 台、4 vCPU / 8 GiB / 20 GiB、スナップショット 5 件などの上限がある。起動回数・実行時間・使用量を `get_usage` で確認する。
- hosted MCP の認証情報は docker compose の環境変数で渡し、`config.toml` には `${env:INSTABOX_API_KEY}` だけを書く。`.env` はリポジトリに置かず、ホスト上で権限を絞る。
- macOS VM と Xcode は Pro プランの機能であり、free プランの Linux VM では iOS ビルドを行えない。

## 運用

- 本番の `config.toml` に `[aichat.tools.mcpServers.instabox]` を追加し、`INSTABOX_API_KEY` を compose の環境変数で渡す。
- キーのローテーション時は `instabox keys create` で新しいキーを作り、`.env` を更新して app を再起動する。古いキーは `instabox keys rm <key-id>` で失効させる。
- 接続確認は `list_machines` または `get_usage` で行い、VM を作ったテストでは最後に `delete_machine` で削除する。
