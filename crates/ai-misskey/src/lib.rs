//! ai-misskey: 内製 Misskey クライアント (API + Streaming + MFM)。設計書 §5。

pub mod api;
pub mod mfm;
pub mod streaming;
pub mod types;

pub use api::{ApiClient, ApiError};
pub use streaming::{ChannelEvent, StreamEvent, StreamingClient};
pub use types::*;

/// 同梱 CA 証明書 (webpki-root-certs) のみで検証する ClientBuilder。
/// reqwest 0.13 はデフォルトでシステム証明書ストア (rustls-platform-verifier)
/// を参照するが、distroless イメージには CA 証明書が存在しないため
/// 実行時に TLS 検証が全滅する。全クライアントはこの builder から作ること。
pub fn bundled_roots_client_builder() -> reqwest::ClientBuilder {
    let certs: Vec<reqwest::Certificate> = webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter_map(|c| reqwest::Certificate::from_der(c.as_ref()).ok())
        .collect();
    reqwest::Client::builder().tls_certs_only(certs)
}
