# ADR 0008: 設定スキーマの strict 化・自律機能 8 つの撤去・Sentry 連携

- 日付: 2026-12-26
- 状態: 採用

## 背景

本番 (stick の `/home/m/ai/config.toml`) を監査したところ、設定ファイルに書いたキーの一部が Rust 版では読まれず、値が反映されないままになっていた。原因は `aichat` / `llm` セクションの未知キーを `extra` に保持して検証しない設計と、TS 版のキー名をそのまま書いた設定が残っていることにある。

本番のリーフキー 207 個のうち 40 個 (9 テーブル) が型付きスキーマに一致せず `extra` 行きだった。このうち `llm.exa` / `llm.kagi` の大部分は動的に読まれていたが、次のキーは読まれていなかった。

- `llm.openai.jsonMode`、`llm.openai.visionModel`
- `llm.budget.*`（実際は `aichat.llmGuard` が既定値 1000 回/日・200 回/ユーザー/日・連続 5 エラー・30 分 backoff で動いていた）
- `llm.kagi.search` の `workflow` / `timeoutSeconds` / `extractCount` / `extractTimeoutSeconds` / `extractMaxCharacters`
- `aichat.allowNonMasterWebTools`
- `aichat.chat.enabled` / `aichat.chat.prompt`
- `aichat.engagement.*`
- `aichat.wander.timelines` / `followingOnly` / `replyProbability` / `activeHours.*`
- `aichat.conversation.coalesceWindowMs` / `coalesceMaxWaitMs` / `maxAbortRetries` / `verifyParentNoteBeforeReply`
- `aichat.memory.eventRetentionDays` / `episodeRetentionDays`

完全に未使用のキーは `sentry.*`（Rust 側にクライアント未実装）、`info.*`、`mecab.path`、`llm.openai.visionModel` だった。

また、[ADR 0007](0007-autonomous-behaviors-v2.md) で追加した自律機能 8 つ（`profile_mood` / `self_thread` / `tl_atmosphere` / `ops_digest` / `memory_consolidation` / `inquiry_project` / `tool_gap_rfc` / `behavior_calibration`）は本番で未設定（既定 OFF）のまま一度も使われていなかった。実装・テスト・定期タスク登録は存在し、合計 約 2,700 行。

## 決定

1. **ADR 0007 の自律機能 8 つをコード・設定・テストごと撤去する**
   - `crates/ai-modules/src/aichat/` の 8 ファイル、`module.rs` のストア初期化と定期タスク、`wander_tick.rs` / `chat_turn.rs` のフック、`provenance_gate.rs` の feature 名、`ai-config` の 8 構造体・フィールド・アクセサを削除する。
   - PR #88 で入った汎用改善（原子的書き込み、成長ファイルロック、wander の可視性境界など）は残す。
   - ADR 0007 は削除せず状態を「廃止（ADR 0008 により撤去）」にし、本文の冒頭に注記を足す。
2. **全セクションを strict にする**
   - `ai-config` の全設定構造体に `#[serde(deny_unknown_fields)]` を付け、`#[serde(flatten)] pub extra` を全廃する。未知キーは `toml::de::Error` として起動時エラーになる。
   - 未知のトップレベルセクションだけでなく、`aichat` / `llm` 配下の未知キーや TS 版のキー名も起動時に拒否される。
3. **未使用キーを削除する**
   - `[info]` セクション、`mecab.path`、`llm.openai.visionModel`、`llm.openai.jsonMode`（未使用の `StructuredLlmOptions.json_mode` 配線も削除）、`aichat.allowNonMasterWebTools`、`aichat.chat.enabled` / `prompt`、`aichat.engagement.*`、`aichat.wander.followingOnly` / `replyProbability`、`aichat.conversation.verifyParentNoteBeforeReply`、`aichat.memory.eventRetentionDays` / `episodeRetentionDays`、`sentry.tracesSampleRate` / `disabledIntegrations` を削除する。
   - `aichat.wander.timelines` は `timeline = "hybrid"` へ、`aichat.wander.activeHours` はフラットな `activeHoursStart` / `activeHoursEnd` へ、`aichat.conversation.coalesce*` は `aichat.turnCoalesce` へ、`llm.budget.*` は `aichat.llmGuard` へ移行する。
4. **動的セクションを型付きにする**
   - `llm.exa` / `llm.kagi` を `LlmSection` の型付きフィールドにし、`llm.kagi.search` の 5 キー（`workflow` / `timeoutSeconds` / `extractCount` / `extractTimeoutSeconds` / `extractMaxCharacters`）を `KagiSearchOptions` へ配線する。文字列キー探索と再シリアライズは廃止する。
   - `aichat.tools.mcpServers` を `BTreeMap<String, McpServerConfig>` にする。`McpServerConfig` を `ai-config` へ移し、`deny_unknown_fields` を付ける。
   - `aichat.guardrails.features` を残る 14 機能の `Option<bool>` 構造体にする。`KNOWN_FEATURES` / `FEATURES_DEFAULT_OFF` と未知機能の警告は不要になり、未知キーはパースエラーになる。
   - `sentry` を `SentrySection { enabled, dsn, environment }` にする。DSN はログに出さない。
