//! MFM: ビルダ + 構文検出の最小パーサ。設計書 §5.2。
//! 完全な MFM AST は scope 外。

mod builder;
mod detect;

pub use builder::*;
pub use detect::contains_mfm_syntax;
