//! ai-config: TOML 設定の厳格スキーマ + 値参照解決。
//!
//! 段階的厳格化 (設計書 §6): トップレベルのセクション名は `deny_unknown_fields` で
//! 厳格に検証し、未移植モジュールのセクション内部は一時的に `toml::Value` で受ける。
//! これにより現行の本番 config.toml をそのまま読み込める。

mod value_ref;

pub use value_ref::resolve_value_references;

use secrecy::SecretString;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("failed to parse config: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("value reference error: {0}")]
    ValueReference(String),
}

/// 設定ファイルのパス解決。`AI_CONFIG` 環境変数を優先 (現行 TS 版互換)。
pub fn config_path() -> PathBuf {
    std::env::var("AI_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("./config.toml"))
}

pub fn load() -> Result<Config, ConfigError> {
    load_from(&config_path())
}

pub fn load_from(path: &Path) -> Result<Config, ConfigError> {
    let raw = std::fs::read_to_string(path).map_err(|e| ConfigError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    load_str(&raw)
}

pub fn load_str(raw: &str) -> Result<Config, ConfigError> {
    // デシリアライズ前のツリー段階で参照を解決する。
    // こうしないと未厳格化セクション (toml::Value) 内の参照が残ってしまう。
    let mut tree: toml::Value = toml::from_str(raw)?;
    value_ref::resolve_value_tree(&mut tree).map_err(ConfigError::ValueReference)?;
    let mut config: Config = tree
        .try_into()
        .map_err(|e: toml::de::Error| ConfigError::Parse(e))?;
    resolve_value_references(&mut config).map_err(ConfigError::ValueReference)?;
    Ok(config)
}

/// トップレベルスキーマ。セクション名は厳格、中身は移植済みのものだけ厳格。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Config {
    pub server: ServerConfig,
    pub bot: BotConfig,
    #[serde(default)]
    pub posting: PostingConfig,
    #[serde(default)]
    pub follow: FollowConfig,
    #[serde(default)]
    pub features: FeaturesConfig,
    /// LLM 設定。Phase 0 では未使用だが構造だけ定義 (aichat で利用予定)。
    #[serde(default)]
    pub llm: Option<toml::Value>,
    /// aichat セクション。未移植のため中身は検証しない (Phase 7 で厳格化)。
    #[serde(default)]
    pub aichat: Option<toml::Value>,
    #[serde(default)]
    pub weather: Option<toml::Value>,
    #[serde(default)]
    pub mecab: Option<toml::Value>,
    #[serde(default, rename = "earthquakeWarning")]
    pub earthquake_warning: Option<toml::Value>,
    #[serde(default)]
    pub kiatsu: Option<toml::Value>,
    #[serde(default)]
    pub sentry: Option<toml::Value>,
    #[serde(default)]
    pub update_checker: UpdateCheckerConfig,
    /// info セクション。未移植のため中身は検証しない。
    #[serde(default)]
    pub info: Option<toml::Value>,
}

/// update-checker モジュールの設定 (TS 版 schema.ts 相当)。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct UpdateCheckerConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    /// TS 版は正の数全般 (小数含む) を許可するため f64。
    /// 実行時に秒へ変換して丸める。
    pub interval_minutes: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ServerConfig {
    /// 例: "https://misskey.example.com"
    pub host: String,
    #[serde(default)]
    pub name: Option<String>,
}

impl ServerConfig {
    /// `https://host/api`
    pub fn api_url(&self) -> String {
        format!("{}/api", self.host.trim_end_matches('/'))
    }

    /// `wss://host` (http→ws, https→wss)
    pub fn ws_url(&self) -> String {
        let host = self.host.trim_end_matches('/');
        if let Some(rest) = host.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = host.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            format!("wss://{host}")
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct BotConfig {
    pub token: SecretString,
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub master: Option<String>,
    #[serde(default)]
    pub master_user_id: Option<String>,
    #[serde(default = "default_memory_dir")]
    pub memory_dir: String,
    #[serde(default)]
    pub user_agent: Option<UserAgentConfig>,
}

fn default_memory_dir() -> String {
    "data".to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct UserAgentConfig {
    #[serde(default)]
    pub http: Option<String>,
    #[serde(default)]
    pub websocket: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PostingConfig {
    #[serde(default)]
    pub force_non_public: bool,
    #[serde(default)]
    pub default_visibility: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct FollowConfig {
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub exclude_instances: Vec<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct FeaturesConfig {
    /// TS 版は `=== false` のときだけ無効化される (未定義なら有効) ため default true。
    #[serde(default = "default_true")]
    pub noting: bool,
    #[serde(default)]
    pub keyword: bool,
    #[serde(default)]
    pub chart: bool,
    #[serde(default)]
    pub reversi: bool,
    /// TS 版は `=== false` のときだけ無効化される (未定義なら有効) ため default true。
    #[serde(default = "default_true")]
    pub time_signal: bool,
    #[serde(default)]
    pub server_monitoring: bool,
    #[serde(default)]
    pub check_emojis: bool,
    #[serde(default)]
    pub check_emojis_at_once: bool,
    #[serde(default)]
    pub maze: bool,
    #[serde(default)]
    pub poll: bool,
}

/// セクションごと省略された場合の既定値。各フィールドの serde default と
/// 一致させる必要がある (derive だと bool が全部 false になり、
/// `=== false` 型の TS 仕様と逆転する)。
impl Default for FeaturesConfig {
    fn default() -> Self {
        Self {
            // serde 側の default_true (TS `=== false` 型の無効化条件) と一致させる
            noting: true,
            keyword: false,
            chart: false,
            reversi: false,
            time_signal: true,
            server_monitoring: false,
            check_emojis: false,
            check_emojis_at_once: false,
            maze: false,
            poll: false,
        }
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

    #[test]
    fn parses_minimal_config() {
        let config = load_str(MINIMAL).unwrap();
        assert_eq!(config.server.host, "https://misskey.example.com");
        assert_eq!(config.bot.memory_dir, "data");
    }

    #[test]
    fn rejects_unknown_top_level_key() {
        let bad = format!("{MINIMAL}\n[unknownsection]\nfoo = 1\n");
        assert!(load_str(&bad).is_err());
    }

    #[test]
    fn accepts_unported_module_sections_as_value() {
        let with_aichat = format!("{MINIMAL}\n[aichat]\nenabled = true\nanything Goes = false\n");
        // TOML keys with spaces need quoting; fix the sample
        let with_aichat = with_aichat.replace("anything Goes", "\"anything Goes\"");
        let config = load_str(&with_aichat).unwrap();
        assert!(config.aichat.is_some());
    }

    #[test]
    fn example_config_file_parses() {
        // CI で「サンプルがスキーマに通る」ことを担保 (設計書 §6)
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../example.config.toml"
        ))
        .expect("example.config.toml should exist");
        let config = load_str(&raw).expect("example.config.toml must parse");
        assert_eq!(config.bot.memory_dir, "data");
        assert!(config.posting.force_non_public);
        assert!(config.features.time_signal);
    }

    #[test]
    fn ws_url_conversion() {
        let config = load_str(MINIMAL).unwrap();
        assert_eq!(config.server.ws_url(), "wss://misskey.example.com");
        assert_eq!(config.server.api_url(), "https://misskey.example.com/api");
    }

    #[test]
    fn http_host_converts_to_ws() {
        let raw = MINIMAL.replace("https://", "http://");
        let config = load_str(&raw).unwrap();
        assert_eq!(config.server.ws_url(), "ws://misskey.example.com");
    }
}
