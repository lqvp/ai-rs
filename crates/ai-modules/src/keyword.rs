//! keyword モジュール。TS 版 `src/modules/keyword/index.ts` の移植。
//! ハイブリッド TL から固有名詞を形態素解析で抽出し、30 分毎に 1 つ学習投稿する。
//!
//! TS 版は mecab バイナリを子プロセス起動するが、設計書 §4 の方針通り
//! lindera (純 Rust) に置き換える。辞書は embedded ipadic を既定とし、
//! `mecab.dictionaryPath` が設定されていれば外部辞書 (ipadic-neologd 等) を
//! そこからロードする (neologd は固有名詞をまとめて認識でき精度が上がる)。

use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use lindera::mode::Mode;
use lindera::segmenter::Segmenter;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// 学習済みキーワード。keyword → learnedAt (epoch ms)
#[derive(Serialize, Deserialize, Default)]
pub struct LearnedKeywords {
    pub entries: HashMap<String, i64>,
}

/// カタカナをひらがなに変換 (TS 版 kanaToHira)
fn kana_to_hira(s: &str) -> String {
    s.chars()
        .map(|c| {
            if ('\u{30a1}'..='\u{30f6}').contains(&c) {
                char::from_u32(c as u32 - 0x60).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

/// mecab 互換のトークン分解結果。
struct MorphToken {
    surface: String,
    /// mecab token[2] 相当: 品詞細分類1
    pos_detail1: String,
    /// mecab token[8] 相当: 発音 (カタカナ)
    pron: Option<String>,
}

fn morph_tokenize(segmenter: &mut Segmenter, text: &str) -> Vec<MorphToken> {
    let mut out = Vec::new();
    let mut tokens = match segmenter.segment(Cow::Owned(text.to_string())) {
        Ok(t) => t,
        Err(_) => return out,
    };
    for token in tokens.iter_mut() {
        let surface = token.surface.to_string();
        let details: Vec<String> = token.details().iter().map(|d| d.to_string()).collect();
        // lindera ipadic details: [品詞, 細分類1, 細分類2, 細分類3, 活用型, 活用形, 原形, 読み, 発音]
        // mecab token[2] = 品詞細分類1 → details[1]
        // mecab token[8] = 発音 → details[8] (なければ details[7] の読みを代用)
        let pos_detail1 = details.get(1).cloned().unwrap_or_default();
        let pron = details
            .get(8)
            .cloned()
            .or_else(|| details.get(7).cloned())
            .filter(|s| !s.is_empty() && s != "*");
        out.push(MorphToken {
            surface,
            pos_detail1,
            pron,
        });
    }
    out
}

struct State {
    segmenter: Mutex<Option<Segmenter>>,
}

pub struct KeywordModule {
    state: Arc<State>,
}

impl KeywordModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(State {
                segmenter: Mutex::new(None),
            }),
        })
    }

    fn build_segmenter(ctx: &ModuleContext) -> Option<Segmenter> {
        // 外部辞書パス (mecab.dictionaryPath) があればそちら優先
        let ext_path = ctx
            .runtime
            .config
            .mecab_section()
            .and_then(|m| m.dictionary_path.clone());

        // デフォルトは embedded の ipadic-neologd — 固有名詞をまとめて認識でき
        // キーワード抽出精度が上がる (バイナリへの同梱サイズは増えるが
        // distroless 運用で外部辞書を配備できないため)。失敗時は ipadic に縮退
        let embedded_fallback = || {
            for uri in ["embedded://ipadic-neologd", "embedded://ipadic"] {
                match lindera::dictionary::load_dictionary(uri) {
                    Ok(d) => {
                        tracing::info!(uri, "keyword: embedded dictionary loaded");
                        return Some(d);
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, uri, "keyword: embedded dictionary load failed");
                    }
                }
            }
            None
        };

        // load_dictionary は file:// URI または裸のパスを受け付ける
        let dictionary = if let Some(path) = ext_path {
            match lindera::dictionary::load_dictionary(&path) {
                Ok(d) => {
                    tracing::info!(path, "keyword: external dictionary loaded");
                    d
                }
                Err(e) => {
                    tracing::warn!(error = %e, path, "keyword: external dictionary load failed, falling back to embedded ipadic");
                    embedded_fallback()?
                }
            }
        } else {
            embedded_fallback()?
        };
        Some(Segmenter::new(Mode::Normal, dictionary, None))
    }

    async fn load_learned(ctx: &ModuleContext) -> LearnedKeywords {
        ctx.get_data::<LearnedKeywords>()
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    async fn learn(ctx: &ModuleContext, state: &Arc<State>) {
        let tl = match ctx.runtime.api.hybrid_timeline(30, None).await {
            Ok(tl) => tl,
            Err(e) => {
                tracing::warn!(error = %e, "keyword: failed to fetch timeline");
                return;
            }
        };

        let self_id = ctx.runtime.self_user_id.clone().unwrap_or_default();
        let interested: Vec<_> = tl
            .iter()
            .filter(|note| {
                note.user_id != self_id
                    && note.text.is_some()
                    && note.cw.is_none()
                    && matches!(note.visibility.as_deref(), Some("public") | Some("home"))
            })
            .collect();

        let mut keywords: Vec<MorphToken> = Vec::new();
        {
            let mut guard = state.segmenter.lock().unwrap();
            let Some(segmenter) = guard.as_mut() else {
                return;
            };
            for note in &interested {
                let text = note.text.clone().unwrap_or_default();
                let tokens = morph_tokenize(segmenter, &text);
                // 固有名詞 かつ 発音あり のみ (TS parity)
                keywords.extend(
                    tokens
                        .into_iter()
                        .filter(|t| t.pos_detail1 == "固有名詞" && t.pron.is_some()),
                );
            }
        }

        if keywords.is_empty() {
            return;
        }

        // TS 版と同じ偏り: 1 - sqrt(random) でインデックスを引き、
        // 長さ降順ソート済みなので長い語ほど選ばれやすい
        keywords.sort_by_key(|t| std::cmp::Reverse(t.surface.len()));
        let rnd = {
            let r: f64 = rand::random();
            ((1.0 - r.sqrt()) * keywords.len() as f64).floor() as usize
        };
        let keyword = &keywords[rnd.min(keywords.len() - 1)];

        let now = chrono::Utc::now().timestamp_millis();
        let mut learned = Self::load_learned(ctx).await;
        if learned.entries.contains_key(&keyword.surface) {
            return;
        }
        learned.entries.insert(keyword.surface.clone(), now);
        if let Err(e) = ctx.set_data(&learned).await {
            tracing::warn!(error = %e, "keyword: failed to save learned keywords");
        }

        let reading = keyword
            .pron
            .as_deref()
            .map(kana_to_hira)
            .unwrap_or_default();
        let text = ctx.runtime.serifs.get(
            "keyword.learned",
            &[("keyword", &keyword.surface), ("reading", &reading)],
        );
        // TS 版は ai.post デフォルト (config の公開範囲既定)
        if let Err(e) = ctx
            .runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(text),
                ..Default::default()
            })
            .await
        {
            tracing::warn!(error = %e, "keyword: failed to post");
        }
    }

    /// 30 日超のエントリを削除 (TS 版 cleanupLearnedKeywords)
    async fn cleanup(ctx: &ModuleContext) {
        let threshold = chrono::Utc::now().timestamp_millis() - 1000 * 60 * 60 * 24 * 30;
        let mut learned = Self::load_learned(ctx).await;
        let before = learned.entries.len();
        learned.entries.retain(|_, at| *at >= threshold);
        let removed = before - learned.entries.len();
        if removed > 0 {
            if let Err(e) = ctx.set_data(&learned).await {
                tracing::warn!(error = %e, "keyword: cleanup save failed");
            } else {
                tracing::info!(removed, "keyword: removed stale learned keywords");
            }
        }
    }
}

