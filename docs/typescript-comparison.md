# TypeScript 版 `lqvp/ai` との違い

`ai-rs` は TypeScript 版 `lqvp/ai` の Rust 再実装。モジュールの登録順・反応文言・確率・レート制限・無効化条件などのユーザーから見える挙動は TS 版を基準に合わせる一方、内部実装は Rust の所有権・非同期実行・単一バイナリ配布に合わせて組み替えている。

## 機能カバレッジ

TS 版 `src/modules/registry.ts` に登録されている 33 モジュールはすべて Rust 版にも登録されている。登録順も反応優先度として TS 版と同じ順序を維持する。

| モジュール | 機能 | Rust 版メモ |
|---|---|---|
| `core` | 記憶引継ぎ、呼び名設定、`modules`、バージョン応答 | 転送コードは使い捨てで、TS より厳密にダイレクトノートでのみ送受信する。friend 記憶は単一ストアスレッド上で直列化して移す。先頭メンションを除去してコマンド判定し、引継ぎ入力は 32 桁 hex 形式だけをコードとみなす。呼び名確認は依頼者本人だけが完了できる |
| `aichat` | OpenAI 互換 LLM による会話、長期記憶、親愛度、自律反応・投稿、MCP/ツール実行 | playbook・presence reaction・wander・guardrails・会話収束制御を搭載。wander はスルー前提の人間らしい反応判断。MCP 制約は後述 |
| `misskey-actions` | フォロー、ノート、リアクション等の高権限操作 | master 確認フローと確認待ち TTL 5 分を移植 |
| `reminder` | やることリマインド | 12 時間毎の催促を永続化 |
| `reaction-config` | ユーザー毎の自動リアクション on/off | 設定は friend 単位で保持 |
| `talk` | 挨拶、褒め、なでなで等の会話反応 | 親愛度で応答が変わる |
| `check-custom-emojis` | 新着カスタム絵文字の日次まとめ | `checkEmojisAtOnce` 対応 |
| `emoji` | 顔文字・福笑い風の組み合わせ | TS 版の語彙・組み立てを移植 |
| `emoji-react` | homeTimeline への自動リアクション | reaction-config と連動。wander 有効時は自動停止し、スキップ・深夜抑制・間隔・上限で人間化 |
| `fortune` | 日付+ユーザー ID の決定論的おみくじ | 再起動しても同じ結果になるよう固定シード RNG を使用 |
| `guessing-game` | 0〜100 の数当て | 返信コンテキストで進行 |
| `kazutori` | 数取りゲーム | ユニーク最大数字の勝者判定 |
| `reversi` | カスタム盤面対応リバーシ | TS 版の子プロセス思考ではなく tokio タスクでインプロセス実行 |
| `timer` | 単発タイマー | SQLite 永続化タイマーで再起動に耐える |
| `dice` | `nDm` ダイスロール | mention と capability の両方から実行可能 |
| `ping` | 疎通・レイテンシ確認 | 投稿取得まで含めた詳細計測 |
| `welcome` | 初投稿ユーザーの歓迎 | リノート+リアクション |
| `server` | サーバー負荷監視 | serverStats チャンネル監視 |
| `follow` | フォロバ、master 強制フォロー、非フォロワー整理 | allowedHosts / excludeInstances に対応 |
| `birthday` | 誕生日祝い | 親愛度 3 以上の friend が対象 |
| `valentine` | バレンタインチョコ配布 | 親愛度 5 以上の friend が対象 |
| `keyword` | タイムライン固有名詞の学習投稿 | 外部 MeCab ではなく lindera を使用 |
| `maze` | 日次/指定シードの迷路画像 | UHEPRNG をビット互換移植し、4096px PNG を pure Rust で描画 |
| `chart` | インスタンス投稿数チャート | tiny-skia で積み上げ棒グラフを描画 |
| `sleep-report` | スリープ/停止からの復帰報告 | 稼働時刻を 5 分毎に記録 |
| `noting` | ランダム独り言 | 10 分毎 4% の TS 版挙動を維持 |
| `poll` | ランダムアンケートと結果発表 | 1 時間毎 10%、15 分後集計 |
| `earthquake_warning` | EEW、地震情報、津波、南海トラフ等特別情報 | TS 版の通知移植に加え、後述する画像マップ生成を Rust 側で拡張 |
| `kiatsu` | 気圧低下警報・気圧予報表 | Open-Meteo MSM 気圧取得と表画像描画を移植 |
| `weather` | 天気メンション応答・毎朝の自動投稿 | Open-Meteo geocoding/forecast |
| `time-signal` | 日付変わりの投稿 | JST 0 時 |
| `info` | 稼働情報・master 向け詳細診断 | Node 固有指標の代わりに RSS/ホストメモリ/load average/DB/モジュール状態を返す |
| `update-checker` | 新リリース通知 | 監視対象は `lqvp/ai` ではなく `lqvp/ai-rs` のリリース系列 |

