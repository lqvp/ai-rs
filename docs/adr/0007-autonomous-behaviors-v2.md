# ADR 0007: 次世代自律行動群とエピステミック・クアランティン層

- 日付: 2026-12-23
- 状態: 廃止（ADR 0008 により撤去）

> 注記 (2026-12-26): 本 ADR の 8 機能は本番で一度も有効化されなかったため、コード・設定・テストごと撤去した。以下の本文は当時の設計記録として残している。撤去の経緯は [ADR 0008](0008-config-schema-cleanup.md) を参照。

## 背景

ADR 0003（リアクションの人間化）と ADR 0004（自律行動の安全境界）により、タイムライン散策 (`wander`) と安全制御基盤は整った。一方で、SNS 上の「生きている気配」とエージェントとしての長期的な知的連続性をさらに高めるには、次の未開拓領域が残っていた。

1. 災害・障害・しんみりした空気のときに定型・自動投稿を引っ込める「空気を読んで黙る」知性がない。
2. 発言量を増やさずに存在感を出す非 TL 層（プロフィール1枠の微変化）や、独り言の撃ちっ放し感を消す自己スレッドの余韻がない。
3. `aichat-growth.md` の肥大化・矛盾を整理する睡眠時コンソリデーション、繰り返し失敗からプラグイン試作 RFC を起こす自己拡張、衛生指標によるパラメータ自己校正、およびそれらを俯瞰する master 向け日次運用ダイジェストが不足していた。

## 決定

### 1. TL の空気を読む隔離観測

ADR 0004 の「T1 のみ長期メモリ書込」を厳守しつつ、公開タイムラインから空気だけを学ぶ**非識別・ツール権限ゼロ**の観測層を設ける。

- `tl_atmosphere.rs`: 公開ノート群から決定論的に空気感 (`Calm` / `Lively` / `TenseOrSerious` / `Quiet`) のみを抽出する。`TenseOrSerious` 時は最大 4〜6 時間、`auto_note`・`wanderPost`・`inquiry_project` を自動抑制する。

### 2. TL を汚さない気配と単発の呼吸

- `profile_mood.rs`: 表示名・アイコン・バイオ本文は不変のまま、カスタムフィールド 1 枠（既定 `いまの調子`）だけを日次気分 (`moodLabel` / `moodEnergy`) 連動で 1 日最大 1 回だけ `i/update` する。
- `self_thread.rs`: `wander` 独り言の既定 12%（設定可能）に対し、3〜25 分後（JST 0〜6時は翌朝 7:30 へ繰延）に `notes/children` で返信がないことを確認した上で、最大 1 階層だけ自己リプをぶら下げる。返信は元投稿の公開範囲を継承し、`forceNonPublic` を迂回しない。

### 3. 裏側の自己保守・自由研究・運用計器盤

- `ops_digest.rs`: `AutonomySafetyController::snapshot_metrics()`・`LlmUsageGuard::snapshot()`・各キュー件数など T0 数値のみを集計し、日次でローカル保存および master 宛てチャット通知する（生本文・個人識別子は一切含めない）。
- `memory_consolidation.rs`: `self_improvement` が有効な場合に限り、深夜帯（既定 JST 3時台）に `aichat-growth.md` を穏やかに重複整理する。適用前に `growth_history/` へ元ファイルの権限を継承した世代スナップショットを必ず保存し、差分比率超過または急減時は適用を中止する。
- `inquiry_project.rs`: 同時アクティブ最大 1 件の無害テーマを週単位で観測し、公開タイムラインの全体語彙カウントのみ（個人識別子ゼロ）を記録。サンプル下限達成時のみ「言えること／言えないこと」を控えめに共有する（因果断定禁止）。投稿の公開範囲は `posting.defaultVisibility` に従う。
- `tool_gap_rfc.rs`: ツール実行のエラー結果（本文は保存せずツール名のみ）をカテゴリとして記録し、閾値に達したら週最大 1 件・却下カテゴリ 30 日クールダウンの範囲で Python プラグイン雛形 RFC を `tool-rfcs/` に生成し master へ通知する。**自動デプロイ・自動 `reload_tools` は絶対に行わない。**
- `behavior_calibration.rs`: いいね数等のバズ指標を使わず、投稿時間衝突・冒頭語彙重複といった衛生指標のみから、ハードクランプ範囲内（1回 ±15% 以内）でクールダウン倍率・自己スレッド係数を週次調整する。前週値へのロールバックを保持する。

