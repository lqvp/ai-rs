//! emoji-react モジュール。TS 版 `src/modules/emoji-react/index.ts` の移植。
//! homeTimeline のノートに自動でリアクションする。

use ai_core::{Friend, InstallOutcome, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::Arc;

pub struct EmojiReactModule;

impl EmojiReactModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

/// テキスト中のカスタム絵文字 `:name:` を抽出 (TS 版の正規表現相当)。
/// `(?<=^|\s):([a-zA-Z0-9_+-]+?):(?=\s|$)` — 空白または先頭/終端に囲まれたもののみ。
fn extract_custom_emojis(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let at_boundary = i == 0 || chars[i - 1].is_whitespace();
        if at_boundary && chars[i] == ':' {
            // 閉じコロンを探す
            let mut j = i + 1;
            let mut name = String::new();
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '+' | '-'))
            {
                name.push(chars[j]);
                j += 1;
            }
            let closed = j < chars.len() && chars[j] == ':' && !name.is_empty();
            let end_boundary =
                j + 1 >= chars.len() || chars.get(j + 1).is_some_and(|c| c.is_whitespace());
            if closed && end_boundary {
                out.push(format!(":{name}:"));
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

async fn react(ctx: &ModuleContext, note_id: &str, reaction: &str, immediate: bool) {
    let api = ctx.runtime.api.clone();
    let note_id = note_id.to_string();
    let reaction = reaction.to_string();
    ctx.spawn(async move {
        if !immediate {
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        }
        let r = ai_misskey::Reaction::parse(&reaction);
        if let Err(e) = api.create_reaction(&note_id, &r).await {
            tracing::warn!(error = %e, "emoji-react failed");
        }
    });
}

#[async_trait]
impl Module for EmojiReactModule {
    fn name(&self) -> &'static str {
        "emoji-react"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        let mut conn = ctx
            .runtime
            .stream
            .use_shared_connection("homeTimeline")
            .await;

        let task_ctx = ctx.clone();
        ctx.spawn(async move {
            while let Some(event) = conn.recv().await {
                if event.event_type != "note" {
                    continue;
                }
                let body = &event.body;

                // リプライ・メンションっぽいもの・自分は除外 (TS 版と同じ)
                if body.get("reply").is_some_and(|v| !v.is_null()) {
                    continue;
                }
                let Some(text) = body.get("text").and_then(|v| v.as_str()) else {
                    continue;
                };
                if text.contains('@') {
                    continue;
                }
                let Some(user_id) = body.get("userId").and_then(|v| v.as_str()) else {
                    continue;
                };
                // 自分の投稿は除外 (TS 版 `note.userId === this.ai.account.id`)
                if Some(user_id) == task_ctx.runtime.self_user_id.as_deref() {
                    continue;
                }
                let Some(note_id) = body.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };

                // リアクション設定チェック (reaction-config と同じキーを読む)
                let enabled = match Friend::load(&task_ctx.runtime.store, user_id).await {
                    Ok(Some(mut friend)) => {
                        crate::reaction_config::is_reaction_enabled(&mut friend).await
                    }
                    // friend が存在しない場合はデフォルトで有効 (TS 版 shouldReaction)
                    _ => true,
                };
                if !enabled {
                    continue;
                }

                // カスタム絵文字の厳密な検出。複数種類ある場合はキャンセル
                let custom = extract_custom_emojis(text);
                if !custom.is_empty() {
                    if !custom.iter().all(|e| e == &custom[0]) {
                        continue;
                    }
                    tracing::info!("custom emoji detected - {}", custom[0]);
                    react(&task_ctx, note_id, &custom[0], false).await;
                    continue;
                }

                // unicode 絵文字の検出 (twemoji-parser 相当)。
                // grapheme 単位で分割し emojis::lookup で判定する
                // (ZWJ 連結やバリエーションセレクタも grapheme としてまとめられる)。
                use unicode_segmentation::UnicodeSegmentation;
                let emojis: Vec<String> = text
                    .graphemes(true)
                    .filter(|g| emojis::get(g).is_some())
                    .map(std::string::ToString::to_string)
                    .collect();
                if !emojis.is_empty() {
                    if !emojis.iter().all(|e| e == &emojis[0]) {
                        continue;
                    }
                    let reaction = emojis[0].clone();
                    tracing::info!("emoji detected - {reaction}");

                    // じゃんけん連鎖 (TS 版の special cases)
                    match reaction.as_str() {
                        "✊" => {
                            react(&task_ctx, note_id, "🖐", true).await;
                            continue;
                        }
                        "✌" => {
                            react(&task_ctx, note_id, "✊", true).await;
                            continue;
                        }
                        "🖐" | "✋" => {
                            react(&task_ctx, note_id, "✌", true).await;
                            continue;
                        }
                        _ => {}
                    }
                    react(&task_ctx, note_id, &reaction, false).await;
                    continue;
                }

                // 食べ物・動物キーワード (正規化 includes)
                let rules: &[(&[&str], &str)] = &[
                    (&["ぴざ"], "🍕"),
                    (&["ぷりん"], "🍮"),
                    (&["寿司", "sushi"], "🍣"),
                    (&["らーめん", "ramen"], "🍜"),
                    (&["かれー", "curry"], "🍛"),
                    (&["はんばーがー", "hamburger"], "🍔"),
                    (&["ほっとけーき", "hotcake"], "🥞"),
                    (&["ぱすた", "pasta"], "🍝"),
                    (&["けーき", "cake"], "🍰"),
                    (&["たこ", "octopus"], "🐙"),
                    (&["ねこ", "cat"], "😺"),
                    (&["いぬ", "dog"], "🐶"),
                ];
                let mut matched = false;
                for (words, emoji) in rules {
                    // 「すし」は完全一致のみ (TS 版 `note.text === 'すし'`)
                    if *words == ["寿司", "sushi"] && text == "すし" {
                        react(&task_ctx, note_id, emoji, false).await;
                        matched = true;
                        break;
                    }
                    if crate::util::msg_includes(text, words) {
                        react(&task_ctx, note_id, emoji, false).await;
                        matched = true;
                        break;
                    }
                }
                if matched {
                    continue;
                }

                // bot の名前に反応
                let names = task_ctx.runtime.config.bot.names.clone();
                if !names.is_empty() {
                    let refs: Vec<&str> = names.iter().map(std::string::String::as_str).collect();
                    if crate::util::msg_includes(text, &refs) {
                        react(&task_ctx, note_id, "🙌", false).await;
                    }
                }
            }
        });

        Ok(InstallOutcome::Active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_emoji_extraction() {
        assert_eq!(extract_custom_emojis(":supi:"), vec![":supi:"]);
        assert_eq!(
            extract_custom_emojis("hi :ablobcat: there"),
            vec![":ablobcat:"]
        );
        // 空白に囲まれていないものは検出しない
        assert_eq!(
            extract_custom_emojis("x:supi:"),
            [] as [std::string::String; 0]
        );
        // 連続したもの
        assert_eq!(extract_custom_emojis(":a: :a:"), vec![":a:", ":a:"]);
    }
}
