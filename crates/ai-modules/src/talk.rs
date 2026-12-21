//! talk モジュール。TS 版 `src/modules/talk/index.ts` の移植。
//! 挨拶・褒め・なでなで等の会話反応。親愛度で応答が変わる。

use ai_core::{Friend, InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::Arc;

const MODULE_KEY: &str = "talk";

pub struct TalkModule;

struct TalkOutcome {
    text: String,
    reaction: Option<&'static str>,
}

impl TalkModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    fn serif(ctx: &ModuleContext, key: &str) -> String {
        ctx.runtime.serifs.get(&format!("coreTalk.{key}"), &[])
    }

    /// 呼び名の有無で WithName キーを使い分ける単一せりふ
    fn serif_name(ctx: &ModuleContext, base: &str, name: Option<&str>) -> String {
        match name {
            Some(name) => ctx
                .runtime
                .serifs
                .get(&format!("coreTalk.{base}WithName"), &[("name", name)]),
            None => Self::serif(ctx, base),
        }
    }

    /// 呼び名の有無で WithName キーを使い分ける配列せりふ (ランダム)
    fn serif_name_random(ctx: &ModuleContext, base: &str, name: Option<&str>) -> String {
        let key = match name {
            Some(_) => format!("coreTalk.{base}WithName"),
            None => format!("coreTalk.{base}"),
        };
        let picked = ctx.runtime.serifs.get_random(&key).unwrap_or_default();
        match name {
            Some(name) => picked.replace("{name}", name),
            None => picked,
        }
    }

    fn serif_random(ctx: &ModuleContext, key: &str) -> String {
        ctx.runtime
            .serifs
            .get_random(&format!("coreTalk.{key}"))
            .unwrap_or_else(|| Self::serif(ctx, key))
    }

    /// friend をロード。handle_mention で upsert 済みだが、
    /// 万が一なければここで作る (TS 版 msg.friend 相当)。
    async fn friend(ctx: &ModuleContext, msg: &Message) -> anyhow::Result<Friend> {
        if let Some(f) = Friend::load(&ctx.runtime.store, &msg.user_id).await? {
            return Ok(f);
        }
        // 未登録なら作成 (TS 版は Friend コンストラクタが upsert する)
        let doc = ai_store::models::FriendDoc {
            user_id: msg.user_id.clone(),
            user: ai_store::models::FriendUser {
                id: msg.user_id.clone(),
                username: msg.username.clone(),
                host: msg.host.clone(),
                name: None,
                birthday: None,
            },
            love: 0,
            married: false,
            name: None,
            last_interacted_at: chrono::Utc::now().timestamp_millis(),
            per_modules_data: None,
            today_love_increments: 0,
            last_love_incremented_at: None,
            transfer_code: None,
            reversi_strength: None,
        };
        ctx.runtime.store.save_friend(&doc).await?;
        Ok(Friend::new(doc, ctx.runtime.store.clone()))
    }

    /// 1 日に 1 回だけ親愛度を上げる (TS 版 greet の incLove)。
    /// 永続化層で新しくロードし直して更新する。
    async fn inc_love_once_per_day(ctx: &ModuleContext, user_id: &str) {
        let today = Self::date_key();
        let store = ctx.runtime.store.clone();
        let mut f = match Friend::load(&store, user_id).await {
            Ok(Some(f)) => f,
            _ => return,
        };
        let mut data = f.get_per_modules_data(MODULE_KEY).await.unwrap_or_default();
        if data.get("lastGreetedAt").and_then(|v| v.as_str()) == Some(today.as_str()) {
            return;
        }
        data["lastGreetedAt"] = serde_json::json!(today);
        let _ = f.set_per_modules_data(MODULE_KEY, data).await;
        let _ = f.inc_love(1).await;
    }

    /// Y/M/D 形式の日付 (TS 版 get-date)
    fn date_key() -> String {
        let z = crate::util::zoned_parts();
        format!("{}/{}/{}", z.year, z.month, z.day)
    }

    async fn greet(
        ctx: &ModuleContext,
        msg: &Message,
        friend: &mut Friend,
    ) -> anyhow::Result<Option<TalkOutcome>> {
        let text = msg.text.as_deref().unwrap_or("");

        // 末尾のエクスクラメーションマーク (tension)。連続の最長を取り先頭1文字を落とす
        let tension = {
            let mut best = String::new();
            let mut cur = String::new();
            for c in text.chars() {
                if c == '！' || c == '!' {
                    cur.push(c);
                } else {
                    if cur.len() > best.len() {
                        best = cur.clone();
                    }
                    cur.clear();
                }
            }
            if cur.len() > best.len() {
                best = cur;
            }
            // substr(1): 先頭を落とす
            best.chars().skip(1).collect::<String>()
        };

        let name = friend.name().map(std::string::ToString::to_string);
        let name = name.as_deref();

        if crate::util::msg_includes(text, &["こんにちは", "こんにちわ"]) {
            let out = Self::serif_name(ctx, "hello", name);
            Self::inc_love_once_per_day(ctx, &msg.user_id).await;
            return Ok(Some(TalkOutcome {
                text: out,
                reaction: None,
            }));
        }
        if crate::util::msg_includes(text, &["こんばんは", "こんばんわ"]) {
            let out = Self::serif_name(ctx, "helloNight", name);
            Self::inc_love_once_per_day(ctx, &msg.user_id).await;
            return Ok(Some(TalkOutcome {
                text: out,
                reaction: None,
            }));
        }
        if crate::util::msg_includes(text, &["おは", "おっは", "お早う"]) {
            let key = "goodMorning";
            let out = match name {
                Some(name) => ctx.runtime.serifs.get(
                    &format!("coreTalk.{key}WithName"),
                    &[("name", name), ("tension", &tension)],
                ),
                None => ctx
                    .runtime
                    .serifs
                    .get(&format!("coreTalk.{key}"), &[("tension", &tension)]),
            };
            Self::inc_love_once_per_day(ctx, &msg.user_id).await;
            return Ok(Some(TalkOutcome {
                text: out,
                reaction: None,
            }));
        }
        if crate::util::msg_includes(text, &["おやすみ", "お休み"]) {
            let out = Self::serif_name(ctx, "goodNight", name);
            Self::inc_love_once_per_day(ctx, &msg.user_id).await;
            return Ok(Some(TalkOutcome {
                text: out,
                reaction: None,
            }));
        }
        if crate::util::msg_includes(
            text,
            &["行ってくる", "行ってきます", "いってくる", "いってきます"],
        ) {
            let out = if friend.love() >= 7 {
                Self::serif_name(ctx, "itterassyaiLove", name)
            } else {
                Self::serif_name(ctx, "itterassyaiNormal", name)
            };
            Self::inc_love_once_per_day(ctx, &msg.user_id).await;
            return Ok(Some(TalkOutcome {
                text: out,
                reaction: None,
            }));
        }
        if crate::util::msg_includes(text, &["ただいま"]) {
            let out = if friend.love() >= 15 {
                Self::serif_name(ctx, "okaeriLove2", name)
            } else if friend.love() >= 7 {
                Self::serif_name_random(ctx, "okaeriLove", name)
            } else {
                Self::serif_name(ctx, "okaeriNormal", name)
            };
            Self::inc_love_once_per_day(ctx, &msg.user_id).await;
            return Ok(Some(TalkOutcome {
                text: out,
                reaction: None,
            }));
        }
        Ok(None)
    }

    async fn erait(
        ctx: &ModuleContext,
        msg: &Message,
        friend: &mut Friend,
    ) -> anyhow::Result<Option<TalkOutcome>> {
        let text = msg.text.as_deref().unwrap_or("");
        let extracted = crate::util::extracted_text(text);
        let name = friend.name().map(std::string::ToString::to_string);
        let name = name.as_deref();

        // (.+?)た(から|ので)(褒|ほ)めて / (.+?)る(から|ので)(褒|ほ)めて / (.+?)だから(褒|ほ)めて
        fn extract_thing(text: &str, patterns: &[&str]) -> Option<String> {
            for pat in patterns {
                if let Some(pos) = text.find(pat) {
                    let thing = &text[..pos];
                    if !thing.is_empty() {
                        return Some(thing.to_string());
                    }
                }
            }
            None
        }

        let thing = extract_thing(
            &extracted,
            &[
                "たから褒めて",
                "たので褒めて",
                "たからほめて",
                "たのでほめて",
            ],
        )
        .or_else(|| {
            extract_thing(
                &extracted,
                &[
                    "るから褒めて",
                    "るので褒めて",
                    "るからほめて",
                    "るのでほめて",
                ],
            )
        })
        .or_else(|| extract_thing(&extracted, &["だから褒めて", "だからほめて"]));

        if let Some(thing) = thing {
            let out = Self::serif_name_random(ctx, "eraitSpecify", name).replace("{thing}", &thing);
            return Ok(Some(TalkOutcome {
                text: out,
                reaction: None,
            }));
        }

        if !crate::util::msg_includes(text, &["褒めて", "ほめて"]) {
            return Ok(None);
        }
        let out = Self::serif_name_random(ctx, "eraitGeneral", name);
        Ok(Some(TalkOutcome {
            text: out,
            reaction: None,
        }))
    }

    async fn nadenade(
        ctx: &ModuleContext,
        msg: &Message,
        friend: &mut Friend,
    ) -> anyhow::Result<Option<TalkOutcome>> {
        let text = msg.text.as_deref().unwrap_or("");
        if !crate::util::msg_includes(text, &["なでなで"]) {
            return Ok(None);
        }

        // 1 日 1 回だけ親愛度を上げる (嫌われてない場合のみ)
        if friend.love() >= 0 {
            let today = Self::date_key();
            let mut data = friend.get_per_modules_data(MODULE_KEY).await?;
            if data.get("lastNadenadeAt").and_then(|v| v.as_str()) != Some(today.as_str()) {
                data["lastNadenadeAt"] = serde_json::json!(today);
                friend.set_per_modules_data(MODULE_KEY, data).await?;
                let _ = friend.inc_love(1).await;
            }
        }

        let love = friend.love();
        let out = if love >= 10 {
            Self::serif_random(ctx, "nadenadeLove3")
        } else if love >= 5 {
            Self::serif_random(ctx, "nadenadeLove2")
        } else if love <= -15 {
            Self::serif(ctx, "nadenadeHate4")
        } else if love <= -10 {
            Self::serif(ctx, "nadenadeHate3")
        } else if love <= -5 {
            Self::serif(ctx, "nadenadeHate2")
        } else if love <= -1 {
            Self::serif(ctx, "nadenadeHate1")
        } else {
            Self::serif(ctx, "nadenadeNormal")
        };
        Ok(Some(TalkOutcome {
            text: out,
            reaction: None,
        }))
    }
}

