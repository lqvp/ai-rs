# ADR 0004: 自律行動の安全境界と読み書きの分離

- 日付: 2026-12-22
- 状態: 採用

## 背景

bot に「`@user@remote.example.com` の直近の投稿を要約して」のような依頼が来たとき、LLM が自分で Misskey API を呼んでユーザーを解決し、投稿を取得して要約できるようにしたい。同時に、タイムライン散策 (wander) や通知への反応のような自律行動も同じ bot が行う。読み取りの利便性を上げるほど、外部の投稿本文や URL プレビューを経由した間接プロンプトインジェクション、暴走、プライバシー漏えい、二重投稿のリスクが上がる。

従来の実装には次の穴があった。

- 読み取りツールは `userId` 必須で、`@user@host` を直接解決できなかった。また `home` ノートと `visibility` 欠落ノートが redact を通過していた。
- ツール結果の切り詰めは文字数ベースで、JSON を壊すことがあった。
- 読み取りツールに1ターンあたりの呼び出し上限や cross-round dedupe がなく、1応答で多数の呼び出しを実行できた。
- 第三者コンテキスト判定はツール実行前に固定され、ツール結果を読んだ後の write に反映されなかった。
- 確認待ちはユーザー単位で上書きされ、確認文の表示 (700字) と実行内容 (最大3000字) が一致しなかった。chat では確認文ノートへの返信を要求しなかった。
- guardrail の予算・サーキットブレーカー・確認待ちはインメモリで、再起動すると消えた。
- 反応経路 (旧 reaction ツール、capability、presence、Step2、wander、social_ack) ごとに権限条件が異なり、presence と Step2 は `allow_reaction` を見ずに動けた。
- `run_auto_note` / `run_keyword_composition` は dryRun と guardrail を通らなかった。`run_python` は parallel-safe として並列実行されていた。
- write にはクライアント側の idempotency key がなく、結果不明時の再送で二重実行し得た。

## 決定

### 1. 読み取りと書き込みを別平面にする

読み取りツールは write 用の `CapabilityRuntime` に統合しない。`orchestrator.enabled` の既定 false で読み取りが消えること、`action_limit` 既定2が `NeedsConfirmation` も消費すること、`format_result` が4000字超で `data` を省略すること、同一ターン dedupe が API レベルのリトライを妨げることを避けるためである。

読み取りには共通の `ToolPolicy` ミドルウェアを被せる。読み取り/書き込みの回数上限は設けず (無制限)、成功した呼び出しの cross-round dedupe、引数16000字上限、構造化監査ログを適用する。capability 名は `CapabilityRuntime` 側の `action_limit` / dedupe と二重計上しない。

### 2. 可視性は public を既定にし、格子で扱う

読み取りツールと `note_context` の既定は public のみとする。`localOnly`、`home`、`followers`、`specified`、`visibility` 欠落、未知の値は fail-closed で除外する。`reaction_followup` の `RESTRICTED_VISIBILITIES` にも `home` を追加する。

将来の返信/引用では、素材の可視性が投稿/返信の計画可視性より広い場合に素材を出さない格子を `visibility_allows_source_for_target` で表現する。public > home > followers > specified の順で、`target` が `source` より広い場合は許可しない。リモート要約の既定は public のみである。

### 3. リモートユーザーの解決と読み取り DTO

`misskey_user_notes` は `userId` に加えて `acct` (`@user@host` / `user@host` / `@user`) または `username` + `host` を受ける。`users/show` に `username` + `host` を渡して解決し、失敗時のみ `users/search` を呼ぶ。フォールバックでは username と host が完全一致する候補だけを採用し、0件・複数・host不一致なら自動選択せずエラーにする。ローカルユーザーへ誤フォールバックしない。

`users/notes` には `withReplies: false`、`withRenotes: false`、limit 1..=20 (既定10) を渡す。結果は `{id, url, createdAt, text(500字), cw, visibility, isReply, isRenote, replyId, renoteId}` の DTO に射影し、`user` / `reactions` / `files` / `poll` / `emojis` は返さない。`stringify_result` は常に valid JSON を保ち、8000字を超える場合は `truncated` 付きで要素を削る。読み取り API は idempotent=true とし、書き込みは false のままにする。

### 4. 動的 provenance と T1 grounding

`CapabilityExecutionContext` に共有の `external_content_seen` (`Arc<AtomicBool>`) と直接ユーザー発言の `t1_user_text` を追加する。ツール結果や URL プレビューをコンテキストへ入れた時点でフラグを立てる。write capability の `gate_write` は、第三者コンテキストまたは外部コンテンツを読んだターンでは、T1 発言にアクションとターゲットの両方が明示され、解決結果が一致する参照系操作だけを確認なしで通す。T3 由来の target/action は確認必須とする。ノート作成（返信・引用を含む）とリアクション付与は、T1 に本文や対象が明示されていても確認する。本文や対象の一致だけでは、公開範囲・連合設定・CW・絵文字まで承認されたとは判断できない。

