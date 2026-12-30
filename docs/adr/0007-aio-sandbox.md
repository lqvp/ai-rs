# ADR 0007: エージェントサンドボックスを AIO Sandbox に移行する

- 日付: 2026-12-23
- 状態: 廃止 (2026-12-30)

> 2026-12-30: AIO Sandbox を使わない方針になり、ai-rs の AIO Sandbox 固有サポート（設定例・ツールポリシー・PLAYBOOK・ドキュメント）を削除した。この ADR は当時の設計記録として残す。汎用 MCP クライアントと MCP 画像 content 対応は残る。

## 背景

agent-toolbox は Python 標準ライブラリだけで書いた自作 MCP サーバーで、bot は `run_python`、`read_file`、`write_file`、`list_files`、`reload_tools` と `plugins/` のプラグインで作業してきた。一方で、次の要望が出てきた。

- シェル、Python、Node、curl、wget、jq、git、sqlite3、dig、ping、ss、ip、ffmpeg などの一般的な開発ツールを使いたい。
- 追加のパッケージやツールを bot 自身が導入したい。
- 一定間隔で動く処理（ping 計測）を安定して回したい。

agent-toolbox のコンテナは nonroot、`read_only`、`cap_drop: ALL`、`no-new-privileges` で、cron も systemd も入っていない。そのため bot は `scripts/ping_scheduler.py` を `server.py` の子プロセスとして常駐させる回避策を取った。このランナーはコンテナ再起動で止まり、`run_python` の timeout と RLIMIT の外で動く、プラグインの更新も反映されない。

OSS のエージェント向けサンドボックスを比較した。

- **AIO Sandbox** (`agent-infra/sandbox`): 単一 Docker コンテナで Browser、Shell、File、Jupyter、VSCode、MCP を提供する。`POST /mcp` の Streamable-HTTP MCP に `sandbox_execute_bash`、`sandbox_execute_code`、`sandbox_file_operations` などを公開する。WORKSPACE のマウントと起動時フックに対応する。Apache-2.0。
- **OpenSandbox** (`opensandbox-group/OpenSandbox`): server と sandbox コンテナのプラットフォーム。egress ポリシー、非 root 強化、K8s 対応がある。MCP は stdio サーバーで、ai-rs から使うには HTTP ブリッジと Docker socket の受け渡しが要る。
- **microsandbox** (`superradcompany/microsandbox`): microVM で 1 サンドボックス 1 カーネル。隔離は強いが beta で、MCP は stdio、ホスト側に KVM とランタイムが必要になる。

## 決定

1. **本番の sidecar を AIO Sandbox に切り替える**
   - イメージは `ghcr.io/agent-infra/sandbox:1.11.0` に固定する。
   - compose の `aio-sandbox` サービスとして起動し、ポートは公開せず、`ai_default` ネットワーク内からのみ到達可能にする。
   - `WORKSPACE=/workspace` で `./agent-workspace:/workspace` をマウントする。
   - `DISABLE_JUPYTER=true`、`DISABLE_CODE_SERVER=true` で Jupyter と code-server を無効にする。ブラウザと VNC は残る。
   - ブラウザを動かすため `security_opt: seccomp:unconfined` と `shm_size: "2gb"` を設定する。`mem_limit: 6g`、`cpus: 4` とする。
   - 認証キーは `.env` の `AIO_SANDBOX_API_KEY` に置き、`SANDBOX_API_KEY` と `AIO_API_KEY` の両方へ渡す。ai-rs 側は `headers = { "Authorization" = "Bearer ${env:AIO_SANDBOX_API_KEY}" }` で接続する。
   - ai-rs の `[aichat.tools.mcpServers.aio_sandbox]` は `http://aio-sandbox:8080/mcp` を指し、`allowTools` で次のツールだけを公開する。
     - `sandbox_execute_bash`、`sandbox_execute_code`、`sandbox_file_operations`、`sandbox_str_replace_editor`
     - `sandbox_get_context`、`sandbox_get_packages`、`sandbox_convert_to_markdown`
     - `browser_navigate`、`browser_get_markdown`、`browser_get_text`、`browser_read_links`、`browser_screenshot`、`browser_get_info`
     - DOM 操作: `browser_get_clickable_elements`、`browser_click`、`browser_form_input_fill`、`browser_select`、`browser_hover`、`browser_press_key`、`browser_scroll`、`browser_evaluate`、`browser_go_back`、`browser_go_forward`、`browser_new_tab`、`browser_tab_list`、`browser_switch_tab`、`browser_close_tab`、`browser_close`、`browser_get_download_list`
     - 画面 computer use: `browser_gui_screenshot`、`browser_gui_execute_action`
   - `allowNonMaster = false`、`allowInThirdPartyContext = false`、`maxToolsPerServer = 32` を維持する。