#[async_trait]
impl Module for TalkModule {
    fn name(&self) -> &'static str {
        MODULE_KEY
    }

    async fn install(&self, _ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        Ok(InstallOutcome::Active)
    }

    async fn on_mention(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        if msg.text.is_none() {
            return Ok(MentionResult::Pass);
        }
        let text = msg.text.clone().unwrap_or_default();
        let mut friend = Self::friend(ctx, msg).await?;

        // greet / erait (async で親愛度処理があるもの)
        if let Some(out) = Self::greet(ctx, msg, &mut friend).await? {
            crate::util::reply_note(ctx, msg, out.text, None).await?;
            return Ok(match out.reaction {
                Some(r) => MentionResult::handled_with_reaction(r),
                None => MentionResult::handled(),
            });
        }
        if let Some(out) = Self::erait(ctx, msg, &mut friend).await? {
            crate::util::reply_note(ctx, msg, out.text, None).await?;
            return Ok(MentionResult::handled());
        }

        // omedeto
        if crate::util::msg_includes(&text, &["おめでと"]) {
            let name = friend.name().map(std::string::ToString::to_string);
            let out = Self::serif_name(ctx, "omedeto", name.as_deref());
            crate::util::reply_note(ctx, msg, out, None).await?;
            return Ok(MentionResult::handled());
        }

        // nadenade
        if let Some(out) = Self::nadenade(ctx, msg, &mut friend).await? {
            crate::util::reply_note(ctx, msg, out.text, None).await?;
            return Ok(MentionResult::handled());
        }

        // kawaii
        if crate::util::msg_includes(&text, &["かわいい", "可愛い"]) {
            let love = friend.love();
            let out = if love >= 5 {
                Self::serif_random(ctx, "kawaiiLove")
            } else if love <= -3 {
                Self::serif(ctx, "kawaiiHate")
            } else {
                Self::serif_random(ctx, "kawaiiNormal")
            };
            crate::util::reply_note(ctx, msg, out, None).await?;
            return Ok(MentionResult::handled());
        }

        // suki
        if crate::util::or_match(&text, &["好き", "すき"]) {
            let love = friend.love();
            let out = if love >= 5 {
                match friend.name() {
                    Some(name) => Self::serif_name(ctx, "sukiLove", Some(name)),
                    None => Self::serif(ctx, "sukiNormal"),
                }
            } else if love <= -3 {
                // TS 版は hate が null (返信内容なし)。空文字を返す
                Self::serif(ctx, "sukiHate")
            } else {
                Self::serif(ctx, "sukiNormal")
            };
            crate::util::reply_note(ctx, msg, out, None).await?;
            return Ok(MentionResult::handled());
        }

        // hug (前のハグから 1 分経ってない場合は返信しない)
        // TS 版 regex /^はぐ(し(て|よ|よう)?)?$/ は下記の完全一致集合と同値
        let hug_match = crate::util::or_match(&text, &["ぎゅ", "むぎゅ"])
            || crate::util::or_match(
                &text,
                &["はぐ", "はぐし", "はぐして", "はぐしよ", "はぐしよう"],
            );
        if hug_match {
            let now = chrono::Utc::now().timestamp_millis();
            let mut data = friend.get_per_modules_data(MODULE_KEY).await?;
            if let Some(last) = data.get("lastHuggedAt").and_then(serde_json::Value::as_i64) {
                if now - last < 1000 * 60 {
                    return Ok(MentionResult::handled());
                }
            }
            data["lastHuggedAt"] = serde_json::json!(now);
            friend.set_per_modules_data(MODULE_KEY, data).await?;

            let love = friend.love();
            let out = if love >= 5 {
                Self::serif(ctx, "hugLove")
            } else if love <= -3 {
                Self::serif(ctx, "hugHate")
            } else {
                Self::serif(ctx, "hugNormal")
            };
            crate::util::reply_note(ctx, msg, out, None).await?;
            return Ok(MentionResult::handled());
        }

        // humu
        if crate::util::msg_includes(&text, &["踏んで"]) {
            let love = friend.love();
            let out = if love >= 5 {
                Self::serif(ctx, "humuLove")
            } else if love <= -3 {
                Self::serif(ctx, "humuHate")
            } else {
                Self::serif(ctx, "humuNormal")
            };
            crate::util::reply_note(ctx, msg, out, None).await?;
            return Ok(MentionResult::handled());
        }

        // batou
        if crate::util::msg_includes(&text, &["罵倒して", "罵って"]) {
            let love = friend.love();
            let out = if love >= 5 {
                Self::serif(ctx, "batouLove")
            } else if love <= -5 {
                Self::serif(ctx, "batouHate")
            } else {
                Self::serif(ctx, "batouNormal")
            };
            crate::util::reply_note(ctx, msg, out, None).await?;
            return Ok(MentionResult::handled());
        }

        // itai
        if crate::util::or_match(&text, &["痛い", "いたい"])
            || crate::util::extracted_text(&text).ends_with("痛い")
        {
            let name = friend.name().map(std::string::ToString::to_string);
            let out = Self::serif_name(ctx, "itai", name.as_deref());
            crate::util::reply_note(ctx, msg, out, None).await?;
            return Ok(MentionResult::handled());
        }

        // ote
        if crate::util::or_match(&text, &["お手"]) {
            let love = friend.love();
            let out = if love >= 10 {
                Self::serif(ctx, "oteLove2")
            } else if love >= 5 {
                Self::serif(ctx, "oteLove1")
            } else {
                Self::serif(ctx, "oteNormal")
            };
            crate::util::reply_note(ctx, msg, out, None).await?;
            return Ok(MentionResult::handled());
        }

        // ponkotu / rmrf: 親愛度を下げて angry リアクションのみ
        if crate::util::msg_includes(&text, &["ぽんこつ"]) {
            let _ = friend.dec_love(1).await;
            return Ok(MentionResult::handled_with_reaction("angry"));
        }
        if crate::util::msg_includes(&text, &["rm -rf"]) {
            let _ = friend.dec_love(1).await;
            return Ok(MentionResult::handled_with_reaction("angry"));
        }

        // shutdown
        if crate::util::msg_includes(&text, &["shutdown"]) {
            crate::util::reply_note(ctx, msg, Self::serif(ctx, "shutdown"), None).await?;
            return Ok(MentionResult::handled_with_reaction("confused"));
        }

        Ok(MentionResult::Pass)
    }
}
