# agent-toolbox

> 2026-12-23: 本番のエージェントサンドボックスは AIO Sandbox に移行しました（[docs/adr/0007-aio-sandbox.md](../../docs/adr/0007-aio-sandbox.md)）。このディレクトリは旧 agent-toolbox の実装で、比較とロールバックのために残しています。

ai-rs の master 向け会話から、Python 実行とワークスペース内のファイル操作を行うための小さな MCP サーバーです。Python 3 の標準ライブラリだけで動き、外部依存はありません。

## 構成

| ファイル | 内容 |
| --- | --- |
| `server.py` | MCP サーバー本体（streamable-http、JSON-RPC） |
| `Dockerfile` | Python 3.12 slim、uid/gid 65532 の非 root 実行 |
| `tests/test_server.py` | ツール関数と HTTP 経由の JSON-RPC のテスト |

## 起動

### ローカルで起動

```bash
mkdir -p ./agent-workspace
TOOLBOX_WORKSPACE="$PWD/agent-workspace" python3 tools/agent-toolbox/server.py
```

既定では `127.0.0.1:8791` で待ち受けます。ワークスペースは起動時に作成されます。別のアドレスで待ち受けたい場合は `TOOLBOX_BIND` を指定してください。

### Docker で起動

```bash
mkdir -p ./agent-workspace
sudo chown -R 65532:65532 ./agent-workspace
docker build -t agent-toolbox tools/agent-toolbox
docker run --rm --name agent-toolbox \
  -p 127.0.0.1:8791:8791 \
  --read-only \
  --tmpfs /tmp:rw,noexec,nosuid,size=64m \
  -v "$PWD/agent-workspace:/workspace" \
  agent-toolbox
```

`--read-only` はコンテナのルートファイルシステムを読み取り専用にします。`run_python` の一時ディレクトリは `/tmp` に作られるため、tmpfs をマウントしてください。ワークスペースを読み取り専用にしたい場合は、ボリュームの指定に `:ro` を付けてください。

bind mount 先のホストディレクトリは、コンテナ内で動く uid/gid 65532 が書き込める所有者・権限にします。イメージ内の `/workspace` の `chown` は bind mount すると隠れるため、ホスト側で `sudo chown -R 65532:65532 ./agent-workspace` を実行してください。読み取り専用で使う場合は `:ro` を付ければ所有権の変更は不要です。

### docker compose で起動

ai-rs と同じ内部ネットワークにだけ参加させ、ホストや tailnet へポートを公開しません。

```yaml
services:
  agent-toolbox:
    build: ./tools/agent-toolbox
    restart: unless-stopped
    read_only: true
    environment:
      - TOOLBOX_BIND=0.0.0.0
    tmpfs:
      - /tmp:rw,noexec,nosuid,size=64m
    volumes:
      - ./agent-workspace:/workspace
    cap_drop:
      - ALL
    security_opt:
      - no-new-privileges:true
    mem_limit: 768m
    pids_limit: 128
    expose:
      - "8791"
    networks:
      - internal

networks:
  internal:
    internal: true
```

`internal: true` のネットワークでは ai-rs からは到達できますが、toolbox から外部ネットワークへは出られません。`run_python` から公開 API を調べたい場合は、その用途に限って外向き通信を許可するネットワークを使ってください。

compose で使う場合も、ホスト側の `./agent-workspace` をコンテナの uid/gid 65532 が書き込めるように準備してください（例: `sudo chown -R 65532:65532 ./agent-workspace`）。読み取り専用で使う場合はボリュームに `:ro` を付けます。

## 環境変数

| 変数 | 既定値 | 説明 |
| --- | --- | --- |
| `TOOLBOX_PORT` | `8791` | 待ち受けポート |
| `TOOLBOX_WORKSPACE` | `/workspace` | ファイルツールのルート。起動時に存在しなければ作成する |
| `TOOLBOX_BIND` | `127.0.0.1` | 待ち受けアドレス。コンテナでは `0.0.0.0` を明示する |

## ai-rs からの接続

`config.toml` の設定例です。toolbox は master 限定で公開します。