#[async_trait]
impl Module for KeywordModule {
    fn name(&self) -> &'static str {
        "keyword"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        if !ctx.runtime.config.features.keyword {
            return Ok(InstallOutcome::Disabled);
        }

        let segmenter = Self::build_segmenter(ctx);
        if segmenter.is_none() {
            anyhow::bail!("keyword: dictionary unavailable");
        }
        *self.state.segmenter.lock().unwrap() = segmenter;

        // 30 分毎に学習 (in-process タイマー。TS 版も非永続)
        {
            let state = Arc::clone(&self.state);
            ctx.every(std::time::Duration::from_secs(60 * 30), move |task_ctx| {
                let state = Arc::clone(&state);
                async move {
                    KeywordModule::learn(&task_ctx, &state).await;
                }
            });
        }
        // 24 時間毎に cleanup
        ctx.every(
            std::time::Duration::from_secs(60 * 60 * 24),
            move |task_ctx| async move {
                KeywordModule::cleanup(&task_ctx).await;
            },
        );

        Ok(InstallOutcome::Active)
    }

    async fn on_mention(
        &self,
        _ctx: &ModuleContext,
        _msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        Ok(MentionResult::Pass)
    }
}

#[cfg(test)]
mod tests {
    use super::{kana_to_hira, morph_tokenize};

    #[test]
    fn lindera_proper_noun_details() {
        // ipadic embedded での detail インデックス検証:
        // details[1] が品詞細分類1 (固有名詞)、details[7]/[8] が読み/発音であること
        use lindera::mode::Mode;
        use lindera::segmenter::Segmenter;
        let dictionary = lindera::dictionary::load_dictionary("embedded://ipadic").unwrap();
        let mut segmenter = Segmenter::new(Mode::Normal, dictionary, None);
        let tokens = morph_tokenize(&mut segmenter, "東京都で藍ちゃんと待ち合わせ");
        for t in &tokens {
            println!("{} / {} / {:?}", t.surface, t.pos_detail1, t.pron);
        }
        // 「東京」は ipadic では固有名詞として登録されている
        let tokyo = tokens.iter().find(|t| t.surface == "東京");
        assert!(
            tokyo.is_some(),
            "tokens: {:?}",
            tokens.iter().map(|t| &t.surface).collect::<Vec<_>>()
        );
        assert_eq!(tokyo.unwrap().pos_detail1, "固有名詞");
        assert!(tokyo.unwrap().pron.is_some());
    }

    #[test]
    fn kana_conversion() {
        assert_eq!(kana_to_hira("アイちゃん"), "あいちゃん");
        assert_eq!(kana_to_hira("abc123"), "abc123");
        // ・やーや濁点は変換対象外のまま
        assert_eq!(kana_to_hira("シン・エヴァ"), "しん・えゔぁ");
    }
}
