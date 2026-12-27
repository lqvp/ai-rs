//! reminder モジュール。TS 版 `src/modules/reminder/index.ts` の移植。
//! やることのリマインド。12 時間毎に催促する。

use ai_core::{ContextResult, InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

const MODULE_KEY: &str = "reminder";
const NOTIFY_INTERVAL_SECS: u64 = 60 * 60 * 12;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Remind {
    id: String,
    user_id: String,
    is_chat: bool,
    thing: Option<String>,
    quote_id: Option<String>,
    #[serde(default)]
    audience: Option<ReminderAudience>,
    #[serde(default)]
    times: u32,
    created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReminderAudience {
    visibility: String,
    visible_user_ids: Vec<String>,
    local_only: bool,
}

impl ReminderAudience {
    fn from_message(msg: &Message) -> Option<Self> {
        let visibility = msg.visibility.as_deref()?;
        if msg.is_chat || !matches!(visibility, "public" | "home" | "specified") {
            return None;
        }
        Some(Self {
            visibility: visibility.to_owned(),
            visible_user_ids: msg.visible_user_ids.clone(),
            local_only: msg.raw["localOnly"].as_bool().unwrap_or(true),
        })
    }
}

impl Remind {
    fn notification_visibility(&self) -> &str {
        // 旧データの公開範囲は復元できないため、依頼者のみに送る。
        self.audience
            .as_ref()
            .map_or("specified", |audience| audience.visibility.as_str())
    }

    fn notification_note(&self, text: String) -> ai_misskey::CreateNote {
        let visibility = self.notification_visibility();
        let local_only = self
            .audience
            .as_ref()
            .is_none_or(|audience| audience.local_only);
        let mut note = ai_misskey::CreateNote {
            text: Some(text),
            // public の場合は従来どおり bot の投稿設定に従う。
            visibility: (visibility != "public").then(|| visibility.to_owned()),
            local_only: Some(local_only),
            ..Default::default()
        };
        if visibility == "specified" {
            let mut ids = self
                .audience
                .as_ref()
                .map_or_else(Vec::new, |audience| audience.visible_user_ids.clone());
            ids.push(self.user_id.clone());
            ids.sort_unstable();
            ids.dedup();
            note.extra
                .insert("visibleUserIds".to_owned(), serde_json::json!(ids));
            // 引用元のリモート投稿者にも配送されるため、依頼への返信にする。
            note.reply_id = Some(self.id.clone());
        } else if let Some(quote_id) = self.quote_id.as_ref().filter(|_| self.thing.is_none()) {
            note.renote_id = Some(quote_id.clone());
        } else {
            note.renote_id = Some(self.id.clone());
        }
        note
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ReminderData {
    #[serde(default)]
    reminds: HashMap<String, Remind>,
}

pub struct ReminderModule;

impl ReminderModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    fn serif(ctx: &ModuleContext, key: &str, vars: &[(&str, &str)]) -> String {
        ctx.runtime.serifs.get(&format!("reminder.{key}"), vars)
    }

    async fn load(ctx: &ModuleContext) -> ReminderData {
        ctx.get_data().await.ok().flatten().unwrap_or_default()
    }

    async fn subscribe(ctx: &ModuleContext, key: &str, is_chat: bool, target_id: &str, id: &str) {
        let now = chrono::Utc::now().timestamp_millis();
        let doc = ai_store::models::ContextDoc {
            module: MODULE_KEY.to_string(),
            key: Some(key.to_string()),
            is_chat,
            target_id: target_id.to_string(),
            data: Some(serde_json::json!({ "id": id })),
            created_at: now,
            expires_at: None,
        };
        if let Err(e) = ctx.runtime.store.save_context(&doc).await {
            tracing::warn!(error = %e, "reminder: failed to subscribe");
        }
    }

    async fn unsubscribe(ctx: &ModuleContext, key: &str) {
        if let Err(e) = ctx
            .runtime
            .store
            .remove_contexts_by_key(MODULE_KEY, key)
            .await
        {
            tracing::warn!(error = %e, "reminder: failed to unsubscribe");
        }
    }

    /// 呼び名つきの notify せりふ (TS 版の name 分岐相当)
    fn notify_serif(ctx: &ModuleContext, thing: Option<&str>, name: Option<&str>) -> String {
        match (thing, name) {
            (Some(thing), Some(name)) => Self::serif(
                ctx,
                "notifyWithThingWithName",
                &[("thing", thing), ("name", name)],
            ),
            (Some(thing), None) => Self::serif(ctx, "notifyWithThing", &[("thing", thing)]),
            (None, Some(name)) => Self::serif(ctx, "notifyWithName", &[("name", name)]),
            (None, None) => Self::serif(ctx, "notify", &[]),
        }
    }
}

#[async_trait]
impl Module for ReminderModule {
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
        let Some(raw_text) = &msg.text else {
            return Ok(MentionResult::Pass);
        };
        let text = crate::util::extracted_text(raw_text).to_lowercase();

        let is_remind = text.starts_with("remind")
            || text.starts_with("todo")
            || text.starts_with("リマインド")
            || text.starts_with("やること");
        if !is_remind {
            return Ok(MentionResult::Pass);
        }

        // 一覧表示
        let is_list = text.starts_with("reminds")
            || text.starts_with("todos")
            || text.starts_with("リマインド一覧")
            || text.starts_with("やること一覧")
            || text.starts_with("やることリスト")
            || text.starts_with("リマインドリスト");
        if is_list {
            let data = Self::load(ctx).await;
            let host = ctx.runtime.config.server.host.clone();
            let items: Vec<String> = data
                .reminds
                .values()
                .filter(|r| r.user_id == msg.user_id)
                .map(|r| match (&r.thing, &r.quote_id) {
                    (Some(thing), _) => format!("・{thing}"),
                    (None, Some(q)) => format!("・[{q}]({host}/notes/{q})"),
                    _ => "・?".to_string(),
                })
                .collect();
            let body = format!("{}\n{}", Self::serif(ctx, "reminds", &[]), items.join("\n"));
            crate::util::reply_note(ctx, msg, body, None).await?;
            return Ok(MentionResult::handled());
        }

        // 先頭のコマンド語を落とす (TS 版と同じロジック):
        // `<word><空白><rest>` なら先頭語を除去、それ以外は空文字に
        let bytes = text.as_str();
        let first_ws = bytes.find(|c: char| c.is_whitespace());
        let after_command = match first_ws {
            Some(i) if !bytes[i..].trim_start().is_empty() => bytes[i..].trim_start().to_string(),
            _ => String::new(),
        };
        let separator_index = after_command.find(' ').map_or_else(
            || after_command.find('\n').map_or(-1, |i| i as i64),
            |i| i as i64,
        );
        // find はバイト境界を返すのでバイトスライスで切り出す
        let start = (separator_index + 1) as usize;
        let thing = if start <= after_command.len() {
            after_command[start..].trim().to_string()
        } else {
            String::new()
        };

        if (thing.is_empty() && msg.quote_id.is_none())
            || msg.visibility.as_deref() == Some("followers")
        {
            crate::util::reply_note(ctx, msg, Self::serif(ctx, "invalid", &[]), None).await?;
            return Ok(MentionResult::handled_with_reaction("🆖"));
        }

        let remind = Remind {
            id: msg.id.clone(),
            user_id: msg.user_id.clone(),
            is_chat: msg.is_chat,
            thing: if thing.is_empty() { None } else { Some(thing) },
            quote_id: msg.quote_id.clone(),
            audience: ReminderAudience::from_message(msg),
            times: 0,
            created_at: chrono::Utc::now().timestamp_millis(),
        };
        // 他ユーザーの同時登録を消さないよう不可分に挿入する
        {
            let r = remind.clone();
            ctx.update_data::<ReminderData, (), _>(move |cur| {
                let mut data = cur.unwrap_or_default();
                data.reminds.insert(r.id.clone(), r);
                (data, ())
            })
            .await?;
        }

        // メンションを subscribe
        let target = if msg.is_chat {
            msg.user_id.clone()
        } else {
            msg.id.clone()
        };
        Self::subscribe(ctx, &remind.id, msg.is_chat, &target, &remind.id).await;

        // 引用元を subscribe
        if let Some(quote_id) = &msg.quote_id {
            Self::subscribe(ctx, &remind.id, false, quote_id, &remind.id).await;
        }

        // タイマーセット (永続)
        ctx.runtime
            .set_timeout_with_persistence(
                MODULE_KEY,
                std::time::Duration::from_secs(NOTIFY_INTERVAL_SECS),
                Some(serde_json::json!({ "id": remind.id })),
            )
            .await;

        Ok(MentionResult::handled_with_reaction("🆗"))
    }

    async fn on_context_reply(
        &self,
        ctx: &ModuleContext,
        key: Option<&str>,
        msg: &Message,
        data: Option<&serde_json::Value>,
    ) -> anyhow::Result<ContextResult> {
        let Some(data) = data else {
            return Ok(ContextResult::Pass);
        };
        let Some(id) = data.get("id").and_then(|v| v.as_str()) else {
            return Ok(ContextResult::Pass);
        };
        if msg.text.is_none() {
            return Ok(ContextResult::handled());
        }
        let text = msg.text.clone().unwrap_or_default();

        let store_data = Self::load(ctx).await;
        let Some(remind) = store_data.reminds.get(id).cloned() else {
            if let Some(key) = key {
                Self::unsubscribe(ctx, key).await;
            }
            return Ok(ContextResult::handled());
        };

        let done = crate::util::msg_includes(&text, &["done", "やった", "やりました", "はい"]);
        let cancel = crate::util::msg_includes(&text, &["やめる", "やめた", "キャンセル"]);
        let is_oneself = msg.user_id == remind.user_id;

        if (done || cancel) && is_oneself {
            if let Some(key) = key {
                Self::unsubscribe(ctx, key).await;
            }
            let id_owned = id.to_string();
            let _ = ctx
                .update_data::<ReminderData, (), _>(move |cur| {
                    let mut data = cur.unwrap_or_default();
                    data.reminds.remove(&id_owned);
                    (data, ())
                })
                .await;

            if done {
                // 呼び名の有無でせりふ配列を分ける (TS 版 serifs.reminder.done 相当)
                let name = ai_core::Friend::load(&ctx.runtime.store, &msg.user_id)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|f| f.name().map(std::string::ToString::to_string));
                let reply_text = match name {
                    Some(name) => ctx
                        .runtime
                        .serifs
                        .get_random("reminder.doneWithName")
                        .map_or_else(
                            || format!("よく出来ました、{name}♪"),
                            |t| t.replace("{name}", &name),
                        ),
                    None => ctx
                        .runtime
                        .serifs
                        .get_random("reminder.done")
                        .unwrap_or_else(|| "よく出来ました♪".to_string()),
                };
                crate::util::reply_note(ctx, msg, reply_text, None).await?;
            } else {
                crate::util::reply_note(ctx, msg, Self::serif(ctx, "cancel", &[]), None).await?;
            }
            return Ok(ContextResult::handled());
        } else if !is_oneself {
            crate::util::reply_note(ctx, msg, Self::serif(ctx, "doneFromInvalidUser", &[]), None)
                .await?;
            return Ok(ContextResult::handled());
        }

        // 関係ない返信。チャットの場合は購読解除のみ (TS parity)
        if msg.is_chat {
            if let Some(key) = key {
                Self::unsubscribe(ctx, key).await;
            }
        }
        Ok(ContextResult::Pass)
    }

    async fn on_timeout(
        &self,
        ctx: &ModuleContext,
        data: Option<&serde_json::Value>,
    ) -> anyhow::Result<()> {
        let Some(data) = data else { return Ok(()) };
        let Some(id) = data.get("id").and_then(|v| v.as_str()) else {
            return Ok(());
        };

        // times のインクリメントを不可分に行う
        let id_owned = id.to_string();
        let remind = ctx
            .update_data::<ReminderData, Option<Remind>, _>(move |cur| {
                let mut data = cur.unwrap_or_default();
                let result = if let Some(remind) = data.reminds.get_mut(&id_owned) {
                    remind.times += 1;
                    Some(remind.clone())
                } else {
                    None
                };
                (data, result)
            })
            .await?;
        let Some(remind) = remind else {
            return Ok(());
        };

        // friend は名前・acct のためだけに使う。doc が無い場合でも
        // 通知自体は届ける (TS 版はメモリ上に必ず Friend があったが、
        // Rust 版では doc 未作成のケースがあり得るため)
        let friend = ai_core::Friend::load(&ctx.runtime.store, &remind.user_id)
            .await
            .ok()
            .flatten();
        let name = friend
            .as_ref()
            .and_then(|f| f.name().map(std::string::ToString::to_string));

        let reply_target_id: String;
        if remind.is_chat {
            let text = Self::notify_serif(ctx, remind.thing.as_deref(), name.as_deref());
            ctx.runtime
                .api
                .create_chat_message(&remind.user_id, &text)
                .await?;
            reply_target_id = remind.user_id.clone();
        } else {
            let text = if remind.notification_visibility() == "specified" {
                // 追加のメンションによるリモート配送を避ける。
                Self::notify_serif(ctx, None, None)
            } else {
                let doc = ctx
                    .runtime
                    .store
                    .get_friend(&remind.user_id)
                    .await
                    .ok()
                    .flatten();
                let acct = match doc {
                    Some(f) => match &f.user.host {
                        Some(host) => format!("@{}@{}", f.user.username, host),
                        None => format!("@{}", f.user.username),
                    },
                    None => String::new(),
                };
                format!(
                    "{} {}",
                    acct,
                    Self::notify_serif(ctx, None, name.as_deref())
                )
            };
            let note_result = ctx
                .runtime
                .api
                .create_note(remind.notification_note(text))
                .await;
            match note_result {
                Ok(note) => {
                    reply_target_id = note.id;
                }
                Err(ai_misskey::ApiError::Api { status: 400, .. }) => {
                    // 返信・引用先が消されていたらリマインダー解除。
                    Self::unsubscribe(ctx, &remind.id).await;
                    let id_owned2 = id.to_string();
                    let _ = ctx
                        .update_data::<ReminderData, (), _>(move |cur| {
                            let mut data = cur.unwrap_or_default();
                            data.reminds.remove(&id_owned2);
                            (data, ())
                        })
                        .await;
                    return Ok(());
                }
                Err(_) => return Ok(()),
            }
        }

        Self::subscribe(
            ctx,
            &remind.id,
            remind.is_chat,
            &reply_target_id,
            &remind.id,
        )
        .await;
        ctx.runtime
            .set_timeout_with_persistence(
                MODULE_KEY,
                std::time::Duration::from_secs(NOTIFY_INTERVAL_SECS),
                Some(serde_json::json!({ "id": remind.id })),
            )
            .await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pending_reminder() -> Remind {
        serde_json::from_value(json!({
            "id": "request",
            "user_id": "requester",
            "is_chat": false,
            "thing": null,
            "quote_id": "public-target",
            "created_at": 0
        }))
        .unwrap()
    }

    #[test]
    fn specified_quote_reminder_keeps_its_audience_after_reload() {
        let msg = Message {
            id: "request".into(),
            user_id: "requester".into(),
            username: "requester".into(),
            host: None,
            birthday: None,
            text: Some("remind".into()),
            is_chat: false,
            reply_id: None,
            quote_id: Some("public-target".into()),
            visibility: Some("specified".into()),
            visible_user_ids: vec!["bot".into(), "recipient".into()],
            raw: json!({ "localOnly": false }),
        };
        let mut remind = pending_reminder();
        remind.audience = ReminderAudience::from_message(&msg);
        let restored: Remind =
            serde_json::from_value(serde_json::to_value(remind).unwrap()).unwrap();
        let note = serde_json::to_value(restored.notification_note("Reminder".into())).unwrap();
        assert_eq!(
            note,
            json!({
                "text": "Reminder",
                "visibility": "specified",
                "visibleUserIds": ["bot", "recipient", "requester"],
                "localOnly": false,
                "replyId": "request"
            })
        );
    }

    #[test]
    fn legacy_quote_reminder_is_local_and_requester_only() {
        let note =
            serde_json::to_value(pending_reminder().notification_note("Reminder".into())).unwrap();
        assert_eq!(
            note,
            json!({
                "text": "Reminder",
                "visibility": "specified",
                "visibleUserIds": ["requester"],
                "localOnly": true,
                "replyId": "request"
            })
        );
    }

    #[test]
    fn home_reminder_can_quote_without_widening_visibility_or_federating() {
        let mut remind = pending_reminder();
        remind.audience = Some(ReminderAudience {
            visibility: "home".into(),
            visible_user_ids: vec![],
            local_only: true,
        });
        let note = serde_json::to_value(remind.notification_note("Reminder".into())).unwrap();
        assert_eq!(
            note,
            json!({
                "text": "Reminder",
                "visibility": "home",
                "localOnly": true,
                "renoteId": "public-target"
            })
        );
    }
}
