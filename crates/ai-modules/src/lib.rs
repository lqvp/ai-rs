//! ai-modules: モジュール群。設計書付録 A の Phase 順で移植していく。

pub mod aichat;
pub mod birthday;
pub mod capabilities;
pub mod chart;
pub mod check_custom_emojis;
pub mod core;
pub mod dice;
pub mod earthquake_warning;
pub mod emoji;
pub mod emoji_react;
pub mod follow;
pub mod fortune;
pub mod guessing_game;
pub mod info;
pub mod kazutori;
pub mod keyword;
pub mod kiatsu;
pub mod maze;
pub mod misskey_action_capabilities;
pub mod misskey_actions;
pub mod noting;
pub mod ping;
pub mod poll;
pub mod reaction_config;
pub mod reminder;
pub mod reversi;
pub mod server;
pub mod sleep_report;
pub mod talk;
pub mod time_signal;
pub mod timer;
pub mod update_checker;
pub mod util;
pub mod valentine;
pub mod vocabulary;
pub mod weather;
pub mod welcome;

use ai_core::Module;
use std::sync::Arc;

/// 搭載モジュールの一覧。登録順 = 反応優先度かつ初期化順 (TS 版 registry.ts 互換)。
pub fn create_modules() -> Vec<Arc<dyn Module>> {
    // TS 版の配列順を維持しながら移植する:
    // core, aichat, misskey-actions, reminder, reaction-config, talk,
    // check-custom-emojis, emoji, emoji-react, fortune, guessing-game,
    // kazutori, reversi, timer, dice, ping, welcome, server, follow,
    // birthday, valentine, keyword, maze, chart, sleep-report, noting,
    // poll, earthquake_warning, kiatsu, weather, time-signal, info, update-checker
    vec![
        core::CoreModule::new(),
        aichat::module::AichatModule::new(),
        misskey_actions::MisskeyActionsModule::new(),
        reminder::ReminderModule::new(),
        reaction_config::ReactionConfigModule::new(),
        talk::TalkModule::new(),
        check_custom_emojis::CheckCustomEmojisModule::new(),
        emoji::EmojiModule::new(),
        emoji_react::EmojiReactModule::new(),
        fortune::FortuneModule::new(),
        guessing_game::GuessingGameModule::new(),
        kazutori::KazutoriModule::new(),
        reversi::ReversiModule::new(),
        // reversi は未マージ — マージ後にここへ挿入する
        timer::TimerModule::new(),
        dice::DiceModule::new(),
        ping::PingModule::new(),
        welcome::WelcomeModule::new(),
        server::ServerModule::new(),
        follow::FollowModule::new(),
        birthday::BirthdayModule::new(),
        valentine::ValentineModule::new(),
        keyword::KeywordModule::new(),
        maze::MazeModule::new(),
        chart::ChartModule::new(),
        sleep_report::SleepReportModule::new(),
        noting::NotingModule::new(),
        poll::PollModule::new(),
        // earthquake_warning は未マージ — マージ後にここへ挿入する
        earthquake_warning::EarthquakeWarningModule::new(),
        kiatsu::KiatsuModule::new(),
        // earthquake_warning/kiatsu は未マージ — マージ後にここへ挿入する
        weather::WeatherModule::new(),
        time_signal::TimeSignalModule::new(),
        info::InfoModule::new(),
        update_checker::UpdateCheckerModule::new(),
    ]
}