```toml
[aichat.tools.mcpServers.agent_toolbox]
url = "http://agent-toolbox:8791/mcp"
type = "streamable-http"
timeoutMs = 25000
allowTools = ["run_python", "read_file", "write_file", "list_files", "reload_tools", "plugin_*"]
allowNonMaster = false
allowInThirdPartyContext = false
maxCallsPerTurn = 0  # 0 で無制限（未設定は既定 4）
maxToolsPerServer = 10
```

`timeoutMs` は ai-rs 側の HTTP/stdio リクエストタイムアウトとして使われます（未設定時は30秒）。toolbox の `run_python` は `timeout_seconds` で別に制限されます。

`type` は ai-rs の `McpServerConfig` が読むキーです。`allowNonMaster = false` と `allowInThirdPartyContext = false` により、master 以外の利用者と第三者コンテキストを含むターンでは MCP サーバーが公開されません。プラグインを呼ぶには、`allowTools` に `reload_tools` と `plugin_*`（または個別のプラグイン名）を入れてください。`maxToolsPerServer` は公開するツール数の上限なので、プラグインを増やす場合は必要に応じて見直します。

## HTTP と JSON-RPC

- `GET /health` は `200` で `{"status":"ok"}` を返します。
- `POST /mcp` が JSON-RPC のエンドポイントです。ステートレスで、セッション ID は発行しません。
- `POST /mcp` は `Content-Type: application/json` を必須とし、その他の形式は `415` を返します。ブラウザからの呼び出しには対応せず、`Origin` ヘッダーがある要求には `403` を返します。クライアント認証はないため、信頼できるローカル環境や内部ネットワークに限って公開してください。
- `initialize`、`notifications/initialized`、`tools/list`、`tools/call` を処理します。
- `notifications/initialized` は `202` と空のボディを返します。
- 未知のメソッドは JSON-RPC エラー `-32601`、不正な JSON は HTTP `400` と JSON-RPC エラー `-32700` を返します。
- ツールの不明な名前や引数エラーは、プロトコルエラーではなく `{"content":[{"type":"text","text":"..."}],"isError":true}` で返します。

`initialize` の例です。

```bash
curl -sS http://127.0.0.1:8791/mcp \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"curl","version":"0.1.0"}}}'
```

`tools/call` の例です。

```bash
curl -sS http://127.0.0.1:8791/mcp \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"run_python","arguments":{"code":"print(1 + 1)"}}}'
```

## ツール

### `run_python`

引数は `code`（必須、string）と `timeout_seconds`（任意、integer 1〜20、既定 15）です。`timeout_seconds` の綴りに注意してください。

```json
{
  "code": "print('hello')",
  "timeout_seconds": 15
}
```

Python 3 をシェルを経由せずに起動し、一時ディレクトリを cwd と `HOME` にします。環境変数は `PATH`、`HOME`、`TMPDIR`、`LANG=C.UTF-8`、`AGENT_WORKSPACE` だけです。`AGENT_WORKSPACE` はワークスペースのルートを指します。

stdout と stderr をまとめて終了コードとともに返します。出力は約 8000 文字で切り、切り捨てた場合はその旨を書きます。timeout を超えたプロセスはプロセスグループごと kill されます。`resource.setrlimit` が使える環境ではメモリを 512 MiB、ファイルサイズを 16 MiB に制限しています。プロセス数の上限はコンテナの `pids_limit` に任せます。

### `read_file`

引数は `path`（必須、string）と `max_chars`（任意、integer、既定 8000）です。

ワークスペース内の相対パスだけを受け付けます。絶対パス、`..` を含むパス、シンボリックリンク経由でワークスペースの外へ出るパスは拒否します。存在しないファイルやディレクトリを指定すると `isError` です。256 KiB を超えるファイルは拒否し、内容は UTF-8 として読みます。不正なバイト列は置換文字にします。`max_chars` を超えた内容は切り捨て、その旨を書きます。

### `write_file`

引数は `path`（必須、string）、`content`（必須、string）、`mode`（任意、`overwrite` または `append`、既定 `overwrite`）です。

ワークスペース内の相対パスだけを受け付けます。親ディレクトリがなければ作成します。既存の対象が通常ファイルでない場合（ディレクトリ、FIFO など）は拒否します。`content` は UTF-8 で 256 KiB までです。成功すると書き込んだバイト数とモードを返します。

