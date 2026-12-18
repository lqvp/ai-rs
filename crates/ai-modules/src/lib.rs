//! ai-modules: モジュール群。設計書付録 A の Phase 順で移植していく。

pub mod core;
pub mod dice;
pub mod fortune;
pub mod ping;
pub mod timer;
pub mod util;
pub mod vocabulary;

use ai_core::Module;
use std::sync::Arc;

/// 搭載モジュールの一覧。登録順 = 反応優先度かつ初期化順 (TS 版 registry.ts 互換)。
pub fn create_modules() -> Vec<Arc<dyn Module>> {
    // TS 版の配列順を維持しながら移植する。未移植分はコメントで位置を示す:
    // core, aichat, misskey-actions, reminder, reaction-config, talk,
    // check-custom-emojis, emoji, emoji-react, fortune, guessing-game,
    // kazutori, reversi, timer, dice, ping, welcome, server, follow,
    // birthday, valentine, keyword, maze, chart, sleep-report, noting,
    // poll, earthquake_warning, kiatsu, weather, time-signal, info, update-checker
    vec![
        core::CoreModule::new(),
        fortune::FortuneModule::new(),
        timer::TimerModule::new(),
        dice::DiceModule::new(),
        ping::PingModule::new(),
    ]
}
