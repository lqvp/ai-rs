//! ai-core: Bot ランタイム。設計書 §3。

pub mod capability;
pub mod context;
pub mod friend;
pub mod media;
pub mod mentions;
pub mod module;
pub mod runtime;
pub mod serifs;
pub mod text;

pub use capability::{
    Capability, CapabilityExecutionContext, CapabilityRegistry, CapabilityResult, CapabilityRisk,
    CapabilityStatus,
};
pub use context::{ModuleContext, Runtime};
pub use friend::Friend;
pub use media::{MediaItem, MediaRef, MediaStore};
pub use module::{ContextResult, InstallOutcome, MentionResult, Message, Module};
pub use runtime::Bot;
pub use serifs::Serifs;
