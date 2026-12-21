//! poll モジュール。TS 版 `src/modules/poll/index.ts` の移植。
//! 1 時間毎に 10% の確率でアンケート投稿、15 分後に結果発表。

use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use rand::RngExt;
use serde_json::json;
use std::sync::Arc;

use crate::vocabulary::gen_item;

pub const POLLS: &[(&str, &str)] = &[
    (
        "珍しそうなもの",
        "みなさんは、どれがいちばん珍しいと思いますか？",
    ),
    (
        "美味しそうなもの",
        "みなさんは、どれがいちばん美味しいと思いますか？",
    ),
    (
        "重そうなもの",
        "みなさんは、どれがいちばん重いと思いますか？",
    ),
    ("欲しいもの", "みなさんは、どれがいちばん欲しいですか？"),
    (
        "無人島に持っていきたいもの",
        "みなさんは、無人島にひとつ持っていけるとしたらどれにしますか？",
    ),
    (
        "家に飾りたいもの",
        "みなさんは、家に飾るとしたらどれにしますか？",
    ),
    (
        "売れそうなもの",
        "みなさんは、どれがいちばん売れそうだと思いますか？",
    ),
    (
        "降ってきてほしいもの",
        "みなさんは、どれが空から降ってきてほしいですか？",
    ),
    ("携帯したいもの", "みなさんは、どれを携帯したいですか？"),
    (
        "商品化したいもの",
        "みなさんは、商品化するとしたらどれにしますか？",
    ),
    (
        "発掘されそうなもの",
        "みなさんは、遺跡から発掘されそうなものはどれだと思いますか？",
    ),
    (
        "良い香りがしそうなもの",
        "みなさんは、どれがいちばんいい香りがすると思いますか？",
    ),
    (
        "高値で取引されそうなもの",
        "みなさんは、どれがいちばん高値で取引されると思いますか？",
    ),
    (
        "地球周回軌道上にありそうなもの",
        "みなさんは、どれが地球周回軌道上を漂っていそうだと思いますか？",
    ),
    (
        "プレゼントしたいもの",
        "みなさんは、私にプレゼントしてくれるとしたらどれにしますか？",
    ),
    (
        "プレゼントされたいもの",
        "みなさんは、プレゼントでもらうとしたらどれにしますか？",
    ),
    (
        "私が持ってそうなもの",
        "みなさんは、私が持ってそうなものはどれだと思いますか？",
    ),
    (
        "流行りそうなもの",
        "みなさんは、どれが流行りそうだと思いますか？",
    ),
    ("朝ごはん", "みなさんは、朝ごはんにどれが食べたいですか？"),
    (
        "お昼ごはん",
        "みなさんは、お昼ごはんにどれが食べたいですか？",
    ),
    ("お夕飯", "みなさんは、お夕飯にどれが食べたいですか？"),
    (
        "体に良さそうなもの",
        "みなさんは、どれが体に良さそうだと思いますか？",
    ),
    (
        "後世に遺したいもの",
        "みなさんは、どれを後世に遺したいですか？",
    ),
    (
        "楽器になりそうなもの",
        "みなさんは、どれが楽器になりそうだと思いますか？",
    ),
    (
        "お味噌汁の具にしたいもの",
        "みなさんは、お味噌汁の具にするとしたらどれがいいですか？",
    ),
    (
        "ふりかけにしたいもの",
        "みなさんは、どれをごはんにふりかけたいですか？",
    ),
    ("よく見かけるもの", "みなさんは、どれをよく見かけますか？"),
    (
        "道に落ちてそうなもの",
        "みなさんは、道端に落ちてそうなものはどれだと思いますか？",
    ),
    (
        "美術館に置いてそうなもの",
        "みなさんは、この中で美術館に置いてありそうなものはどれだと思いますか？",
    ),
    (
        "教室にありそうなもの",
        "みなさんは、教室にありそうなものってどれだと思いますか？",
    ),
    (
        "絵文字になってほしいもの",
        "絵文字になってほしいものはどれですか？",
    ),
    (
        "Misskey本部にありそうなもの",
        "みなさんは、Misskey本部にありそうなものはどれだと思いますか？",
    ),
    ("燃えるゴミ", "みなさんは、どれが燃えるゴミだと思いますか？"),
    (
        "好きなおにぎりの具",
        "みなさんの好きなおにぎりの具はなんですか？",
    ),
];