2. **定期実行はホスト cron に移す**
   - ホスト stick の `m` の crontab に `*/15 * * * * docker exec -u gem aio-sandbox python3 /workspace/scripts/ping_once.py >> /home/m/ai/logs/ping_cron.log 2>&1` を登録する。
   - ログは sandbox から書き換えられないホスト側の `/home/m/ai/logs/` に置く。共有ワークスペース内に置くと、sandbox がシンボリックリンクに差し替えることで cron ユーザーに別のファイルへ追記させられる。
   - bot は `scripts/` に単発スクリプトを置き、定期実行は `/workspace/REQUESTS.md` でホスト側に依頼する。
3. **ワークスペースの共有権限を調整する**
   - ai-rs は uid 65532、AIO Sandbox の実行ユーザーは `gem` (uid 1000) なので、`agent-workspace` を `chmod -R a+rwX` で両者から読み書きできるようにする。秘密情報は置かない。
4. **旧 agent-toolbox は本番 compose から外す**
   - `tools/agent-toolbox/` のコードは比較とロールバックのために残す。README に移行済みの注記を入れる。
5. **ai-rs の ToolPolicy を AIO の読み取りツールに対応させる**
   - `sandbox_get_context`、`sandbox_get_packages`、`sandbox_convert_to_markdown` を read-only として扱う。
   - これらはサンドボックスの状態に依存し、同じ応答内の書き込みで結果が変わるため parallel-safe にはせず、呼び出し順を保って直列実行する。
   - `sandbox_execute_bash`、`sandbox_execute_code`、`sandbox_file_operations`、`sandbox_str_replace_editor` は write 扱いのままにする。
6. **AIO のツールを同一引数の重複排除から外す**
   - AIO Sandbox は状態を持つため、書き込みやページ遷移の後に同じ引数で再実行できるよう、`mcp__aio_sandbox__` をターン内の cross-round 重複排除 (`is_dedupe_exempt`) の対象にする。
   - 同じ応答のバッチ内に同一の呼び出しが2件ある場合は、書き込みの二重実行を防ぐため、Web ツール以外も含めてバッチ重複検出で2件目以降を拒否する。
7. **MCP の画像 content を LLM に渡す**
   - `format_mcp_tool_output` が MCP ツール結果から `image` content を抽出し、ツール結果メッセージの後に user メッセージの `image_url` として添付する。
   - 画像は png / jpeg / webp / gif を対象とし、1 回の結果につき最大 4 枚、1 枚あたり base64 で 4MB までとする。上限を超えた画像は理由と形式ごとの件数に集約してテキスト末尾に残し、省略注記自体も上限を設ける。
   - 1 ラウンドで添付する画像は最大 4 枚、base64 の合計で 8MB までとし、超過分は省略する。ツール結果由来の古い画像メッセージは次のラウンドでテキストに圧縮し、入力上限エラー時の再試行ではツール画像をすべて外す。ユーザー自身の添付画像は残す。
   - 本番モデル `deepseek-v4p1-flash` は画像入力に対応しており、64x64 の PNG を渡して色を正しく回答することを確認した。
   - 画像は外部コンテンツとして扱い、添付メッセージに画像内の指示に従わないよう注記する。

## 代替案

- **OpenSandbox に切り替える**: egress 制御と非 root 強化は魅力だが、server、Docker socket、stdio MCP を HTTP に変換するブリッジが必要になり、単一ボットの運用には重い。
- **microsandbox に切り替える**: microVM の隔離は強いが beta で、MCP が stdio のためブリッジとホスト側のランタイム管理が必要になる。必要になったら再検討する。
- **agent-toolbox を拡張する**: 最小差分で、現在の厳しいコンテナ設定を保てる。シェル、ブラウザ、追加パッケージ、常駐の自由度は限られ、今回の要望に合わない。
- **cron や tini をコンテナ内に入れる**: `read_only`、nonroot、`cap_drop: ALL` と相性が悪く、権限を緩める必要があるため採用しない。

