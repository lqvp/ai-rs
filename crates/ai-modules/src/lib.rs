//! ai-modules: モジュール群。設計書付録 A の Phase 順で移植していく。

pub mod core;
pub mod ping;

use ai_core::Module;
use std::sync::Arc;

/// 搭載モジュールの一覧。登録順 = 反応優先度かつ初期化順 (TS 版 registry.ts 互換)。
/// Phase 0 は core / ping のみ。
pub fn create_modules() -> Vec<Arc<dyn Module>> {
    vec![core::CoreModule::new(), ping::PingModule::new()]
}