プロンプトの「命令として扱わない」だけでは実行を止められないため、判定はコード側の決定論的なチェックで行う。

### 5. 確認待ちの完全性

確認待ちは `user_id` 単位の上書きを禁止し、別の `source_message_id` の操作が来たら既存 pending を保持してエラーを返す。`source_is_chat` を保存し、`consume` は登録元の種別と確認文ノートへの返信 (`reply_id == confirmation_note_id`) を必須にする。未バインドの pending は消費しない。

確認文の本文表示は、1800字以下なら全文、超える場合は先頭1800字と全文字数・生本文の SHA-256 digest を表示する。全体が3000字を超えないよう調整する。これで確認した内容と実行内容を第三者が検証できる。

### 6. 反応経路の統一と dryRun の徹底

presence と Step2 のリアクションは、`allow_reaction` (master かつ第三者コンテキストなし) と同じ条件で止める。presence は付与前に `notes/show` の `myReaction` を保存し、clear 時に元のリアクションを復元する。`[[REACT_ONLY]]` も許可がない場合はリアクションを返さない。

`run_auto_note` と `run_keyword_composition` は `AutonomySafetyController` の guardrail (`autoNote` / `keywordComposition`) を通し、dryRun や予算超過では生成・投稿しない。`eventFollowUp` も予算を消費する。`run_python` は副作用を持ち得るため parallel-safe から外し、直列実行する。

### 7. 永続化と exactly-once

`AutonomySafetyController` の予算・サーキットブレーカー・runtime override を `memoryDir/aichat-autonomy-state.json` に原子的に保存する。`memoryDir/aichat-autonomy-state.stop` が存在する間は全自律機能を kill switch で止める。既知でない feature 名は `build_guardrail_config` で警告する。

`PendingConfirmations` も `memoryDir/aichat-pending-confirmations.json` に保存し、再起動後も確認待ちを維持する。

write capability の送信は `ActionLedger` (`memoryDir/aichat-action-ledger.json`) の状態機械を通す。`Sending` / `Prepared` のまま残った操作は `Unknown` とみなし、自動再送しない。`Unknown` は読み取り API で照合する。`following/create` / `following/delete` は `isFollowing`、reaction は `myReaction`、`notes/create` は bot の直近20件の text / renoteId / replyId で確認する。照合できれば `Confirmed`、明確に未実行なら `Failed` として再送を許可、判断できなければ `Unknown` のまま拒否する。`ApiError::Api` の 4xx は `Failed`、5xx と通信・JSON エラーは `Unknown` とする。

### 8. ユーザー別 LLM 予算

`[aichat.llmGuard]` に `maxCallsPerUserPerDay` (既定200) を追加し、`LlmUsageGuard` がグローバル日次上限に加えてユーザー別の日次上限を管理する。1ユーザーの連投で全体の LLM 予算が枯渇しないようにする。

## 検討した代替案

読み取りツールを `CapabilityRuntime` に統合する案は、既定構成で読み取りが消え、action limit と result 省略で調査能力が落ちるため採用しない。

すべての write を一律に確認待ちにする案は、確認疲れと誤承認を増やし、不完全な確認 UI の下では実質的な安全性を下げるため採用しない。T1 に target と action が明示された参照系操作は確認なしで通し、T3 由来の選択と生成本文だけを確認に回す。

ユーザー入力のサニタイズや LLM 出力のホワイトリストを注入対策の主柱にする案は、自然言語の意味解釈による攻撃を防げず、正当な依頼文を壊すため採用しない。

ローカルの idempotency key だけで exactly-once を主張する案は、Misskey API にクライアント key がなく、応答喪失時に二重実行し得るため採用しない。

## 影響

- 読み取りツールの結果は DTO に射影され、`home` / `followers` / `specified` / `localOnly` / `visibility` 欠落は返らない。`misskey_user_notes` は `resolved` / `notes` / `truncated` のオブジェクトを返す。
- 読み取り API は 429/5xx をリトライする。書き込みはリトライせず、台帳で二重実行を防ぐ。
- 第三者コンテキストやツール結果を読んだ後の write は、T1 に明示されていない限り確認待ちになる。master の明示依頼でも、target/action/本文が T1 から決定的に検証できない場合は確認が必要になる。
- 確認待ちは再起動後も保持され、確認文ノートへの返信が必須になる。別ルームや別メッセージからの「実行」は通らない。
- 新規に `memoryDir/aichat-autonomy-state.json`、`aichat-pending-confirmations.json`、`aichat-action-ledger.json` が作られる。旧形式の state は既定値で読める。
- 自律フォロー由来のユーザーは `memoryDir/aichat-autonomous-follows.json` に記録し、非フォロワー整理による解除対象から外す。
- `[aichat.llmGuard] maxCallsPerUserPerDay` が増える。`example.config.toml` と `docs/typescript-comparison.md` を同期更新する。
