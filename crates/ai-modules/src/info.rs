//! info モジュール。TS 版 `src/modules/info/index.ts` の移植。
//! `info` メンションで稼働情報を返す。master には詳細診断を指定公開で送る。
//!
//! 適応メモ: TS 版は Node 固有のイベントループ遅延・GC・heap 統計を扱うが、
//! Rust には該当概念がないため除外し、RSS・ホストメモリ・load average・
//! モジュール状態・DB 統計を sysinfo/ストア由来で報告する。

use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Instant;

pub struct InfoModule {
    start_time: Instant,
    started_at: chrono::DateTime<chrono::Utc>,
}

impl InfoModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            start_time: Instant::now(),
            started_at: chrono::Utc::now(),
        })
    }

    /// TS 版 parseInfoCommand。トークン先頭が info(/info) で始まるかを見る。
    fn parse_command(text: &str) -> Option<&'static str> {
        let tokens: Vec<&str> = text.split_whitespace().collect();
        for (i, token) in tokens.iter().enumerate() {
            let lower = token.to_lowercase();
            let suffix = lower
                .strip_prefix("/info")
                .or_else(|| lower.strip_prefix("info"));
            let Some(suffix) = suffix else { continue };

            // `information` / `info.example.com` / `info@example.com` はコマンドではない
            if let Some(first) = suffix.chars().next() {
                if first.is_ascii_alphanumeric() || matches!(first, '_' | '.' | '@' | '/' | '-') {
                    continue;
                }
            }

            if suffix.is_empty() {
                if let Some(sub) = tokens.get(i + 1).map(|s| s.to_lowercase()) {
                    if sub == "full" || sub == "detail" {
                        return Some("full");
                    }
                    if sub == "modules" || sub == "module" {
                        return Some("modules");
                    }
                }
            }
            return Some("summary");
        }
        None
    }

    fn format_memory(bytes: u64) -> String {
        if bytes == 0 {
            return "0 B".to_string();
        }
        let sizes = ["B", "KB", "MB", "GB", "TB"];
        let k = 1024_f64;
        let i = ((bytes as f64).ln() / k.ln()).floor() as usize;
        let i = i.min(sizes.len() - 1);
        let v = bytes as f64 / k.powi(i as i32);
        // precision 2 で丸めて末尾 0 を落とす
        let rounded = (v * 100.0).round() / 100.0;
        format!("{} {}", rounded, sizes[i])
    }

    fn format_uptime(secs: u64) -> String {
        let days = secs / 86400;
        let hours = (secs % 86400) / 3600;
        let minutes = (secs % 3600) / 60;
        let seconds = secs % 60;
        let mut out = String::new();
        if days > 0 {
            out.push_str(&format!("{days}日"));
        }
        if hours > 0 {
            out.push_str(&format!("{hours}時間"));
        }
        if minutes > 0 {
            out.push_str(&format!("{minutes}分"));
        }
        if out.is_empty() {
            out.push_str(&format!("{seconds}秒"));
        }
        out
    }

    fn render_public(&self, ctx: &ModuleContext) -> String {
        let bot_name = ctx
            .runtime
            .config
            .bot
            .names
            .first()
            .cloned()
            .unwrap_or_else(|| "藍".to_string());
        let server_label = match &ctx.runtime.config.server.name {
            Some(name) => format!("{} ({})", name, ctx.runtime.config.server.host),
            None => ctx.runtime.config.server.host.clone(),
        };
        let version = env!("CARGO_PKG_VERSION");
        let uptime = Self::format_uptime(self.start_time.elapsed().as_secs());
        [
            format!("ℹ️ **{bot_name} info**"),
            "- 状態: ✅ 稼働中".to_string(),
            format!("- バージョン: `{version}`"),
            format!("- 稼働時間: {uptime}"),
            format!("- サーバー: {server_label}"),
        ]
        .join("\n")
    }

    fn render_master(&self, ctx: &ModuleContext, kind: &str) -> String {
        let bot_name = ctx
            .runtime
            .config
            .bot
            .names
            .first()
            .cloned()
            .unwrap_or_else(|| "藍".to_string());
        let version = env!("CARGO_PKG_VERSION");
        let uptime = Self::format_uptime(self.start_time.elapsed().as_secs());

        // モジュール状態の集計
        let states = ctx.runtime.module_states.lock().unwrap().clone();
        let mut active = Vec::new();
        let mut disabled = Vec::new();
        let mut failed = Vec::new();
        let mut not_run = Vec::new();
        for (name, state) in &states {
            match state {
                1 => active.push(name.clone()),
                2 => disabled.push(name.clone()),
                3 => failed.push(name.clone()),
                _ => not_run.push(name.clone()),
            }
        }
        active.sort();
        disabled.sort();
        failed.sort();
        not_run.sort();
        let total = states.len();
        let join_or_none = |v: &[String]| {
            if v.is_empty() {
                "なし".to_string()
            } else {
                v.join(", ")
            }
        };

        if kind == "modules" {
            return [
                format!("📦 **{bot_name} モジュール一覧**"),
                format!("- ✅ 有効 ({}): {}", active.len(), join_or_none(&active)),
                format!(
                    "- ❌ 無効 ({}): {}",
                    disabled.len(),
                    join_or_none(&disabled)
                ),
                format!(
                    "- 🚨 起動失敗 ({}): {}",
                    failed.len(),
                    join_or_none(&failed)
                ),
                format!("- ⏸ 未実行 ({}): {}", not_run.len(), join_or_none(&not_run)),
            ]
            .join("\n");
        }

        // ホスト情報 (sysinfo)
        let (used_mem, total_mem, cpu_count) = match sysinfo::System::new() {
            Ok(mut sys) => {
                sys.refresh_memory();
                sys.refresh_cpu_usage();
                (sys.used_memory(), sys.total_memory(), sys.cpus().len())
            }
            Err(_) => (0, 0, 0),
        };
        let load = sysinfo::System::load_average().unwrap_or(sysinfo::LoadAvg {
            one: 0.0,
            five: 0.0,
            fifteen: 0.0,
        });
        let mem_ratio = used_mem as f64 / total_mem.max(1) as f64;

        // ヘルス評価 (TS 版 evaluateInfoHealth の Rust 適応版)
        let mut reasons = Vec::new();
        if mem_ratio >= 0.9 {
            reasons.push("ホストメモリ残量が少ない");
        }
        if !failed.is_empty() {
            reasons.push("起動失敗モジュールあり");
        }
        let (icon, label) = if reasons.is_empty() {
            ("✅", "正常")
        } else if reasons.len() == 1 {
            ("⚠️", "注意")
        } else {
            ("🚨", "要確認")
        };
        let health_suffix = if reasons.is_empty() {
            String::new()
        } else {
            format!("（{}）", reasons.join(", "))
        };

        let mut lines = vec![
            format!("💾 **{bot_name} ステータス** — {icon} {label}{health_suffix}"),
            format!("`{version}` / 稼働時間 **{uptime}** / Rust"),
            String::new(),
            "🩺 **ヘルス**".to_string(),
            format!(
                "- メモリ: ホスト {}/{} ({:.1}%), Load avg {:.2} / {:.2} / {:.2}",
                Self::format_memory(used_mem),
                Self::format_memory(total_mem),
                mem_ratio * 100.0,
                load.one,
                load.five,
                load.fifteen,
            ),
            format!(
                "- 起動: {}",
                self.started_at
                    .with_timezone(&chrono_tz::Asia::Tokyo)
                    .format("%Y/%m/%d %H:%M:%S")
            ),
            String::new(),
            "📦 **モジュール**".to_string(),
            format!(
                "- 有効 {}/{} / 無効 {} / 起動失敗 {}",
                active.len(),
                total,
                join_or_none(&disabled),
                join_or_none(&failed),
            ),
        ];

        if kind == "full" {
            lines.push(String::new());
            lines.push("💻 **ホスト**".to_string());
            lines.push(format!(
                "- OS: {} {}",
                sysinfo::System::name().unwrap_or_default(),
                sysinfo::System::os_version().unwrap_or_default(),
            ));
            lines.push(format!("- CPU: {}コア", cpu_count));
            lines.push(format!(
                "- kernel: {}",
                sysinfo::System::kernel_version().unwrap_or_default()
            ));
            lines.push(String::new());
            lines.push("📮 **投稿・機能**".to_string());
            lines.push(format!(
                "- 投稿: 公開範囲 {} / public投稿制限 {}",
                ctx.runtime
                    .config
                    .posting
                    .default_visibility
                    .as_deref()
                    .unwrap_or("未設定"),
                if ctx.runtime.config.posting.force_non_public {
                    "有効"
                } else {
                    "無効"
                },
            ));
            let f = &ctx.runtime.config.features;
            let features = [
                ("keyword", f.keyword),
                ("reversi", f.reversi),
                ("noting", f.noting),
                ("chart", f.chart),
                ("timeSignal", f.time_signal),
                ("serverMonitoring", f.server_monitoring),
                ("checkEmojis", f.check_emojis),
                ("maze", f.maze),
                ("poll", f.poll),
            ]
            .iter()
            .map(|(n, v)| format!("{}{}", n, if *v { "✅" } else { "❌" }))
            .collect::<Vec<_>>()
            .join(" ");
            lines.push(format!("- 基本機能: {features}"));
            lines.push(format!(
                "- 更新チェック: {}",
                if ctx.runtime.config.update_checker.enabled {
                    "有効"
                } else {
                    "無効"
                },
            ));
        } else {
            lines.push(String::new());
            lines.push("`info full` で詳細、`info modules` でモジュール一覧".to_string());
        }
        lines.join("\n")
    }
}