### 4. 個別ゲートと既定オフの段階導入

すべての新機能は `ai-config` の型付きセクション（既定 `enabled = false`）と `AutonomySafetyController` の個別 feature flag（`profileMood`, `selfThread`, `tlAtmosphere`, `opsDigest`, `memoryConsolidation`, `inquiryProject`, `toolGapRfc`, `behaviorCalibration`）の両方で制御し、`dryRun` と `.stop` kill switch に完全連動させる。新 8 機能は `features` に未登録の場合も既定で無効（既存機能の既定 true は維持）。`dryRun` 中は外部通知に加えて RFC 生成・レポート書き込みも行わない。

### 5. 実装上の制約

- `tl_atmosphere` の観測は `wander` の候補（public かつ localOnly でないものだけ）を入力にする。`wander` が無効な legacy autoNote 構成でも、autoNote ティックから公開タイムラインを取得して観測する。
- `tl_atmosphere::trigger_suppression` は地震モジュール等から呼ぶための API だが、現時点で呼び出し元はない（公開 TL の緊張語検出のみで沈黙する）。
- `tool_gap_rfc::reject_category` と `ToolRfcProposal.approved` は master 側の承認・却下 UI と接続していない。未承認提案は 30 日経過後に再提案可能。
- `behavior_calibration` のロールバックは `memoryDir/aichat-behavior-calibration.rollback` マーカーファイルで実行する。
- 既存 `config.toml` に `[aichat.guardrails.features] wanderBookmark` が残っていると起動時に unknown feature 警告が出る。機能は削除済みなので設定から消してよい。

## 検討した代替案

- タイムライン由来の情報を T1 長期記憶へ直接昇格させる案: 間接プロンプトインジェクションとプライバシー越境のリスクが大きいため、非識別の観測に留めた。
- プロフィールの名前・アイコン・バイオ本文まで気分で変える案: ユーザーが設定した identity を壊すため、カスタムフィールド 1 枠に限定した。
- 匿名お題 poll と公開ブックマーク編纂は、既存の wander poll と役割が重なり、公開クリップの同意・削除導線も未整備だったため、今回の PR からは外した。wander のブックマーク機能自体も削除した。
- `memory_consolidation` を `self_improvement` と同時に走らせる案: 同一ファイルの上書き競合が起きるため、プロセス内ロックと原子的書き込みで直列化した。

## TS parity に関する注記

本 ADR の 8 モジュールは ai-rs 独自の追加であり、TypeScript 版 lqvp/ai に対応する実装はない。既存の `wander`・`auto_note` の TS parity を維持しつつ、新しい自律行動を段階的に追加する意図的な差分である。既定無効・個別 feature flag・dryRun・`.stop` で制御する。

## 影響

- `crates/ai-config/src/lib.rs` に 8 個の型付き設定セクションを追加。既存 `config.toml` との完全な後方互換性を維持。
- `crates/ai-modules/src/aichat/guardrails/provenance_gate.rs` の `KNOWN_FEATURES` に 8 個の feature flag を追加。
- 新規状態ファイル（`aichat-profile-mood.json`, `aichat-self-thread.json`, `aichat-tl-atmosphere.json`, `aichat-inquiry-project.json`, `aichat-tool-gaps.json`, `aichat-behavior-calibration.json`, `aichat-ops-digest.md`）を `memoryDir` 配下に作成する。
