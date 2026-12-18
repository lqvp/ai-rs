//! ai-misskey: 内製 Misskey クライアント (API + Streaming + MFM)。設計書 §5。

pub mod api;
pub mod mfm;
pub mod streaming;
pub mod types;

pub use api::{ApiClient, ApiError};
pub use streaming::{ChannelEvent, StreamEvent, StreamingClient};
pub use types::*;
