# ADR 0001: agent-toolbox MCP サーバーによる汎用ツール実行と Markdown メモ

> 2026-12-30: AIO Sandbox への移行は撤回され、ai-rs の AIO Sandbox サポートは削除された（[ADR 0007](0007-aio-sandbox.md) は歴史記録）。この ADR は当時の設計記録として残す。

- 日付: 2026-12-21
- 状態: 採用

## 背景

ai-rs の aichat は、dice/fortune/timer/kiatsu/weather、Misskey 操作、ノート検索、memory_search、Exa/Kagi、MCP など、あらかじめ定義した capability とツールだけで動いている。自然言語の依頼に対して、LLM がその場で計算・集計・調査のコードを書いたり、任意の API を叩いたり、メモを残したりする自由度はない。

mugi（Devin 上の Bot）は、自然言語の依頼を読んで自分で段取りを決め、Python スクリプトや Web 検索、API 呼び出しを組み合わせて結果を返し、Markdown のメモを読み書きして育てている。ai-rs でも同じように「ツール定義にない依頼」を自然言語から処理できるようにしたい。

また、PLAYBOOK は `playbook.rs` の `DEFAULT_MAX_CHARS = 2000` で切り捨てられる。mugi の PLAYBOOK は約 7000 字あり、運用で追記したルールをそのまま置けない。

## 決定

1. **agent-toolbox を MCP サーバー（streamable-http）として sidecar で動かす**
   - 実装は `tools/agent-toolbox/`（Python 3 標準ライブラリのみ）。
   - ツール: `run_python`、`read_file`、`write_file`、`list_files`、`reload_tools`。`reload_tools` はワークスペースの `plugins/` に置かれたプラグインを再読み込みする。プラグイン機構の詳細は ADR 0005 を参照する。
   - stick では docker-compose の `agent-toolbox` サービスとして起動し、ai-app と同じ compose ネットワーク内でのみ到達可能にする（ホストや tailnet へポートを公開しない）。
   - ai-rs 側は既存の MCP クライアント設定だけで接続する（Rust 側の新規ツール実装は不要）。
   - 設定は master 限定（`allowNonMaster = false`）かつ第三者コンテキスト無効（`allowInThirdPartyContext = false`）。
2. **Markdown メモの置き場を workspace にする**
   - コンテナ内 `/workspace` をホストの `agent-workspace/` にマウントする。
   - Bot は `read_file` / `write_file` / `list_files` で `MEMORY.md` やノートを読み書きする。mugi-memory の Markdown 運用に相当する。
3. **PLAYBOOK の文字数上限をデフォルト 12000 に上げ、`aichat.playbookMaxChars` で設定可能にする**
   - TS parity からの意図的な変更。mugi 風の長い運用ルールを書けるようにする。

## 代替案

- **ai-rs ネイティブに exec/HTTP/file capability を実装する**: 統制はしやすいが工数が大きく、サンドボックス（コンテナ外のコマンド実行やネットワーク制限）を別途用意する必要がある。MCP の既存経路でまず検証し、必要ならネイティブへ移す。
- **外部エージェント（Devin/DSH など）へ委譲する**: 実装は軽いが、外部依存・認証・コスト・遅延が増え、ai-rs 内で完結しない。将来の選択肢としては残す。

## セキュリティ上の前提

- toolbox は master（検証済み user id）からの直接の会話でのみ公開する。第三者コンテキストを含むターンでは MCP サーバー自体が無効になる。
- toolbox コンテナにはトークンや秘密情報を渡さない。Misskey への書き込みは既存の misskey capability（確認フロー付き）を使う。
- コンテナは非 root（uid 65532）、`read_only: true`、`/tmp` は tmpfs、`cap_drop: ALL`、`no-new-privileges`、メモリ・PID 上限付きで動かす。
- `run_python` は timeout（最大 20 秒）、出力切り捨て、RLIMIT によるメモリ・ファイルサイズ制限を行う。ネットワークは公開 API の調査のために許可するが、秘密情報は置かない。
- `read_file` / `write_file` / `list_files` は workspace 外へのパストラバーサルを拒否する。
- MCP のツール結果は ai-rs 側で最大 4000 文字に切り捨てられる。

## 運用

- 設定例（`config.toml`）:

```toml
[aichat]
playbookMaxChars = 12000

[aichat.tools.mcpServers.agent_toolbox]
url = "http://agent-toolbox:8791/mcp"
type = "streamable-http"
timeoutMs = 25000
allowTools = ["run_python", "read_file", "write_file", "list_files", "reload_tools", "plugin_*"]
allowNonMaster = false
allowInThirdPartyContext = false
maxCallsPerTurn = 0  # 0 で無制限（未設定は既定 4）
maxToolsPerServer = 32
```

- `timeoutMs` は ai-rs 側で HTTP/stdio の実リクエストタイムアウトに使われる（未設定時の既定は30秒）。`initialize` / `tools/list` の discovery は固定30秒で、`timeoutMs` は主に `tools/call` に掛かる。toolbox 側の `run_python` の上限は `timeout_seconds` で別に決まる。
- compose 例と sidecar の起動方法は `tools/agent-toolbox/README.md` を参照する。
- `agent-workspace/` はホスト側でバックアップ対象にする。秘密情報は置かない。

## 制約と今後

- toolbox の `run_python` は認証済み Misskey API を呼べない。認証が必要な操作は既存の misskey ツール・capability を使う。
- 外部ネットワークへの送信ができるため、master 以外に公開しないことと、秘密情報を workspace に置かないことを運用条件とする。
- 使ってみてネイティブ実装へ移すか、外部エージェント委譲を併用するかを再評価する。
