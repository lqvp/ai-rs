//! Sentry / Rustrak エラー通知の初期化。
//!
//! 設定ロード後に呼ばれ、`SentrySection.enabled` が true かつ DSN が有効な
//! ときだけ `sentry::init` する。DSN が欠落・不正ならパニックせず警告文字列を
//! 返し、Sentry だけ無効化して起動を継続する。
//!
//! `sentry::integrations::tracing::ErrorLayer` は `tags.` 以外の tracing フィールドを
//! Sentry イベントの `Rust Tracing Fields` コンテキストへ載せて送信する。Misskey
//! `ApiError` の Display はレスポンス本文を含むため、そのまま送ると ERROR ログの
//! フィールド値が Rustrak へ漏れる。`before_send` で `Rust Tracing Fields` コンテキストを
//! 取り除き、メッセージ・タグ・`Rust Tracing Location` などの他コンテキストだけを送る。

use ai_config::{Config, SentrySection};
use std::sync::Arc;

/// Sentry の HTTP 送信を同梱 CA 証明書 (webpki-root-certs) で行う TransportFactory。
///
/// sentry 既定の reqwest transport は `reqwest::Client::builder()` をそのまま使うため
/// プラットフォームの証明書ストア (rustls-platform-verifier) を参照する。
/// distroless イメージには CA 証明書が無く TLS 検証が全滅するため、
/// ai-misskey の `bundled_roots_client_builder()` で作ったクライアントを渡す。
struct BundledRootsTransportFactory;

impl sentry::TransportFactory for BundledRootsTransportFactory {
    fn create_transport_with_options(
        &self,
        options: sentry::TransportOptions,
    ) -> Arc<dyn sentry::Transport> {
        let client = ai_misskey::bundled_roots_client_builder()
            .build()
            .expect("failed to build bundled-roots reqwest client for sentry transport");
        Arc::new(
            sentry::transports::ReqwestHttpTransportOptions::from(options)
                .with_client(client)
                .build(),
        )
    }
}

/// `sentry::init` が返すガードと、subscriber に ErrorLayer を重ねるかどうか、
/// 無効化した場合の警告メッセージ。
pub struct SentrySetup {
    /// `main` の間保持する。drop でキューをフラッシュして送信を停止する。
    pub guard: Option<sentry::ClientInitGuard>,
    /// true のとき `sentry::integrations::tracing::ErrorLayer` を重ねる。
    pub error_layer: bool,
    /// Sentry を無効化した理由 (設定ミス)。起動後に `tracing::warn!` で出す。
    pub warning: Option<String>,
}

/// `SentrySection` から `sentry::ClientOptions` を組み立てる。
/// 無効なら `Ok(None)`、設定不備は `Err(message)`。
pub fn client_options(section: &SentrySection) -> Result<Option<sentry::ClientOptions>, String> {
    if !section.enabled {
        return Ok(None);
    }
    let Some(dsn) = section.dsn.as_deref() else {
        return Err("sentry.enabled is true but sentry.dsn is missing".to_string());
    };
    let parsed: sentry::types::Dsn = dsn
        .parse()
        .map_err(|e| format!("sentry.dsn is invalid: {e}"))?;
    let mut options = sentry::ClientOptions::new();
    options.dsn = Some(parsed);
    if let Some(environment) = section.environment.as_deref() {
        options.environment = Some(environment.to_string().into());
    }
    options.release = Some(env!("CARGO_PKG_VERSION").into());
    options.transport = Some(Arc::new(BundledRootsTransportFactory));
    options.before_send = Some(Arc::new(|mut event: sentry::protocol::Event<'static>| {
        // 任意の tracing フィールド値 (Misskey ApiError の Display は
        // レスポンス本文を含む) を Rustrak へ送らない
        event.contexts.remove("Rust Tracing Fields");
        Some(event)
    }));
    Ok(Some(options))
}