## 内部アーキテクチャの主な違い

| 領域 | TypeScript 版 | Rust 版 |
|---|---|---|
| 実行基盤 | Node.js 22 + pnpm | Rust + tokio。musl 静的リンクした単一バイナリを distroless nonroot で実行できる |
| Misskey SDK | `misskey-js` / `mfm-js` | 必要機能に絞った内製クライアント。HTTP/WebSocket の User-Agent を設定でき、API 型は未知フィールドを許容する。冪等な読み取りだけ 429/5xx を再試行し、`notes/create` は二重投稿防止のため自動再試行しない |
| MFM | `mfm-js` による汎用パース | bot が必要とする MFM ビルダと MFM 構文検出のみ内製。汎用 MFM AST パーサではない |
| 永続化 | LokiJS `memory.json` | SQLite `memory.sqlite3` (WAL)。起動時に `memory.json` を一度だけインポートし、以後 JSON には書き戻さない |
| データ更新 | LokiJS の共有参照を直接更新 | 単一ストアスレッドで read-modify-write し、friend/module data の競合更新を防ぐ |
| モジュール実行 | JS オブジェクトの hook | `Module` trait + `CancellationToken`。install 失敗モジュールだけを縮退させ、SIGINT/SIGTERM で graceful shutdown する |
| 返信待ち・タイマー | LokiJS 永続化 | SQLite の contexts/timers テーブルに永続化。TTL クリーンアップあり |
| 形態素解析 | 外部 `mecab` コマンド (オプション) | pure Rust の lindera。embedded ipadic-neologd を優先し、失敗時は ipadic、`mecab.dictionaryPath` 指定時は外部辞書を使う |
| 画像描画 | `@napi-rs/canvas` (Node native module) | tiny-skia + cosmic-text + fontdb の pure Rust 描画。地図アセットはコンパイル時埋め込み |
| フォント | `font.ttf` を手動配置 | `./font.ttf` を優先しつつ、なければ BIZ UDPゴシックを `./fonts/` へ自動取得 |
| せりふ | TypeScript のネストした関数 | 埋め込み TOML のフラットキー+テンプレート。`memoryDir/serifs.toml` でキー単位 override |
| TLS | Node/OpenSSL 系の証明書解決 | rustls 統一。webpki root certs をバイナリに同梱し、distroless でもシステム証明書ストアへ依存しない |
| 設定検証 | TypeScript schema | 全セクションを strict に検証し、未知のセクション・未知のキー・型違いは起動時エラー。`aichat` / `llm` のサブセクション（`llm.exa` / `llm.kagi` / `mcpServers` / `guardrails.features` / `sentry`）も型付き |

## Rust 側で追加・強化された機能

### 人間らしいリアクション挙動

wander とリアクション周りを「全投稿に均一に反応する」機械的な挙動から、スルーを含む人間らしい行動へ寄せている (設計判断は `docs/adr/0003-human-like-reactions.md`)。

