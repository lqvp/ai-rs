# AGENTS.md — ai-rs エージェント/開発者向け規約

lqvp/ai (TypeScript) の Rust 再実装。Misskey bot「藍」として動作する。
本ファイルは AI コーディングエージェントと人間の両方が従う規約の単一ソース。

## リポジトリ構造

```
crates/
  ai          — エントリポイント (bin)。起動・config ロード・モジュール install のみ
  ai-config   — config.toml の型付きロードと ${config:...} 参照解決
  ai-store    — SQLite (rusqlite) 永続化。memory.json (LokiJS) からの移行ロジック
  ai-misskey  — Misskey API/streaming クライアント、MFM ビルダ
  ai-core     — Module トレイト、ModuleContext、runtime、serifs
  ai-modules  — 全機能モジュール (keyword, earthquake_warning, aichat, ...)
  ai-render   — tiny-skia による画像レンダリング基盤 (地図・フォント)
```

## ビルド・検証コマンド

```bash
cargo fmt --all                 # 必須: commit 前に必ず実行
cargo clippy --workspace --all-targets -- -D warnings  # CI と同一条件。警告ゼロ必須
cargo test --workspace          # 全テスト通過必須
cargo build --workspace --release
```

- CI (`.github/workflows/ci.yml`) は fmt / clippy(-D warnings) / doc(-D warnings) / test / boot smoke / release build を全 PR に強制する。**ローカルで通らないものを push しない**
- **lint 構成**: workspace で `clippy::pedantic` を warn 有効化し、CI が `-D warnings` でエラー化する。`Cargo.toml` の `[workspace.lints.clippy]` に厳選した allow リストがある — 追加する場合は「なぜ妥当か」を AGENTS.md に残すこと。現在の判断:
  - 数値キャスト系 (cast_precision_loss 等) — 震度計算・座標変換で意図的な丸めが支配的
  - missing_errors_doc / missing_panics_doc / must_use_candidate / doc_markdown — アプリケーションコードでは過剰
  - items_after_statements / ref_option / unused_async (+trait impl) / implicit_hasher / match_same_arms / match_wildcard_for_single_variants / format_push_string / float_cmp / fn_params_excessive_bools / manual_let_else / assigning_clones / struct_field_names / unnecessary_literal_bound — 意図的用法が支配的か機械修正が構造を壊す (例: unnecessary_literal_bound の autofix は trait を `&'static str` に変え全 impl を壊す)
  - **`missing_docs` は意図的に無効** — 2000+ の pub API に強制するのはアプリケーションでは非現実的。代わりに doc ビルド自体 (intra-doc link / bare URL / HTML tag) を `-D warnings` で強制し、書かれた doc の正しさを担保する
- 長いコンパイルを避けるため、変更クレートだけ先に検査してよい (`cargo clippy -p ai-modules`)。ただし最終的に workspace 全体で通すこと

## コーディング規約

- **TS parity**: 機能は原則として元リポジトリ lqvp/ai の挙動と一致させる。仕様に迷ったら TS 版を読む。意図的に変える場合は PR 本文に明記
- コメントは最小限。命名で説明し、コメントは「なぜ」が必要な箇所だけ日本語で書く
- unwrap/expect はテストと起動時初期化以外では避け、エラーは tracing で記録して機能ごと縮退させる (bot は落ちないことを優先)
- 外部サービスへの新規アクセスは失敗時のフォールバックを必ず用意する
- 設定値は `ai-config` の型付きセクション経由で読む。`cfg_path` による動的パス参照は廃止済み — 新設する場合も型付きに追加すること
- fork など由来のライセンス表記が必要なコードを取り込む場合はヘッダに出典を明記

## 依存クレートのポリシー

- 依存は workspace ルートの `Cargo.toml` `[workspace.dependencies]` に集約し、各クレートは `xxx.workspace = true` で参照する (tokio-tungstenite の TLS 不整合事故の教訓)
- **TLS は rustls 一択**。native-tls/OpenSSL は musl 静的ビルドを壊すので導入しない。新しい HTTP/WS クレート導入時は default-features の TLS を必ず確認
- 更新は renovate に任せ、minor/patch/digest は automerge。major は API 差分を確認して手動対応
- ビルド時ネットワーク取得が発生する依存 (lindera embedded 辞書など) は Docker/CI でキャッシュが効くことを確認

## Git / PR 規約

- デフォルトブランチは `master`。**`main` ブランチは作らない**
- ブランチ名: `devin/<epoch>-<slug>` (エージェント) または自由 (人間)
- commit メッセージは日本語、conventional prefix (feat/fix/refactor/ci/chore)
- PR は draft 作成→ready にしてレビュー (Devin Review / pullfrog / coderabbit) を起動し、指摘は全件トリアージしてからマージ。マージは squash
- セルフレビュー: マージ前に必ず自分の diff を読み直す

## リリース

- バージョンは workspace `Cargo.toml` の `version`。**バージョンを上げる commit が master に入ると release.yml が自動で `v<x.y.z>` タグ+GitHub Release を作成し、docker-build.yml を version タグ付きで dispatch する**
- 手動でタグや release を作らない (二重作成になる)
- ghcr への latest 公開は docker-build.yml の手動 dispatch (`tag=latest`)

## レンダリング (ai-render) 規約

- フォントは BIZ UDPゴシック。実行時に `./fonts/` へ自動ダウンロード、`./font.ttf` があればそちら優先 (TS parity)。family 解決は explicit に固定 — fontdb のフォールバック順に依存しない
- 地図アセットはコンパイル時埋め込み (include_bytes/include_str) — distroless でも自己完結するため
- 描画結果は視覚で確認すること (テスト画像を生成して目視)。幾何の単体テストだけに頼らない

## 地震モジュール規約

- 強震モニタ観測値の利用は `kyoshinEnabled` (default false) で厳格ゲート。公開/連合する bot では有効化禁止 (規約: 観測値の第三者提供不可)
- 揺れ検知の投稿は visibility=home + localOnly=true。EEW のマップ付き投稿は連合してよい (ユーザー判断 2026-12-21)
- websocket は wolfx 系5本+P2P。TLS は rustls 必須 (上記ポリシー参照)

## 本番運用 (stick)

- 本番は stick (`m@100.79.113.17`) の docker-compose `/home/m/ai` で稼働。イメージ `ghcr.io/lqvp/ai-rs:latest`
- config.toml / data は uid 65532 (distroless nonroot) 所有。編集は `sudo -n` 経由
- 緊急デプロイ fast-path: ローカルで `cargo build --release --target x86_64-unknown-linux-musl` → distroless に手動 assembly → `docker save | ssh docker load` (CI は約1時間かかる)
- rollback は compose の image を `ghcr.io/lqvp/ai:latest` (TS 版) に戻すだけ

## やってはいけないこと

- secrets/token をコミットしない
- 本番 config を本番ホストに向けたままローカルで bot を起動しない (二重稼働事故の教訓)
- マージ済み migration 的データ (sqlite スキーマ) を破壊的に変更しない — 必ず移行パスを用意
- memory.json に書き戻さない (SQLite が正。json は冷凍済みレガシー)
