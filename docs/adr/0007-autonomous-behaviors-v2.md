# ADR 0007: 次世代自律行動群とエピステミック・クアランティン層

- 日付: 2026-12-23
- 状態: 採用

## 背景

ADR 0003（リアクションの人間化）と ADR 0004（自律行動の安全境界）により、タイムライン散策 (`wander`) と安全制御基盤は整った。一方で、SNS 上の「生きている気配」とエージェントとしての長期的な知的連続性をさらに高めるには、次の未開拓領域が残っていた。

1. `wander` のブックマークが内部保存のみでユーザーに還元されていない。
2. 災害・障害・しんみりした空気のときに定型・自動投稿を引っ込める「空気を読んで黙る」知性がない。
3. 発言量を増やさずに存在感を出す非 TL 層（プロフィール1枠の微変化）や、独り言の撃ちっ放し感を消す自己スレッドの余韻がない。
4. `aichat-growth.md` の肥大化・矛盾を整理する睡眠時コンソリデーション、繰り返し失敗からプラグイン試作 RFC を起こす自己拡張、衛生指標によるパラメータ自己校正、およびそれらを俯瞰する master 向け日次運用ダイジェストが不足していた。

## 決定

### 1. エピステミック・クアランティン層の分離

ADR 0004 の「T1 のみ長期メモリ書込」を厳守しつつ、公開タイムラインから空気や共通テーマを学ぶための**揮発性・TTL 付き・非識別・ツール権限ゼロ**の隔離層を設ける。

- `tl_atmosphere.rs`: 公開ノート群から決定論的に空気感 (`Calm` / `Lively` / `TenseOrSerious` / `Quiet`) と無害な一般モチーフ語彙（1ユーザー最大1票の Sybil 耐性、ユニークユーザー数 `N >= 3`）のみを抽出。`TenseOrSerious` 時は最大 4〜6 時間、`auto_note`・`wanderPost`・`ambient_poll`・`inquiry_project` を自動抑制する。
- `bookmark_curation.rs`: `wander` ブックマークを `aichat-bookmark-quarantine.json`（TTL 14日）へ隔離保存し、CW なし・ネガティブ語彙なし・ユーザー別7日クールダウン・日次上限の範囲で公開クリップへ静かに仕分ける。熟成バッチは最短 6 時間以上経過かつ異なるユーザー `N >= 2` の断片から、ツールなし隔離プロンプトで抽象化し、`@`・URL・元投稿との 4-gram 重複率 0.25 超を決定論的に破棄して `thought_seeds` に保存する。

### 2. TL を汚さない気配と単発の呼吸

- `profile_mood.rs`: 表示名・アイコン・バイオ本文は不変のまま、カスタムフィールド 1 枠（既定 `いまの調子`）だけを日次気分 (`moodLabel` / `moodEnergy`) 連動で 1 日最大 1 回だけ `i/update` する。
- `self_thread.rs`: `wander` 独り言の 10〜15% に対し、3〜25 分後（JST 0〜6時は翌朝 7:30 へ繰延）に `notes/children` で他人からの返信がないことを確認した上で、最大 1 階層だけ自己リプをぶら下げる。

### 3. 裏側の自己保守・自由研究・運用計器盤

- `ops_digest.rs`: `AutonomySafetyController::snapshot_metrics()`・`LlmUsageGuard::snapshot()`・各キュー件数など T0 数値のみを集計し、日次でローカル保存および master 宛てチャット通知する（生本文・個人識別子は一切含めない）。
- `memory_consolidation.rs`: 深夜帯（既定 JST 3時台）に `aichat-growth.md` を穏やかに重複整理する。適用前に `growth_history/` へ世代スナップショットを必ず保存し、差分比率超過または急減時は適用を中止する。
- `inquiry_project.rs`: 同時アクティブ最大 1 件の無害テーマを週単位で観測し、公開タイムラインの全体語彙カウントのみ（個人識別子ゼロ）を記録。サンプル下限達成時のみ「言えること／言えないこと」を控えめに共有する（因果断定禁止）。
- `tool_gap_rfc.rs`: T0/T1 の繰り返し失敗カテゴリが閾値に達したら、週最大 1 件・却下カテゴリ 30 日クールダウンの範囲で Python プラグイン雛形 RFC を `tool-rfcs/` に生成し master へ通知する。**自動デプロイ・自動 `reload_tools` は絶対に行わない。**
- `behavior_calibration.rs`: いいね数等のバズ指標を使わず、投稿時間衝突・冒頭語彙重複といった衛生指標のみから、ハードクランプ範囲内（1回 ±15% 以内）でクールダウン倍率・自己スレッド係数を週次調整する。前週値へのロールバックを保持する。

### 4. 個別ゲートと既定オフの段階導入

すべての新機能は `ai-config` の型付きセクション（既定 `enabled = false`）と `AutonomySafetyController` の個別 feature flag（`profileMood`, `selfThread`, `tlAtmosphere`, `ambientPoll`, `bookmarkClip`, `bookmarkMaturation`, `opsDigest`, `memoryConsolidation`, `inquiryProject`, `toolGapRfc`, `behaviorCalibration`）の両方で制御し、`dryRun` と `.stop` kill switch に完全連動させる。

## 影響

- `crates/ai-config/src/lib.rs` に 9 個の型付き設定セクションを追加。既存 `config.toml` との完全な後方互換性を維持。
- `crates/ai-modules/src/aichat/guardrails/provenance_gate.rs` の `KNOWN_FEATURES` に 11 個の feature flag を追加。
- 新規状態ファイル（`aichat-profile-mood.json`, `aichat-self-thread.json`, `aichat-tl-atmosphere.json`, `aichat-bookmark-quarantine.json`, `aichat-inquiry-project.json`, `aichat-tool-gaps.json`, `aichat-behavior-calibration.json`, `aichat-ops-digest.md`）を `memoryDir` 配下に作成する。