const POLL_DURATION_MS: u64 = 1000 * 60 * 15;

pub struct PollModule;

impl PollModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    async fn post(ctx: &ModuleContext) -> anyhow::Result<()> {
        // thread_rng は Send でないため await の前にスコープで落とす
        let (title, question, choices) = {
            let mut rng = rand::rng();
            let (t, q) = POLLS[rng.random_range(0..POLLS.len())];
            let c: Vec<String> = (0..4).map(|_| gen_item(&mut rng)).collect();
            (t, q, c)
        };

        let note = ctx
            .runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(question.to_string()),
                poll: Some(ai_misskey::CreatePoll {
                    choices,
                    expires_at: None,
                    expired_after: Some(POLL_DURATION_MS as i64),
                    multiple: Some(false),
                }),
                ..Default::default()
            })
            .await?;

        // 結果発表タイマー (TS 版: duration + 3000ms)
        ctx.runtime
            .set_timeout_with_persistence(
                "poll",
                std::time::Duration::from_millis(POLL_DURATION_MS + 3000),
                Some(json!({
                    "title": title,
                    "noteId": note.id,
                })),
            )
            .await;
        Ok(())
    }
}

#[async_trait]
impl Module for PollModule {
    fn name(&self) -> &'static str {
        "poll"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        if !ctx.runtime.config.features.poll {
            return Ok(InstallOutcome::Disabled);
        }
        ctx.every(
            std::time::Duration::from_secs(3600),
            |task_ctx| async move {
                let roll = {
                    let mut rng = rand::rng();
                    rng.random_range(0.0..1.0f64)
                };
                if roll < 0.1 {
                    if let Err(e) = PollModule::post(&task_ctx).await {
                        tracing::warn!(error = %e, "poll post failed");
                    }
                }
            },
        );
        Ok(InstallOutcome::Active)
    }

    async fn on_mention(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        // TS 版: master のみ `/poll` で手動投稿
        let Some(text) = &msg.text else {
            return Ok(MentionResult::Pass);
        };
        if !text.contains("/poll") {
            return Ok(MentionResult::Pass);
        }
        let is_master = ctx
            .runtime
            .config
            .bot
            .master
            .as_deref()
            .is_some_and(|m| m == msg.username)
            && msg.host.is_none();
        if !is_master {
            return Ok(MentionResult::Pass);
        }

        tracing::info!("manually poll requested");
        PollModule::post(ctx).await?;
        Ok(MentionResult::handled())
    }

    async fn on_timeout(
        &self,
        ctx: &ModuleContext,
        data: Option<&serde_json::Value>,
    ) -> anyhow::Result<()> {
        let Some(data) = data else { return Ok(()) };
        let title = data.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let note_id = data.get("noteId").and_then(|v| v.as_str()).unwrap_or("");

        let note = match ctx.runtime.api.show_note(note_id).await {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!(error = %e, "failed to fetch poll note");
                return Ok(());
            }
        };
        let Some(poll) = note.poll else {
            return Ok(());
        };
        if poll.choices.is_empty() {
            return Ok(());
        }

        let max_votes = poll.choices.iter().map(|c| c.votes).max().unwrap_or(0);
        let most_voted: Vec<_> = poll
            .choices
            .iter()
            .filter(|c| c.votes == max_votes)
            .collect();

        let (cw, text) = if max_votes == 0 {
            (None, "投票はありませんでした".to_string())
        } else if most_voted.len() == 1 {
            (
                Some(format!("{title}アンケートの結果発表です！")),
                format!(
                    "結果は{}票の「{}」でした！",
                    most_voted[0].votes, most_voted[0].text
                ),
            )
        } else {
            let joined = most_voted
                .iter()
                .map(|c| format!("「{}」", c.text))
                .collect::<Vec<_>>()
                .join("と");
            (
                Some(format!("{title}アンケートの結果発表です！")),
                format!("結果は{}票の{}でした！", max_votes, joined),
            )
        };

        ctx.runtime
            .api
            .create_note(ai_misskey::CreateNote {
                text: Some(text),
                cw,
                renote_id: Some(note_id.to_string()),
                ..Default::default()
            })
            .await?;
        Ok(())
    }
}