#[async_trait]
impl Module for InfoModule {
    fn name(&self) -> &'static str {
        "info"
    }

    async fn install(&self, _ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        Ok(InstallOutcome::Active)
    }

    async fn on_mention(
        &self,
        ctx: &ModuleContext,
        msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        let Some(text) = &msg.text else {
            return Ok(MentionResult::Pass);
        };
        let Some(kind) = Self::parse_command(text) else {
            return Ok(MentionResult::Pass);
        };

        let is_master = msg.host.is_none()
            && ctx
                .runtime
                .config
                .bot
                .master
                .as_ref()
                .is_some_and(|m| &msg.username == m);

        if !is_master {
            let body = self.render_public(ctx);
            crate::util::reply_note(ctx, msg, body, None).await?;
            return Ok(MentionResult::handled_with_reaction("💾"));
        }

        let body = self.render_master(ctx, kind);
        // master かつノート (チャットでない) なら指定公開ノートで送る (TS parity)
        if !msg.is_chat {
            ctx.runtime
                .api
                .create_note(ai_misskey::CreateNote {
                    text: Some(format!("@{}\n{}", msg.username, body)),
                    visibility: Some("specified".to_string()),
                    extra: serde_json::json!({ "visibleUserIds": [msg.user_id] })
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                    ..Default::default()
                })
                .await?;
            crate::util::reply_note(
                ctx,
                msg,
                "詳細な診断情報は指定公開ノートで送信しました。".to_string(),
                None,
            )
            .await?;
        } else {
            crate::util::reply_note(ctx, msg, body, None).await?;
        }
        Ok(MentionResult::handled_with_reaction("💾"))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parse_command_basic() {
        use super::InfoModule;
        assert_eq!(InfoModule::parse_command("info"), Some("summary"));
        assert_eq!(InfoModule::parse_command("/info full"), Some("full"));
        assert_eq!(InfoModule::parse_command("info modules"), Some("modules"));
        assert_eq!(InfoModule::parse_command("information"), None);
        assert_eq!(InfoModule::parse_command("info@example.com"), None);
        assert_eq!(InfoModule::parse_command("hello"), None);
    }

    #[test]
    fn memory_format() {
        use super::InfoModule;
        assert_eq!(InfoModule::format_memory(0), "0 B");
        assert_eq!(InfoModule::format_memory(1024), "1 KB");
        assert_eq!(InfoModule::format_memory(1536), "1.5 KB");
    }
}