wander の LLM には「何もしない」が最も自然な選択だと伝え、`reaction_budget` が 0 のティックではリアクションを禁止する。反応予算は日ごとの気分の強さ (`moodEnergy`) と時間帯係数から決まり、深夜は控えめになる。`moodLabel` はその日の気分をプロンプトに伝えるための表示用の値。絵文字は1投稿1つで、直近と同じものは `suggestedEmojis` から選び直し、代替がなければスキップする。`suggestedEmojis` には投稿に合いそうなカスタム絵文字候補を渡し、検証に通らない絵文字は決まりきった絵文字に差し替えずスキップする。リアクションの前には本文長に応じた読む時間と揺らぎを待ち、`humanizeReactions` / `minReactionDelaySeconds` / `maxReactionDelaySeconds` で調整できる。presence リアクションの開始も ±20% の範囲で揺らす。

リノート/引用とフォローは既定で無効で、いずれも guardrail の予算と feature flag (`wanderRenote` / `wanderFollow`) で制限する。リノートとフォローは1ティック1件まで。リアクションは会話の終端として扱い、`invitedOnly` (既定true) では「問いかけ・依頼・感想募集」へのリアクションだけ LLM に追いリプの是非を判断させる。旧来の確率による判定とプロンプト (`reaction-followup-legacy`) は `invitedOnly=false` のときだけ使う。

wander が有効なときは LLM 側に反応判断を任せ、レガシーの emoji-react は停止する。停止するのは aichat が実際に動き、`wanderReaction` が無効化されておらず dry_run でもない場合に限る。それ以外は 70% スキップ、深夜 (JST 0:00〜5:59) の抑制、1時間あたり6件の上限、1時間より古い投稿の除外、直近絵文字の回避、ランダム遅延で機械感を減らす。

受信側の社会的行動として、リノート/引用通知には `[aichat.social]` の `renoteAck` (既定 true) に従い、35% の確率とユーザーごと12時間のクールダウンで通知のノートへ `❤️` を1つ付ける。自分自身・bot・opt-out ユーザー・restricted visibility は除外し、`reaction-config` による自動リアクション無効化と guardrail (`renoteAck`) の feature flag・予算・dry_run を尊重する。フォロー通知へのフォローバックは `followBack` (既定 false) を有効化したときだけ行い、`follow.allowedHosts` / `follow.excludeInstances` と既フォローを確認して guardrail (`followBack`) の予算を通す。どちらも実行前に2〜10秒の揺らぎを置き、既存のリアクション追いリプの遅延処理とは独立している。

### 自律行動の読み書き分離と安全境界

自律行動の設計判断は `docs/adr/0004-autonomous-actions.md` に記録している。Rust 版では読み取りツールを write 用の capability runtime に混ぜず、共通の `ToolPolicy` で成功呼び出しの cross-round dedupe・引数長上限・監査ログを適用する (読み取り/書き込みの回数上限は無制限)。読み取りは public のみを既定とし、`home` / `followers` / `specified` / `localOnly` / `visibility` 欠落は fail-closed で除外する。

`misskey_user_notes` は `acct` (`@user@host` / `user@host` / `@user`) または `username` + `host` を受け取り、`users/show` でリモートユーザーを解決してから `users/notes` を取得する。失敗時のみ `users/search` を host 完全一致でフォールバックし、ローカルの同名ユーザーへは誤って切り替えない。結果は `id` / `url` / `createdAt` / `text` / `cw` / `visibility` などの DTO に射影し、8000字を超えても valid JSON と `truncated` を保つ。読み取り API は 429/5xx をリトライする。

ツール結果や URL プレビューを読んだターンは `external_content_seen` を立て、write capability の `gate_write` が T1 発言にアクションとターゲットが明示された参照系操作だけを確認なしで通す。master の通常ターンでは、現在の発言への返信、生成メディアの添付、または T1 にノート作成・投稿・返信と対象が明示された `misskey_create_note` も確認なしで通す。第三者コンテキストや条件外の本文生成投稿は確認必須にする。確認待ちは `source_message_id` の上書きを禁止し、`source_is_chat` と確認文ノートへの返信を必須にし、3000字を超える本文は digest と文字数で実行内容を特定できるようにする。確認応答は「実行」/「キャンセル」に加えて approve / ok / cancel などの言い換えも受理し、確認語が確認文への返信でない場合は LLM に本文として投稿させずリマインダーを返す。presence / Step2 / `[[REACT_ONLY]]` のリアクションは `allow_reaction` と同じ条件で止め、presence は元のリアクションを保存して clear 時に復元する。

