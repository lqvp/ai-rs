# ADR 0010: Misskey のメディアアップロードとノート添付

- 日付: 2026-12-30
- 状態: 採用

## 背景

Gemini-Web2API などの MCP ツールは、画像・音声・動画を MCP の content として返す。既存の ai-rs は画像を LLM の入力として渡すだけで、生成物を Misskey のドライブへアップロードしてノートに添付する手段がなかった。また、MCP の生成ツールごとに専用の添付処理を用意すると、別の MCP サーバーや URL の生成物に拡張できない。

そこで、MCP のメディアを参照する汎用の仕組みと、Misskey 側の汎用ツールを追加する。

## 決定

1. ランタイム共有の `MediaStore` を追加する
   - `ai-core` に `MediaStore` を置き、`Runtime` から共有する。`image`、`audio`、`resource.blob` の base64 をデコードして保存し、`media_1` のような ID を付ける。保存先は `memoryDir/media` で、メタデータだけをメモリに置き、本体はディスクへ保存して `get` 時に読み出す。ID は再起動後に既存ファイルを走査して継続する。
   - MCP ツール結果のテキストに `[image: image/jpeg, mediaId=media_1]` のように ID を含め、LLM が後続のツールで参照できるようにする。
   - LLM プロバイダーが 413 / 入力上限超過を返した場合は、メッセージからインライン画像を外して再試行する。MediaStore の `mediaId` とツール結果のテキストは残るため、生成物のアップロードは継続できる。
   - 1 時間の TTL、1 件 32 MiB、合計 128 MiB の上限を設ける。上限を超えたメディアは保存せず、`mediaId unavailable` と表示する。期限切れの ID はアップロードできず、ディスク上の本体とメタデータも削除する。
2. `misskey_upload_file` capability を追加する
   - master 限定・`requiresMasterUserId`・`PrivateWrite` とする。`mediaId` または `url` のどちらか一方と、任意の `name` を受け取る。
   - `mediaId` は `MediaStore` から取得する。`url` は HTTP で取得するが、ループバック・プライベート・リンクローカル・未指定・ブロードキャスト・マルチキャストに加え、CGNAT (`100.64.0.0/10`)、ベンチマーク (`198.18.0.0/15`)、IETF 予約・文書用・予約済み範囲、IPv6 の NAT64/6to4/site-local/文書用/Teredo なども拒否する。リダイレクトは 5 回までとし、プロキシを使わず、DNS 解決結果も検証する。
   - サーバーの `meta.maxFileSize` とローカル上限 20 MiB の小さい方をサイズ上限とする。ファイル名は `name`、メディアのファイル名、URL のパス末尾から生成し、拡張子を MIME タイプに合わせる。
   - `drive/files/create` にアップロードし、`fileId`・名前・MIME・サイズ・URL を返す。返した `fileId` を `misskey_create_note` の `fileIds` に渡す。
3. `misskey_create_note` に `fileIds` を追加する
   - 最大 16 件のファイル ID を受け取り、`notes/create` の `fileIds` に渡す。
   - 確認待ちの照合では、`users/notes` の `files` に期待する ID が含まれるかも確認する。
4. 確認フローを調整する
   - `mediaId` は MCP が発行した生成物参照なので、確認なしでアップロードする。
   - `url` は `gate_write` を通す。通常の master ターンでも外部コンテンツを読んだ後は、T1 に同じ URL とアップロード・添付の明示がある場合だけ確認なしにする。第三者コンテキストでも同様に扱う。
   - master の通常ターンでは、現在の発言への返信、生成メディアの添付、または T1 にノート作成・投稿・返信と対象が明示された場合は、`misskey_create_note` を確認なしで実行する。第三者コンテキストや、それ以外の本文生成を伴う投稿は従来どおり確認する。
   - 確認文にはアップロード対象の URL/mediaId/名前と、添付する fileId を表示する。確認応答は「実行」/「キャンセル」に加えて approve / ok / cancel などの言い換えも受理する。確認語が確認文への返信でない場合は、LLM に本文として投稿させず、確認文への返信を促すリマインダーを投稿する。
   - capability が現在の発言への返信ノートを作成した場合、そのターンの最終応答は二重返信にならないよう投稿しない。

## 代替案

- ターン単位の `MediaStore` にする案は、確認待ちになったアップロードを次のターンで実行できないため採用しない。
- 生成ツールごとに自動で Misskey へアップロードする案は、汎用の Misskey ツールという要件に合わず、生成と投稿の判断を分離できないため採用しない。
- アップロード引数に base64 を直接渡す案は、LLM のコンテキストを大量に消費し、生成画像の base64 を LLM が保持していないため採用しない。

## セキュリティ境界と制約

- `MediaStore` は `memoryDir/media` に一時保存し、1 時間の TTL で削除する。秘密情報は保存しない。再起動をまたいでアップロードできるよう、生成物は TTL の間だけディスクに残る。
- URL アップロードは SSRF を防ぐためプライベートネットワーク・CGNAT・特殊用途レンジ宛てを拒否する。社内ホストのファイルを URL で取得したい場合は、`mediaId` を使う既存の経路を利用する。
- アップロードは master 限定の private write とする。`mediaId` は確認なし、`url` は `gate_write` を通す。ノート作成は master の通常ターンで上記の条件を満たす場合だけ確認なしとし、第三者コンテキストや条件外の投稿は確認する。
- サーバーのファイルサイズ上限を超えるファイルはアップロード前に拒否する。API エラーの本文はツール結果に露出させず、status だけを返す。

## 検証

- `MediaStore` の登録・取得・空データ拒否をテストする。
- `MediaStore` のディスク保存・再起動後の ID 継続・期限切れ削除をテストする。
- MCP の image / audio / resource blob が `mediaId` 付きで保存されることをテストする。
- `misskey_upload_file` の T1 grounding とファイル名正規化をテストする。
- `misskey_create_note` の `fileIds` 解析と照合をテストする。
- `cargo fmt --all`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` を通す。