### `list_files`

引数は `path`（任意、string、既定 `.`）です。

指定したディレクトリ配下のファイルを、ワークスペースからの相対パスで再帰的に列挙します。深さは 4、件数は 200 ファイルまでで、シンボリックリンクは一覧から除外します。深さ上限または件数上限で打ち切った場合は、それぞれ区別してその旨が出力されます。

### `reload_tools`

引数はありません（`{}` を渡します）。

ワークスペースの `plugins/` ディレクトリを再走査し、プラグインツールのレジストリを更新します。読み込んだツール名と、スキップしたファイルの理由を返します。プラグインファイルを追加・変更したあとに呼んでください。サーバー起動時にも一度同じ走査を行います。

## プラグイン

bot が自分でツールを追加・改善するための仕組みです。コアの `server.py` は人間が管理し、bot はワークスペース内の `plugins/` に Python ファイルを書いて `reload_tools` で有効化します。`server.py` を変更する必要はありません。

### 置き場所とファイル契約

- プラグインは `<workspace>/plugins/` に置きます（例: `/workspace/plugins/plugin_weather.py`）。ディレクトリがなければプラグインはありません。
- 1 プラグイン = 1 Python ファイルです。ファイル名の stem と `TOOL_NAME` を一致させます。
- 通常ファイルのみを読み込みます。プラグインディレクトリやファイルのシンボリックリンクはスキップし、1 ファイル 256 KiB 以下、最大 20 プラグインまでです。
- `reload_tools` は読み込んだ時点のプラグインソースをスナップショットとして保持し、実行時はそのソースを使います。ファイルを変更・削除しても、次に `reload_tools` を呼ぶまで実行結果には反映されません。
- ファイル先頭付近に次のトップレベル代入と関数を置きます。メタデータは AST と `ast.literal_eval` で読み取り、**ロード時や一覧取得時にプラグインのコードは実行しません**。

| 項目 | 必須 | 内容 |
| --- | --- | --- |
| `TOOL_NAME` | 必須 | 文字列。`^plugin_[a-z][a-z0-9_]{0,32}$` に一致し、ファイル名の stem と一致する。組み込みツール名（`run_python`、`read_file`、`write_file`、`list_files`、`reload_tools`）は禁止。MCP の公開名が 64 字を超えないよう、この長さに制限する |
| `DESCRIPTION` | 必須 | 空でない文字列。1000 文字以内 |
| `INPUT_SCHEMA` | 必須 | JSON シリアライズ可能な dict。`type` は省略または `"object"`。`properties` があれば dict、`required` があれば文字列の list |
| `TIMEOUT_SECONDS` | 任意 | 1〜20 の整数（bool 不可）。既定は 15 |
| `def run(arguments, workspace):` | 必須 | トップレベルの通常の関数定義（`async def` と lambda は非対応）。`arguments` は dict、`workspace` は `pathlib.Path`。2 引数で呼べること（`def run(*args)` や `def run(arguments, *args)` は許容、3 引数が必須の定義は不可） |

`TOOL_NAME` の重複や組み込み名との衝突、構文エラー、メタデータの欠落・不正、サイズ超過などがあるファイルはサーバーを落とさずスキップし、`reload_tools` の結果に理由を表示します。

例です。

```python
TOOL_NAME = "plugin_weather"
DESCRIPTION = "Fetch a short weather summary for a city."
INPUT_SCHEMA = {
    "type": "object",
    "properties": {
        "city": {"type": "string", "description": "City name."},
    },
    "required": ["city"],
}
TIMEOUT_SECONDS = 15

def run(arguments, workspace):
    city = arguments["city"]
    return f"weather for {city}"
```

### 実行フロー

1. `write_file` で `plugins/plugin_xxx.py` を書く（workspace 内なので既存のパス制限を通過します）。
2. `run_python` で同じロジックを試すか、プラグインファイルを直接 import して動作を確認する。
3. `reload_tools` を呼び、読み込み結果とスキップ理由を確認する。
4. 次のターンで `tools/list` に現れたプラグインツールを呼ぶ。

