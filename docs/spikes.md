# Phase 0 技術スパイク報告

> これは移植開始時の検証記録であり、現在の実装ステータスではない。現在のステータスは `README.md` と `docs/typescript-comparison.md` を参照。

設計書 §10 Phase 0 の技術スパイク 3 件の検証結果。
検証日: 2026-12-19。検証コードは `ai-rs-spikes` / `ai-rs-spikes-lindera` (別ディレクトリ、本 repo には含めない)。

## Spike 1: 描画 (tiny-skia + cosmic-text) — ✅ 合格

### 検証内容

- `fontdb` で `.ttc` (OpenType Collection) の Noto Serif CJK JP をロード
- `cosmic-text` で日本語+英数字混在テキストをシェイピング
- `tiny-skia` の pixmap に swash 経由でラスタライズして PNG 出力

### 結果

- `.ttc` コレクションは問題なくロードできる (fontdb faces: 5)
- 日本語 34 グリフが正しくシェイピング・ラスタライズされ、アンチエイリアス付きの綺麗な出力を確認
- 絵文字はフォントに含まれないため tofu になる → **設計書 §8.1 通り twemoji 画像合成方式が必要であることを確認**

### 結論

`tiny-skia` + `cosmic-text` + `fontdb` の純 Rust 描画パイプラインは実用十分。
musl 静的ビルドとの両立も問題ない (いずれも純 Rust)。
`skia-safe` への fallback は不要と判断してよい。

注意点:
- cosmic-text の描画は「グリフ単位で swash のマスクを取得し自前でアルファ合成」する形になる。
  `ai-render` の Canvas 抽象にこの合成ロジックを閉じ込める必要がある。
- カラー絵文字 (COLR) はフォント次第。twemoji PNG 合成の方が確実。

## Spike 2: MCP (rmcp) — ✅ 合格 (stdio)

### 検証内容

- rmcp **v3.16.0** (最新) の child-process (stdio) トランスポートで
  最小 Python モックサーバー (initialize/tools/list/tools/call 応答) に接続

### 結果

```
[ok] child process spawned
[ok] initialize handshake completed
[ok] tools/list: 1 tools
[ok] tools/call echo: "echo: hello"
```

- initialize ハンドシェイク、tools/list、tools/call がすべて動作
- v3 系では `CallToolRequestParams::new(name).with_arguments(...)` の builder パターン
  (non_exhaustive struct なので struct リテラル構築は不可)

### 結論

stdio トランスポートは rmcp で実用可能。**残課題:**

- streamable-http クライアントの実接続検証は未実施 (mock サーバーが必要)
- レガシー SSE は設計書 §9.2 通り棚卸し次第。rmcp v3 も Streamable HTTP 一本化方針
- 子プロセスのゾンビ回収はコンテナ init (tini / docker init) に依存する点は設計通り

## Spike 3: 形態素解析 (lindera) — ✅ 合格 (外部辞書方針の裏付けあり)

### 検証内容

- lindera 0.44 embedded ipadic での分割速度・精度・バイナリサイズ
- embedded ipadic-neologd のビルドコスト

### 結果

**ipadic (embedded)**:
- 辞書ロード 221ms / トークン化 85µs — 十分高速
- embedded ipadic でバイナリ +12.2MB
- 分割精度: 一般名詞は問題なく取れる (`地震` `発生` `マグニチュード` 等)
- 一方で固有名詞は弱い: `東京都`→`東京/都` に分割、`ドクター・中松` も分割される。
  これは ipadic 自体の語彙不足で、neologd なら固有名詞をまとめて認識できる見込み

**ipadic-neologd (embedded) は実用不可**:
- embedded ビルドが **5 分以上経っても完了しなかった** (辞書データの codegen が巨大)
- レビュー指摘通り約 129MB の辞書で、バイナリ肥大・コンパイル遅延が深刻
- **設計書 §4 の「外部辞書ロード」方針が正しいことを実証**

### 結論

- **lindera は `ipadic-neologd` を公式サポート** (`lindera-ipadic-neologd` crate) しており、
  mecab-ipadic-neologd からの移行で語彙の近さを維持できる
- 採用方針: **外部辞書ディレクトリからのロード** (`load_dictionary_from_path`、
  常駐メモリを削りたければ mmap 版 `load_dictionary_from_path_mmap`)。
  辞書はコンテナイメージ内でダウンロード配置するかデータボリュームに置く
- keyword モジュールの要件 (一般的なキーワード抽出) には ipadic でも動くが、
  現行の neologd 運用に合わせて ipadic-neologd 外部辞書を推奨
- vibrato は検証不要と判断 (lindera で要件を満たす)
- 注意: lindera 0.44 は旧バージョンで最新は v7.x 系。**実装では最新安定版を使い、
  API 差異はその時点で再確認する**