5. **本番設定を移行する**
   - `[llm.budget]` → `[aichat.llmGuard]`（`maxCallsPerDay = 1500`、`maxConsecutiveErrors = 5`、`errorBackoffMinutes = 10`）。実効値が 1000 → 1500 回/日、backoff 30 → 10 分に変わる。
   - `[aichat.conversation]` の `coalesceWindowMs = 3000` / `coalesceMaxWaitMs = 8000` / `maxAbortRetries = 2` → `[aichat.turnCoalesce] enabled = true` 配下へ。実効値が「連投合流なし」から「3 秒合流」に変わる。
   - `[aichat.wander]` の `timelines = ["home", "local"]` → `timeline = "hybrid"`、`activeHours.start/end = 6/23` → `activeHoursStart = 6` / `activeHoursEnd = 23`。
   - `[llm.kagi.search]` の 5 キーを配線する。実効値が「未指定」から「workflow = search・4 秒タイムアウト・extract 3 件・最大 4000 字」に変わる。
   - `[sentry]` は `enabled` / `dsn` / `environment` を残す。それ以外の無視キーと削除対象キーは消す。
   - 移行手順は、バックアップ → 新スキーマへ書き換え → 新イメージで起動し設定エラーがないことと主要モジュールの動作を確認 → Rustrak にイベントが届くことを確認、の順で行う。
6. **Sentry / Rustrak 連携を実装する**
   - `sentry` crate（0.49 系）を `default-features = false` で追加し、`backtrace` / `contexts` / `panic` / `reqwest` / `rustls` / `tracing` を有効にする（`native-tls` は外す）。
   - 設定ロード後に `SentrySection.enabled` が true かつ DSN が有効なときだけ `sentry::init` する。DSN が欠落・不正なら警告して Sentry だけ無効化し、起動は継続する。
   - `tracing_subscriber` を `registry` ベースに組み替え、有効時は `sentry::integrations::tracing::ErrorLayer` を ERROR レベルに絞って重ねる。パニックは `sentry` の既定パニック統合で拾い、`fmt` 出力は維持する。
   - 送信クライアントは distroless に CA 証明書がないため、同梱 CA (`webpki-root-certs`) で作った reqwest クライアントを使う TransportFactory を渡す。
   - トレース（パフォーマンス計装）とログ転送は対象外。
7. **サンプル・ドキュメント・回帰テストを同期する**
   - `example.config.toml` に `[sentry]` と `[aichat.turnCoalesce]` のコメント付きサンプルを足し、`mecab` のサンプルを `dictionaryPath` だけにする。
   - `README.md` と `docs/typescript-comparison.md` から 8 機能の記述を消し、strict 化と Sentry の説明、正規キーと TS 版キーの対応を追記する。
   - 移行後の本番相当設定を `crates/ai-config/tests/fixtures/prod-migrated.toml` に置き、strict スキーマでパースできることを `prod_migrated_config_parses` で保証する。

## 検討した代替案

- **A. 未使用キーと `extra` だけ削る**: 挙動は変わらず低リスクだが、既定 OFF の実験機能や重複・ねじれは残り、読まれないキーを書いた設定もエラーにならないまま残る。
- **B. A に加えて既定 OFF 機能を撤去**: スキーマは減るが、`extra` と動的セクションの検証は残る。本番で一度も使われていない機能に保守コストを払い続けることになる。
- **C. スキーマ全体を再設計**: strict 化・型付け・削除を一括で行い、本番設定も移行する。変更範囲は広いが、「整理して運用したい」という目的に最も合う。
- 採用: **C**（未使用の自律機能 8 つも撤去）＋ **Sentry/Rustrak 連携の実装**。ユーザーが本番確認と C を承認し、8 機能の削除と Sentry 連携を今回含めることを選択した。

## 影響

- 設定ファイルの未知キー・型違い・削除済みキーはすべて起動時エラーになる。TS 版の設定をそのまま使っている環境は、`example.config.toml` に合わせて移行する必要がある。特に `llm.budget` / `aichat.conversation` / `wander.timelines` / `wander.activeHours` / `mecab.path` / `[info]` を書いている場合は起動しない。
- 移行により、`llmGuard` の日次上限と backoff、`turnCoalesce` の連投合流、`wander` の有効時間帯、`llm.kagi.search` の 5 キーの実効値が変わる。本番の記述どおりの値になる。
- 削除した 8 機能の状態ファイル（`aichat-profile-mood.json` など）は、他の環境に残っていても無害な未使用ファイルとして扱う。本番データディレクトリに存在しないことは確認済み。
- `Cargo.lock` に `sentry` とその依存が入る。TLS は rustls のみで、musl 静的ビルドと distroless の構成は変えない。
- 本番の起動確認と Rustrak への到達確認は、新しいイメージを反映する運用タスクで行う。