ai-rs の `ToolPolicy` は回数上限を設けていません。`reload_tools` は read-only 扱いですが並列実行はされません。作成フローの `write_file` → `run_python` → `reload_tools` は同じターンに実行でき、プラグインの呼び出しは `tools/list` の反映が次のターンになるため次のターンから使えます。

プラグインは `run_python` と同じ隔離プロセス方式で実行します。シェルは使わず、一時ディレクトリを cwd と `HOME` にし、最小限の環境変数、RLIMIT、timeout、出力の 8000 文字切り捨てを適用します。子プロセスには `arguments`（dict）と `workspace`（`pathlib.Path`）を渡します。戻り値が文字列ならそのまま返し、それ以外は JSON 文字列にして返します。子プロセスは戻り値だけを一時ファイルに書き、親は終了コード 0 のときだけそのファイルを読みます。`run` 内の `print` などの標準出力は結果に混ぜず、stderr に流します。長い結果は約 8000 文字で切り捨て、`... (result truncated: N chars omitted)` のようなマーカーを付けます。例外や timeout などのエラーは `isError: true` で詳細（traceback など）を返します。プラグインのトップレベルコードは、実行時に子プロセス内で走ります。`sys.path` にはワークスペースが追加されるため、ワークスペース内のヘルパーモジュールを import できます。

### 注意

- プラグインは toolbox と同じ権限（コンテナ内の同じ uid、同じネットワーク、同じファイルアクセス）で動きます。完全なサンドボックスではありません。
- プラグインやワークスペースに秘密情報を置かず、秘密情報を外部へ送るプラグインを書かないでください。
- toolbox は master 限定で公開します。`allowNonMaster = false` と `allowInThirdPartyContext = false` を維持し、ポートをホストや tailnet、インターネットへ公開しません。
- プラグインは bot が書くコードとして扱い、追加・変更時は `reload_tools` の結果とコードを確認してください。`server.py` は bot に編集させず、人間がレビューして管理します。
- `maxToolsPerServer` の既定値は 10 です。組み込みツール 5 個（`run_python`、`read_file`、`write_file`、`list_files`、`reload_tools`）を含むため、既定ではプラグインは 5 個まで公開されます。それ以上を同時に使う場合は、`maxToolsPerServer` を増やしてください。

## セキュリティ上の注意

- toolbox は master 限定で公開します。`allowNonMaster = false` と `allowInThirdPartyContext = false` を設定し、ポートをホストや tailnet、インターネットへ公開しません。サーバー自身には認証と TLS がありません。外部に出す必要がある場合は、認証付きのリバースプロキシと TLS を前段に置きます。
- コンテナや環境変数に秘密情報を置きません。`run_python` には最小限の環境変数しか渡しませんが、同じ uid でコンテナ内のファイルを読めます。完全なサンドボックスではありません。
- ワークスペースには秘密情報を置きません。`/workspace` だけをマウントし、Docker ソケットやホストのディレクトリを渡しません。メモのバックアップはホスト側で行います。
- コンテナは非 root（uid/gid 65532）、`read_only: true`、`/tmp` の tmpfs、`cap_drop: ALL`、`no-new-privileges`、メモリと PID の上限付きで動かします。ファイル書き込みが不要な場合はワークスペースを `:ro` でマウントします。
- `run_python` の分離はシェルを使わないこと、一時ディレクトリ、最小限の環境変数、timeout、出力の切り捨て、RLIMIT による制限です。悪意のあるコードに対する完全な防御ではありません。外向き通信を許可する場合は、公開 API の調査など必要な用途に限定し、秘密情報を置かない前提で運用します。
- ツール結果は ai-rs 側でも最大 4000 文字に切り捨てられます。長い出力やファイルは、ツール側の上限と合わせて扱ってください。

## テスト

リポジトリのルートで実行します。

```bash
python3 -m unittest discover -s tools/agent-toolbox/tests
```

ツール関数の単体テストと、ephemeral port で起動した HTTP サーバーに対する `initialize` → `notifications/initialized` → `tools/list` → `tools/call` の往復を確認します。path traversal の拒否、サイズ上限、append、timeout、出力の切り捨て、不明なツールと引数エラーの `isError` も対象です。