`AutonomySafetyController` と `PendingConfirmations` は `memoryDir` の JSON へ永続化し、`aichat-autonomy-state.stop` を置くと自律機能を停止できる。write は `ActionLedger` の `Sending` / `Confirmed` / `Unknown` / `Failed` 状態機械を通し、結果不明時は読み取り API で照合できない限り再送しない。`[aichat.llmGuard] maxCallsPerUserPerDay` (既定200) でユーザー別の LLM 日次上限も設ける。`run_auto_note` / `run_keyword_composition` は guardrail と dryRun を通し、`run_python` は parallel-safe から外して直列実行する。

### Gemini-Web2API MCP（検索・生成）

Gemini-Web2API の MCP サーバーを master 限定で利用できる（設計は `docs/adr/0009-gemini-web2api-mcp.md`）。`web_search` / `generate_image` / `generate_music` / `create_video_task` / `get_video_status` / `start_deep_research` / `get_deep_research` を allowlist で公開し、画像は MCP の image content として LLM に渡す。`web_search` / `get_video_status` / `get_deep_research` は読み取りとして並列実行し、`get_video_status` と `get_deep_research` は同じ id を再確認できるよう重複排除の対象外にする。動画・音楽・Deep Research は生成に時間がかかるため、`timeoutMs` を長めに設定する。複数ラウンドの生成・ポーリングのため `allowInThirdPartyContext = true` とし、ツール出力は外部コンテンツとして扱う。AIO Sandbox のサポートは削除した（`docs/adr/0007-aio-sandbox.md` は歴史記録）。

### Misskey メディアアップロードと添付

MCP ツール結果の image / audio / resource blob はランタイム共有の `MediaStore` に保存し、結果テキストに `mediaId` を含める。`MediaStore` はメタデータだけをメモリに置き、本体は `memoryDir/media` に保存して `get` 時に読み出す。ID は再起動後も既存ファイルを走査して継続する。`misskey_upload_file` は `mediaId` または URL から Misskey ドライブへアップロードし、`fileId` を返す。URL 取得はプライベートネットワーク・CGNAT・特殊用途レンジ宛てを拒否する SSRF 対策、5 回のリダイレクト上限、サイズ上限を持つ。`misskey_create_note` は `fileIds` を受け取り、`notes/create` の `fileIds` に渡す。アップロードは master 限定の private write で、`mediaId` は確認なし、URL は `gate_write` を通し、外部コンテンツを読んだターンでは T1 に同じ URL とアクションが明示された場合だけ確認なしにする。ノート作成は master の通常ターンで、現在の発言への返信、生成メディアの添付、または T1 の明示がある場合だけ確認なしにする。capability が現在の発言への返信ノートを作成済みなら、最終応答の二重返信は投稿しない。生成メディアは 1 時間の TTL で保持し、期限切れの `mediaId` はアップロードできない。LLM プロバイダーが 413 / 入力上限超過を返した場合は、インライン画像を外して再試行し、`mediaId` でアップロードを継続する。

### InstaBox クラウド VM

藍は InstaBox の hosted MCP（`https://api.instabox.sh/mcp`）を master 限定で利用できる（設計は `docs/adr/0006-instabox.md`）。`create_machine` / `exec` / `read_file` / `write_file` / `suspend_machine` / `resume_machine` / `delete_machine` / `save_snapshot` / `get_usage` などを allowlist で公開し、root・Docker・apt が必要な Linux 作業を VM に逃がせる。MCP の `timeoutMs` を HTTP/stdio の実リクエストタイムアウトに反映し、長い `create_machine` や `exec` に対応する。無料プランは Linux のみで、macOS VM と Xcode は Pro プランが必要。

### 地震画像レンダリング

TS 版の `earthquake_warning` は通知文生成が中心だが、Rust 版では `docs/earthquake-renderer-design.md` に基づく画像生成まで実装されている。