/// 設定に基づいて Sentry を初期化する。呼び出し側は返り値の `guard` を
/// `main` の終わりまで保持する。
pub fn init_sentry(config: &Config) -> SentrySetup {
    let Some(section) = config.sentry.as_ref() else {
        return SentrySetup {
            guard: None,
            error_layer: false,
            warning: None,
        };
    };
    match client_options(section) {
        Ok(Some(options)) => SentrySetup {
            guard: Some(sentry::init(options)),
            error_layer: true,
            warning: None,
        },
        Ok(None) => SentrySetup {
            guard: None,
            error_layer: false,
            warning: None,
        },
        Err(message) => SentrySetup {
            guard: None,
            error_layer: false,
            warning: Some(message),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
[server]
host = "https://misskey.example.com"

[bot]
token = "test-token"
"#;

    fn section(enabled: bool, dsn: Option<&str>) -> SentrySection {
        SentrySection {
            enabled,
            dsn: dsn.map(ToString::to_string),
            environment: None,
        }
    }

    #[test]
    fn client_options_disabled_returns_none() {
        let opts = client_options(&section(false, Some("https://public@example.com/1")));
        assert!(opts.unwrap().is_none());
    }

    #[test]
    fn client_options_missing_or_invalid_dsn_is_error() {
        let missing = client_options(&section(true, None));
        assert_eq!(
            missing.err().as_deref(),
            Some("sentry.enabled is true but sentry.dsn is missing")
        );

        let invalid = client_options(&section(true, Some("not-a-dsn")));
        assert!(invalid.is_err());
    }

    #[test]
    fn client_options_valid_sets_dsn_environment_release() {
        let mut s = section(true, Some("https://public@example.com/1"));
        s.environment = Some("production".to_string());
        let opts = client_options(&s).unwrap().expect("some options");
        let dsn = opts.dsn.expect("dsn");
        assert_eq!(dsn.public_key(), "public");
        assert_eq!(dsn.host(), "example.com");
        assert_eq!(dsn.project_id().value(), "1");
        assert_eq!(opts.environment.as_deref(), Some("production"));
        assert_eq!(opts.release.as_deref(), Some(env!("CARGO_PKG_VERSION")));
        assert!(
            opts.transport.is_some(),
            "sentry transport must be the bundled-roots factory"
        );
    }

    #[test]
    fn before_send_scrubs_rust_tracing_fields_context() {
        let opts = client_options(&section(true, Some("https://public@example.com/1")))
            .unwrap()
            .expect("some options");
        let before_send = opts.before_send.as_ref().expect("before_send callback");

        let mut event = sentry::protocol::Event::default();
        event.contexts.insert(
            "Rust Tracing Fields".to_string(),
            sentry::protocol::Context::Other(std::collections::BTreeMap::new()),
        );
        event.contexts.insert(
            "Rust Tracing Location".to_string(),
            sentry::protocol::Context::Other(std::collections::BTreeMap::new()),
        );
        let event = before_send(event).expect("event is kept");

        assert!(
            !event.contexts.contains_key("Rust Tracing Fields"),
            "tracing field values must be scrubbed before sending"
        );
        assert!(event.contexts.contains_key("Rust Tracing Location"));
    }

    #[test]
    fn init_sentry_disabled_does_not_initialize() {
        let config =
            ai_config::load_str(&format!("{MINIMAL}\n[sentry]\nenabled = false\n")).expect("parse");
        let setup = init_sentry(&config);
        assert!(setup.guard.is_none());
        assert!(!setup.error_layer);
        assert!(setup.warning.is_none());
    }

    #[test]
    fn init_sentry_invalid_dsn_warns_without_panic() {
        let config = ai_config::load_str(&format!(
            "{MINIMAL}\n[sentry]\nenabled = true\ndsn = \"not-a-dsn\"\n"
        ))
        .expect("parse");
        let setup = init_sentry(&config);
        assert!(setup.guard.is_none());
        assert!(!setup.error_layer);
        assert!(setup.warning.is_some());
    }
}
