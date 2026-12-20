//! ai-render: 純 Rust 描画基盤。設計書 §8.1。
//! tiny-skia による raster + PNG エンコード。テキストは必要になった
//! モジュール (chart/kiatsu) で cosmic-text を追加する。

pub mod canvas;
pub mod intensity;
pub mod japan_map;
pub mod text;
pub mod uheprng;

pub use canvas::Canvas;
pub use tiny_skia::LineCap;
pub use uheprng::UhePrng;