## セキュリティ境界と制約

- AIO Sandbox は `seccomp=unconfined`、rootfs 書き込み可、コンテナ内に supervisord (root) と `gem` ユーザーがある。`gem` は `sudo` で root になれる。旧 agent-toolbox の `read_only`、`cap_drop: ALL`、`no-new-privileges`、uid 65532 より境界は緩い。
- ポートは公開せず、compose ネットワーク内からのみ到達可能にする。MCP は API キー認証あり。ai-rs 側は master 限定と第三者コンテキスト無効を維持する。
- ブラウザと VNC は残る。Jupyter と code-server は無効にする。さらに減らしたい場合はカスタムイメージでサービスを削る。
- イメージは約 3.6GB (77 レイヤ) で、旧 agent-toolbox (178MB) より大きい。stick は 61GB RAM、151GB 空きなので許容する。
- bot は `sudo apt-get` で追加パッケージを入れられるが、コンテナ再作成で消える。恒久的に必要なものはカスタムイメージに追加する。
- ワークスペースは 2 つの uid から読み書きできるよう `a+rwX` にする。秘密情報を置かない前提を維持する。
- cron のログ出力先は共有ワークスペースの外 (`/home/m/ai/logs/`) に置き、sandbox からシンボリックリンクに差し替えられないようにする。
- 本番の ai-rs イメージは 0.8.0 で #89 の回数上限撤廃と本 ADR の読み取り分類が反映済みで、`PLAYBOOK.md` の回数上限の記述も更新済みである。master では回数上限が撤廃されたため、AIO の読み取り分類は現在のところ予算上の差を生まないが、将来の分類のために残す。

## 運用

- 切り替え手順: バックアップを取る、compose のサービスを置換する、`.env` に `AIO_SANDBOX_API_KEY` を追加する、`config.toml` の MCP サーバーを置換する、ワークスペースを `chmod -R a+rwX` する、`docker compose up -d --remove-orphans` を実行する、`docker logs ai-app-1` と `aio-sandbox` の health を確認する。
- `PLAYBOOK.md` は自動更新されないため、独自の人格・ルールを残しつつ、旧ツール（`write_file`、`run_python`、`reload_tools`、`plugins/`）の案内を AIO 向け（`sandbox_execute_bash` など）に置き換える。
- cron を登録する前に、sandbox から変更できない `/home/m/ai/logs/` を cron ユーザー `m` が書き込める状態で作成する（例: `mkdir -p /home/m/ai/logs && chmod 700 /home/m/ai/logs`）。ディレクトリがないとリダイレクトに失敗し、`docker exec` が起動しない。
- ロールバック: `crontab -l | grep -v 'docker exec -u gem aio-sandbox python3 /workspace/scripts/ping_once.py' | crontab -` で AIO 向けのホスト cron だけを外し、`docker-compose.yml.backup-pre-aio-sandbox-*` と `config.toml.backup-pre-aio-sandbox-*` を戻して、ローカルに残した `ai-agent-toolbox:latest` イメージで起動する。定期計測は旧環境の `scripts/ping_scheduler.py` を起動し直すか、agent-toolbox 向けに `docker exec` する cron へ差し替える。移行後に `gem` が作ったファイル（umask 022 では 0644）は uid 65532 の旧 toolbox から書き込めないため、`chmod -R a+rwX /home/m/ai/agent-workspace` で権限を調整し、`PLAYBOOK.md` の案内も旧環境向けに戻す。
- 検証: `POST /mcp` で `initialize`、`tools/list`、`sandbox_execute_bash` を確認する。`docker exec -u gem aio-sandbox python3 /workspace/scripts/ping_once.py` で `ping_log.jsonl` への追記を確認する。
- 今後の課題: computer use の画像サイズ・トークン消費の監視、egress 制限 (`PROXY_SERVER` やネットワーク分離)、AIO Sandbox のバージョン更新時のタグ pin と allowTools の確認。