- 震源・震度情報マップ: P2P `DetailScale` の観測点震度ドット、震央、自動ズーム
- 震度速報マップ: P2P `ScalePrompt` の細分区域塗り分け
- EEW 波到達予測マップ: Wolfx `jma_eew` の震源・発生時刻から P/S 波の到達円と警報区域を描画
- 気象庁公式配色、日本地図アセット埋め込み、投稿計測値の home+localOnly リプライ
- 強震モニタ観測値オーバーレイと揺れ検知は `kyoshinEnabled` で厳格ゲート。公開/連合する bot で有効化しない

### 並行実行と障害分離

Node 版は単一プロセスの JS オブジェクトとしてモジュールを実行するが、Rust 版はモジュールの背景処理を `CancellationToken` 連動の tokio タスクとして登録できる。install や個別 hook が失敗してもプロセス全体を落とさず、そのモジュール/処理だけを縮退させる方向に寄せている。

### SQLite の直列化更新

LokiJS では参照共有に依存していた friend/module data を、Rust 版では SQLite ストアスレッド上で read-modify-write する。複数メンションが並行処理されても親愛度やゲーム状態の更新順が制御され、後勝ちで消えにくい。

## 既知の差分・制約

- **チャット入力は未配線**: `is_chat` 対応の応答経路や chat 送信 API はあるが、main stream の `newChatMessage` / `chatUser` を現状購読していない。DM チャット会話ではなく、メンション・リプライ・ダイレクトノートが入力経路になる。
- **renote への `love` リアクションは未配線**: TS 版の `handleRenote` にある、bot 投稿の renote へ `love` を付ける動作は Rust 版の入力パイプラインにまだない。
- **MCP は streamable HTTP と stdio**: Rust 版の MCP client は素の JSON-RPC で streamable HTTP と stdio を実装している。legacy SSE は現状接続しない。distroless イメージにはシェルや子プロセス実行環境がないため、stdio MCP を使う場合は実行イメージ側の設計も必要。
- **画像入力は JPEG/PNG/WebP/GIF まで**: aichat はメンション本体と引用元ノートの画像を base64 化して渡せるが、AVIF/HEIC や動画などは対象外 (TS 版と同じ対象範囲)。
- **汎用 MFM パーサではない**: bot 内部で必要な生成・検出はあるが、`mfm-js` 相当の完全な AST API は公開していない。
- **aichat 設定スキーマは TS 版 HEAD と一部異なる**: Rust 版の正規キーは `wander.timeline`（単一値）と `activeHoursStart` / `activeHoursEnd`（フラット）、`aichat.turnCoalesce`、`aichat.llmGuard` を使う。TS 版のキー（`wander.timelines` 配列、ネストした `activeHours`、`conversation.coalesce*`、`llm.budget`）は Rust 版には存在せず、strict スキーマで起動時エラーになる。設定は Rust 版の `example.config.toml` を基準にする。
- **TS 版 HEAD への逐語追従ではない**: TS 版は source of truth だが、Rust 版は安全性・配布形態を優先して内部挙動を調整している。新しい TS 側設定キーを使う場合は `example.config.toml` と照合する。

## 移行時の注意

1. `config.toml` のトップレベル構造は TS 版と近いが、Rust 版は全セクションで未知のキーを起動時に拒否する。まず `example.config.toml` を基準に合わせる。TS 版のキー名（`llm.budget`、`aichat.conversation.coalesce*`、`wander.timelines`、`wander.activeHours` など）は Rust 版のキー（`aichat.llmGuard`、`aichat.turnCoalesce`、`wander.timeline`、`activeHoursStart/End`）へ置き換える。移行の記録は `docs/adr/0008-config-schema-cleanup.md` を参照。
2. `memoryDir` に TS 版の `memory.json` がある場合、初回起動時に SQLite へ自動インポートされる。インポート後も `memory.json` は残るが、Rust 版は書き戻さない。
3. `updateChecker.repository` は `lqvp/ai-rs` を指定する。TS 版の `lqvp/ai` を監視すると Rust 版と別系列の通知になる。
4. 画像生成を使う公開 bot では `earthquakeWarning.kyoshinEnabled` を有効化しない。強震モニタ観測値の公開転載は NIED の利用条件に抵触する。
