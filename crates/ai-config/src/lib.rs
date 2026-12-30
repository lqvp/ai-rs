//! ai-config: TOML 設定の厳格スキーマ + 値参照解決。
//!
//! すべての設定構造体は `deny_unknown_fields` で厳格に検証する。
//! 未知キーや削除済みキーは起動時のパースでエラーになる。

mod value_ref;

pub use value_ref::resolve_value_references;

use secrecy::SecretString;
use serde::Deserialize;
use std::collections::BTreeMap;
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
    std::env::var("AI_CONFIG").map_or_else(|_| PathBuf::from("./config.toml"), PathBuf::from)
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
    // これで型付きフィールドへ参照文字列が渡るのを防ぐ (解決後に型付きデシリアライズする)。
    let mut tree: toml::Value = toml::from_str(raw)?;
    value_ref::resolve_value_tree(&mut tree).map_err(ConfigError::ValueReference)?;
    let mut config: Config = tree
        .try_into()
        .map_err(|e: toml::de::Error| ConfigError::Parse(e))?;
    resolve_value_references(&mut config).map_err(ConfigError::ValueReference)?;
    Ok(config)
}

/// トップレベルスキーマ。セクション名・セクション内キーともに厳格。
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
    /// LLM 設定。aichat の OpenAI 互換プロバイダ接続に使う。
    #[serde(default)]
    pub llm: Option<LlmSection>,
    /// aichat セクション。すべてのキーを型付けする。
    #[serde(default)]
    pub aichat: Option<AichatSection>,
    #[serde(default)]
    pub weather: Option<WeatherSection>,
    #[serde(default)]
    pub mecab: Option<MecabSection>,
    #[serde(default, rename = "earthquakeWarning")]
    pub earthquake_warning: Option<EarthquakeWarningSection>,
    #[serde(default)]
    pub kiatsu: Option<KiatsuSection>,
    #[serde(default)]
    pub sentry: Option<SentrySection>,
    #[serde(default)]
    pub update_checker: UpdateCheckerConfig,
}

impl Config {
    /// aichat サブセクションへの簡易アクセサ群。
    /// `config.aichat.as_ref().and_then(|s| s.wander.as_ref())` の3段連鎖を
    /// `config.aichat_wander()` の1段に短絡する (デフォルト適用は読み出し側のまま)。
    pub fn aichat_wander(&self) -> Option<&AichatWander> {
        self.aichat.as_ref()?.wander.as_ref()
    }
    pub fn aichat_memory(&self) -> Option<&AichatMemory> {
        self.aichat.as_ref()?.memory.as_ref()
    }
    pub fn aichat_affinity(&self) -> Option<&AichatAffinity> {
        self.aichat.as_ref()?.affinity.as_ref()
    }
    pub fn aichat_orchestrator(&self) -> Option<&AichatOrchestrator> {
        self.aichat.as_ref()?.orchestrator.as_ref()
    }
    pub fn aichat_guardrails(&self) -> Option<&AichatGuardrails> {
        self.aichat.as_ref()?.guardrails.as_ref()
    }
    pub fn aichat_turn_coalesce(&self) -> Option<&AichatTurnCoalesce> {
        self.aichat.as_ref()?.turn_coalesce.as_ref()
    }
    pub fn aichat_emojis(&self) -> Option<&AichatEmojis> {
        self.aichat.as_ref()?.emojis.as_ref()
    }
    pub fn aichat_auto_note(&self) -> Option<&AichatAutoNote> {
        self.aichat.as_ref()?.auto_note.as_ref()
    }
    pub fn aichat_event_follow_up(&self) -> Option<&AichatEventFollowUp> {
        self.aichat.as_ref()?.event_follow_up.as_ref()
    }
    pub fn aichat_audit(&self) -> Option<&AichatAudit> {
        self.aichat.as_ref()?.audit.as_ref()
    }
    pub fn aichat_chat(&self) -> Option<&AichatChat> {
        self.aichat.as_ref()?.chat.as_ref()
    }
    pub fn aichat_reaction_follow_up(&self) -> Option<&AichatReactionFollowUp> {
        self.aichat.as_ref()?.reaction_follow_up.as_ref()
    }
    pub fn aichat_social(&self) -> Option<&AichatSocial> {
        self.aichat.as_ref()?.social.as_ref()
    }
    pub fn aichat_self_improvement(&self) -> Option<&AichatSelfImprovement> {
        self.aichat.as_ref()?.self_improvement.as_ref()
    }
    pub fn aichat_subagent(&self) -> Option<&AichatSubagent> {
        self.aichat.as_ref()?.subagent.as_ref()
    }
    pub fn aichat_tools(&self) -> Option<&AichatTools> {
        self.aichat.as_ref()?.tools.as_ref()
    }
    pub fn aichat_conversation(&self) -> Option<&AichatConversation> {
        self.aichat.as_ref()?.conversation.as_ref()
    }
    pub fn aichat_random_talk(&self) -> Option<&AichatRandomTalk> {
        self.aichat.as_ref()?.random_talk.as_ref()
    }
    pub fn aichat_presence_reaction(&self) -> Option<&AichatPresenceReaction> {
        self.aichat.as_ref()?.presence_reaction.as_ref()
    }
    pub fn aichat_llm_guard(&self) -> Option<&AichatLlmGuard> {
        self.aichat.as_ref()?.llm_guard.as_ref()
    }
    pub fn llm_openai(&self) -> Option<&LlmOpenaiSection> {
        self.llm.as_ref()?.openai.as_ref()
    }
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
    /// 例: `"https://misskey.example.com"`
    pub host: String,
    /// API/WebSocket の接続先を内部 URL に差し替える (空なら `host` を使う)。
    /// bot と Misskey が同じホストなら `http://host.docker.internal:3123` のように指定する。
    #[serde(default)]
    pub internal_host: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

impl ServerConfig {
    /// `https://host/api`
    pub fn api_url(&self) -> String {
        format!("{}/api", self.base_url())
    }

    /// `wss://host` (http→ws, https→wss)
    pub fn ws_url(&self) -> String {
        let host = self.base_url();
        if let Some(rest) = host.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = host.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            format!("wss://{host}")
        }
    }

    /// API 接続の基底 URL (`internalHost` が空なら `host`)
    pub fn base_url(&self) -> &str {
        self.internal_host
            .as_deref()
            .filter(|host| !host.trim().is_empty())
            .unwrap_or(&self.host)
            .trim_end_matches('/')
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

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LlmSection {
    pub openai: Option<LlmOpenaiSection>,
    pub exa: Option<ExaSection>,
    pub kagi: Option<KagiSection>,
}

/// Exa 検索/本文取得の設定 (TS config.integrations.exa parity)。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ExaSection {
    pub enabled: Option<bool>,
    pub api_key: Option<String>,
    pub search: Option<ExaSearchSection>,
    pub read: Option<ExaReadSection>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ExaSearchSection {
    pub enabled: Option<bool>,
    pub max_results: Option<usize>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ExaReadSection {
    pub enabled: Option<bool>,
    pub max_characters: Option<usize>,
}

/// Kagi 検索/本文取得/FastGPT/Summarizer の設定 (TS config.integrations.kagi parity)。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct KagiSection {
    pub enabled: Option<bool>,
    pub api_key: Option<String>,
    pub search: Option<KagiSearchSection>,
    pub read: Option<KagiReadSection>,
    pub fastgpt: Option<KagiFastGptSection>,
    pub summarizer: Option<KagiSummarizerSection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KagiSearchWorkflow {
    Search,
    Images,
    Videos,
    News,
    Podcasts,
}

impl KagiSearchWorkflow {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Images => "images",
            Self::Videos => "videos",
            Self::News => "news",
            Self::Podcasts => "podcasts",
        }
    }
}

/// kagi.search のタイムアウト範囲 (TS の 0.5–4s のうち整数秒のみ受け付ける)。
const KAGI_SEARCH_TIMEOUT_RANGE: std::ops::RangeInclusive<u64> = 1..=4;
/// kagi.read のタイムアウト範囲 (TS の 0.5–10s のうち整数秒のみ受け付ける)。
const KAGI_READ_TIMEOUT_RANGE: std::ops::RangeInclusive<u64> = 1..=10;

fn de_kagi_search_timeout<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    de_opt_timeout_in_range(
        deserializer,
        KAGI_SEARCH_TIMEOUT_RANGE,
        "kagi.search.timeoutSeconds",
    )
}

fn de_kagi_search_extract_timeout<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    de_opt_timeout_in_range(
        deserializer,
        KAGI_SEARCH_TIMEOUT_RANGE,
        "kagi.search.extractTimeoutSeconds",
    )
}

fn de_kagi_read_timeout<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    de_opt_timeout_in_range(
        deserializer,
        KAGI_READ_TIMEOUT_RANGE,
        "kagi.read.timeoutSeconds",
    )
}

fn de_opt_timeout_in_range<'de, D>(
    deserializer: D,
    range: std::ops::RangeInclusive<u64>,
    field: &str,
) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;
    let Some(value) = Option::<u64>::deserialize(deserializer)? else {
        return Ok(None);
    };
    if range.contains(&value) {
        Ok(Some(value))
    } else {
        Err(D::Error::custom(format!(
            "{field} must be an integer between {} and {}, got {value}",
            range.start(),
            range.end()
        )))
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct KagiSearchSection {
    pub enabled: Option<bool>,
    pub max_results: Option<usize>,
    pub workflow: Option<KagiSearchWorkflow>,
    #[serde(default, deserialize_with = "de_kagi_search_timeout")]
    pub timeout_seconds: Option<u64>,
    pub extract_count: Option<usize>,
    #[serde(default, deserialize_with = "de_kagi_search_extract_timeout")]
    pub extract_timeout_seconds: Option<u64>,
    pub extract_max_characters: Option<usize>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct KagiReadSection {
    pub enabled: Option<bool>,
    pub max_characters: Option<usize>,
    pub max_total_characters: Option<usize>,
    #[serde(default, deserialize_with = "de_kagi_read_timeout")]
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct KagiFastGptSection {
    pub enabled: Option<bool>,
    pub cache: Option<bool>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct KagiSummarizerSection {
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LlmOpenaiSection {
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub temperature: Option<f64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_tokens: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub timeout_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatSection {
    pub enabled: Option<bool>,
    pub following_only: Option<bool>,
    pub playbook_path: Option<String>,
    /// PLAYBOOK の文字数上限 (未設定・0 は ai-modules 側のデフォルト)。
    pub playbook_max_chars: Option<usize>,
    pub orchestrator: Option<AichatOrchestrator>,
    pub wander: Option<AichatWander>,
    pub memory: Option<AichatMemory>,
    pub affinity: Option<AichatAffinity>,
    pub presence_reaction: Option<AichatPresenceReaction>,
    pub llm_guard: Option<AichatLlmGuard>,
    pub turn_coalesce: Option<AichatTurnCoalesce>,
    pub emojis: Option<AichatEmojis>,
    pub auto_note: Option<AichatAutoNote>,
    pub event_follow_up: Option<AichatEventFollowUp>,
    pub audit: Option<AichatAudit>,
    pub chat: Option<AichatChat>,
    pub guardrails: Option<AichatGuardrails>,
    pub reaction_follow_up: Option<AichatReactionFollowUp>,
    pub social: Option<AichatSocial>,
    pub self_improvement: Option<AichatSelfImprovement>,
    pub subagent: Option<AichatSubagent>,
    pub tools: Option<AichatTools>,
    pub conversation: Option<AichatConversation>,
    pub respond_to_all_mentions: Option<bool>,
    pub random_talk: Option<AichatRandomTalk>,
}

/// 自律的な振り返り (growth journal) の設定。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatSelfImprovement {
    pub enabled: Option<bool>,
    pub interval_hours: Option<u64>,
    pub max_recent_sessions: Option<usize>,
    pub max_recent_memories: Option<usize>,
    pub output_path: Option<String>,
    pub requests_path: Option<String>,
    pub inject_to_prompt: Option<bool>,
}

/// バックグラウンドのサブエージェント実行の設定。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatSubagent {
    pub enabled: Option<bool>,
    pub max_concurrent: Option<usize>,
    pub timeout_seconds: Option<u64>,
    pub max_rounds: Option<usize>,
}

/// オーケストレーターモード (TS capabilities/mode.ts parity)。
/// assist/hybrid = 既存モジュール応答を残しつつLLMツールを補助利用、
/// full = 対象モジュールのmention応答をLLMへ完全集約。
/// TS 版が "hybrid"、初期の Rust 版が "assist" と呼んだため両方を受け付ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrchestratorMode {
    #[serde(alias = "hybrid")]
    Assist,
    Full,
}

/// wander の参照タイムライン種別 (TS TIMELINE_KINDS parity)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WanderTimeline {
    Home,
    Local,
    Hybrid,
    Global,
}

impl WanderTimeline {
    /// Misskey API エンドポイント suffix。
    pub fn endpoint(self) -> &'static str {
        match self {
            Self::Home => "notes/timeline",
            Self::Local => "notes/local-timeline",
            Self::Hybrid => "notes/hybrid-timeline",
            Self::Global => "notes/global-timeline",
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Local => "local",
            Self::Hybrid => "hybrid",
            Self::Global => "global",
        }
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatOrchestrator {
    pub enabled: Option<bool>,
    pub mode: Option<OrchestratorMode>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_actions_per_turn: Option<i64>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatWander {
    pub enabled: Option<bool>,
    pub enable_posts: Option<bool>,
    /// リノート/引用を自律行動に含めるか (拡散を伴うため既定は無効)
    pub enable_renotes: Option<bool>,
    /// フォローを自律行動に含めるか (既定は無効)
    pub enable_follows: Option<bool>,
    pub append_hashtag: Option<bool>,
    pub timeline: Option<WanderTimeline>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub post_cooldown_minutes: Option<i64>,
    #[serde(default)]
    pub post_probability: Option<f64>,
    #[serde(default)]
    pub allow_poll: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_polls_per_day: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub min_affinity: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub notes_limit: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_note_age_minutes: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub reaction_max_age_minutes: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub reply_max_age_minutes: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_reactions_per_run: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub min_runs_per_hour: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_runs_per_hour: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub min_gap_minutes: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub active_hours_start: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub active_hours_end: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub user_reaction_cooldown_minutes: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub user_reply_cooldown_minutes: Option<i64>,
    /// リアクションする前に「読む時間」ぶん待つか
    pub humanize_reactions: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub min_reaction_delay_seconds: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_reaction_delay_seconds: Option<i64>,
}

impl AichatWander {
    pub fn renotes_enabled(&self) -> bool {
        self.enable_renotes.unwrap_or(false)
    }
    pub fn follows_enabled(&self) -> bool {
        self.enable_follows.unwrap_or(false)
    }
    pub fn humanize_reactions_enabled(&self) -> bool {
        self.humanize_reactions.unwrap_or(true)
    }
    pub fn min_reaction_delay_seconds_or_default(&self) -> i64 {
        self.min_reaction_delay_seconds.unwrap_or(2)
    }
    pub fn max_reaction_delay_seconds_or_default(&self) -> i64 {
        self.max_reaction_delay_seconds.unwrap_or(20)
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatMemory {
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_injected_user_entries: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_injected_observations: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub observation_retention_days: Option<i64>,
    pub read_enabled: Option<bool>,
    pub write_enabled: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub extraction_min_user_turns: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub extraction_turn_interval: Option<i64>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatAffinity {
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub decay_interval_days: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub decay_idle_days: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub ignore_threshold: Option<i64>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatPresenceReaction {
    pub enabled: Option<bool>,
    pub thinking_emoji: Option<String>,
    pub searching_emoji: Option<String>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub delay_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatLlmGuard {
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_calls_per_day: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_calls_per_user_per_day: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_consecutive_errors: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub error_backoff_minutes: Option<i64>,
}

impl AichatLlmGuard {
    /// 未設定時は 1 ユーザーあたり 200 回/日。
    pub fn max_calls_per_user_per_day(&self) -> i64 {
        self.max_calls_per_user_per_day.unwrap_or(200)
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatTurnCoalesce {
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub window_ms: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_wait_ms: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_abort_retries: Option<i64>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatEmojis {
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub cache_ttl_hours: Option<i64>,
    pub nsfw_categories: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatAutoNote {
    pub enabled: Option<bool>,
    pub prompt: Option<String>,
    pub disable_night_posting: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub interval_minutes: Option<i64>,
    pub probability: Option<f64>,
    pub night_hours: Option<AichatNightHours>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatNightHours {
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub start: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub end: Option<i64>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatEventFollowUp {
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub user_cooldown_hours: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub min_age_hours: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_age_days: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_per_day: Option<i64>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatAudit {
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatChat {
    pub web_search: Option<bool>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatGuardrails {
    pub dry_run: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub circuit_breaker_trip_count: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub circuit_breaker_cooldown_minutes: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_autonomous_actions_per_hour: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_autonomous_actions_per_day: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_autonomous_per_user_per_day: Option<i64>,
    /// 機能別フラグ。既知の自律機能名を型付きで受け付ける。
    pub features: Option<AichatGuardrailFeatures>,
}

/// guardrails.features の機能別フラグ (14 機能)。
/// 未知キーは `deny_unknown_fields` で拒否し、typo を起動時に検出する。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatGuardrailFeatures {
    pub wander_reply: Option<bool>,
    pub wander_post: Option<bool>,
    pub wander_reaction: Option<bool>,
    pub wander_poll: Option<bool>,
    pub wander_renote: Option<bool>,
    pub wander_follow: Option<bool>,
    pub reaction_follow_up: Option<bool>,
    pub coalesce_interrupt: Option<bool>,
    pub presence_reaction: Option<bool>,
    pub event_follow_up: Option<bool>,
    pub renote_ack: Option<bool>,
    pub follow_back: Option<bool>,
    pub auto_note: Option<bool>,
    pub keyword_composition: Option<bool>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatReactionFollowUp {
    pub enabled: Option<bool>,
    /// true なら「返事を期待する投稿」へのリアクションだけ追いリプを検討する。
    /// リアクションは原則として会話の終端として扱う。
    pub invited_only: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub note_max_age_minutes: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub user_cooldown_minutes: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub delay_seconds: Option<i64>,
    pub probability: Option<f64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub min_affinity: Option<i64>,
}

impl AichatReactionFollowUp {
    pub fn invited_only_enabled(&self) -> bool {
        self.invited_only.unwrap_or(true)
    }
}

/// 受信側の社会的行動 (リノート/引用への反応、フォローバック)。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatSocial {
    /// リノート/引用通知への絵文字リアクション (既定 true)
    pub renote_ack: Option<bool>,
    /// フォロー通知へのフォローバック (既定 false)
    pub follow_back: Option<bool>,
}

impl AichatSocial {
    pub fn renote_ack_enabled(&self) -> bool {
        self.renote_ack.unwrap_or(true)
    }
    pub fn follow_back_enabled(&self) -> bool {
        self.follow_back.unwrap_or(false)
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatTools {
    pub misskey: Option<AichatToolsMisskey>,
    /// MCP サーバー設定。サーバー名をキーとする型付きマップ。
    pub mcp_servers: Option<BTreeMap<String, McpServerConfig>>,
    /// 1ターン内のツール実行ラウンド上限。0 は無制限、未設定は既定 5。
    pub max_rounds: Option<usize>,
}

/// MCP サーバー 1 台の接続設定 (TS mcpServers parity)。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(rename = "type", default)]
    pub transport_type: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(rename = "allowTools", default)]
    pub allow_tools: Option<Vec<String>>,
    #[serde(rename = "denyTools", default)]
    pub deny_tools: Option<Vec<String>>,
    #[serde(rename = "allowNonMaster", default)]
    pub allow_non_master: Option<bool>,
    #[serde(rename = "allowInThirdPartyContext", default)]
    pub allow_in_third_party_context: Option<bool>,
    #[serde(rename = "timeoutMs", default)]
    pub timeout_ms: Option<u64>,
    #[serde(rename = "maxCallsPerTurn", default)]
    pub max_calls_per_turn: Option<usize>,
    #[serde(rename = "maxToolsPerServer", default)]
    pub max_tools_per_server: Option<usize>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatConversation {
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub auto_downgrade_visibility_after_turns: Option<i64>,
    pub enable_horizon_guidance: Option<bool>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatRandomTalk {
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AichatToolsMisskey {
    pub enabled: Option<bool>,
    pub allow_reaction: Option<bool>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WeatherSection {
    pub place: Option<String>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub post_hour: Option<i64>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct MecabSection {
    pub dictionary_path: Option<String>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct KiatsuSection {
    pub enabled: Option<bool>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub location_name: Option<String>,
    pub alert_threshold_hpa: Option<f64>,
    pub hysteresis_hpa: Option<f64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub error_cooldown_ms: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_error_retries: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_posts_per_day: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub request_timeout_ms: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub update_interval_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct EarthquakeWarningSection {
    pub enabled: Option<bool>,
    pub earthquake_info_enabled: Option<bool>,
    pub jma_xml_enabled: Option<bool>,
    pub wolfx_special_eq_enabled: Option<bool>,
    pub wolfx_tsunami_enabled: Option<bool>,
    pub min_magnitude_for_weak: Option<f64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub heartbeat_interval_ms: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub heartbeat_timeout_ms: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub jma_xml_poll_interval_ms: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_reconnect_delay: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub min_intensity_threshold: Option<i64>,
    /// 震源・震度情報マップ画像の生成・添付 (既定 true)
    pub image_enabled: Option<bool>,
    /// 計測値を home+localOnly の独立リプライとして投稿する (default true)
    #[serde(rename = "perfStatsEnabled", default)]
    pub perf_stats_enabled: Option<bool>,
    /// 強震モニタのリアルタイム震度を EEW 波到達予測マップに重ねる。
    /// ⚠️ 個人利用専用: NIED の利用条件で観測値の公開転載は禁じられている。
    /// 連合を切断した個人 bot でのみ有効化すること (default false)
    #[serde(default)]
    pub kyoshin_enabled: Option<bool>,
    /// 震度速報 (ScalePrompt) の投稿 (既定 true — renderer 拡張)
    pub scaleprompt_enabled: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub websocket_reconnect_delay: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub websocket_reconnect_max_attempts: Option<i64>,
    pub jma_xml_feed_url: Option<String>,
    pub wolfx_earthquake_info_snapshot_url: Option<String>,
    pub wolfx_web_socket_url: Option<String>,
    pub wolfx_earthquake_info_web_socket_url: Option<String>,
    pub wolfx_tsunami_web_socket_url: Option<String>,
    pub wolfx_special_eq_web_socket_url: Option<String>,
    pub p2p_web_socket_url: Option<String>,
    pub wolfx_special_eq_snapshot_url: Option<String>,
}

impl Config {
    pub fn weather_section(&self) -> Option<&WeatherSection> {
        self.weather.as_ref()
    }
    pub fn mecab_section(&self) -> Option<&MecabSection> {
        self.mecab.as_ref()
    }
    pub fn kiatsu_section(&self) -> Option<&KiatsuSection> {
        self.kiatsu.as_ref()
    }
    pub fn earthquake_warning_section(&self) -> Option<&EarthquakeWarningSection> {
        self.earthquake_warning.as_ref()
    }
}

/// Sentry / Rustrak エラー通知の設定。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SentrySection {
    #[serde(default)]
    pub enabled: bool,
    pub dsn: Option<String>,
    pub environment: Option<String>,
}

// ---- aichat/llm 型付きセクション (リファクタ: untyped toml::Value からの移行) ----
// 全フィールド Option — 読み出し側が TS parity のデフォルトを適用する。
// 未知キーは `deny_unknown_fields` で拒否する。

/// 整数値の浮動小数点表記 (例: `2048.0`) を許容する i64 デシリアライザ。
/// untyped 読み出し時代は float が黙って既定値化していたが、数値的に整数と
/// 等価な表記は受け入れ、真の型不一致 (文字列等) のみ fail-fast とする。
fn de_lenient_opt_i64<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;
    match Option::<toml::Value>::deserialize(deserializer)? {
        None => Ok(None),
        Some(toml::Value::Integer(i)) => Ok(Some(i)),
        Some(toml::Value::Float(f))
            if f.is_finite()
                && f.fract() == 0.0
                && f >= i64::MIN as f64
                && f <= i64::MAX as f64 =>
        {
            Ok(Some(f as i64))
        }
        Some(other) => Err(D::Error::custom(format!(
            "invalid type: expected integer, got {}",
            other.type_str()
        ))),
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
    fn rejects_unknown_aichat_key() {
        let raw = format!("{MINIMAL}\n[aichat]\nunknownFutureKey = 42\n");
        assert!(load_str(&raw).is_err());
    }

    #[test]
    fn rejects_removed_and_unknown_keys() {
        for snippet in [
            "[info]\nprecision = 2",
            "[mecab]\npath = \"/usr/bin/mecab\"",
            "[llm.openai]\nvisionModel = \"x\"",
            "[llm.openai]\njsonMode = \"json_object\"",
            "[llm.budget]\nenabled = true",
            "[aichat]\nallowNonMasterWebTools = true",
            "[aichat.chat]\nenabled = true",
            "[aichat.engagement]\nblockedUsers = []",
            "[aichat.wander]\ntimelines = [\"home\"]",
            "[aichat.wander]\nfollowingOnly = true",
            "[aichat.wander]\nreplyProbability = 0.5",
            "[aichat.wander.activeHours]\nstart = 6",
            "[aichat.conversation]\ncoalesceWindowMs = 3000",
            "[aichat.memory]\neventRetentionDays = 30",
            "[sentry]\ntracesSampleRate = 0.2",
            "[weather]\nunknownKey = 1",
            "[earthquakeWarning]\nunknownKey = 1",
            "[kiatsu]\nunknownKey = 1",
        ] {
            let raw = format!("{MINIMAL}\n{snippet}\n");
            let err = load_str(&raw).expect_err(&format!("expected rejection: {snippet}"));
            assert!(
                matches!(err, ConfigError::Parse(_)),
                "expected parse error: {snippet}"
            );
        }
    }

    #[test]
    fn rejects_known_key_with_wrong_type() {
        let raw = format!("{MINIMAL}\n[aichat.wander]\nenabled = \"yes\"\n");
        let err = load_str(&raw).expect_err("expected parse error for wrong type");
        assert!(matches!(err, ConfigError::Parse(_)));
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
    fn parses_humanized_reaction_settings() {
        let toml_src = r#"
[server]
host = "https://example.com"
[bot]
token = "tok"
[aichat.wander]
enableRenotes = true
enableFollows = true
humanizeReactions = false
minReactionDelaySeconds = 1.0
maxReactionDelaySeconds = 30
[aichat.reactionFollowUp]
invitedOnly = false
"#;
        let config: crate::Config = toml::from_str(toml_src).expect("parse");
        let wander = config.aichat_wander().expect("wander");
        assert_eq!(wander.enable_renotes, Some(true));
        assert_eq!(wander.enable_follows, Some(true));
        assert_eq!(wander.humanize_reactions, Some(false));
        assert_eq!(wander.min_reaction_delay_seconds, Some(1));
        assert_eq!(wander.max_reaction_delay_seconds, Some(30));
        let follow_up = config
            .aichat_reaction_follow_up()
            .expect("reaction follow up");
        assert_eq!(follow_up.invited_only, Some(false));
    }

    #[test]
    fn humanized_reaction_defaults() {
        let toml_src = format!("{MINIMAL}\n[aichat.wander]\n[aichat.reactionFollowUp]\n");
        let config: crate::Config = toml::from_str(&toml_src).expect("parse");
        let wander = config.aichat_wander().expect("wander");
        assert!(!wander.renotes_enabled());
        assert!(!wander.follows_enabled());
        assert!(wander.humanize_reactions_enabled());
        assert_eq!(wander.min_reaction_delay_seconds_or_default(), 2);
        assert_eq!(wander.max_reaction_delay_seconds_or_default(), 20);
        let follow_up = config
            .aichat_reaction_follow_up()
            .expect("reaction follow up");
        assert!(follow_up.invited_only_enabled());
    }

    #[test]
    fn social_defaults_and_overrides() {
        let toml_src = format!("{MINIMAL}\n[aichat.social]\n");
        let config: crate::Config = toml::from_str(&toml_src).expect("parse");
        let social = config.aichat_social().expect("social");
        assert!(social.renote_ack_enabled());
        assert!(!social.follow_back_enabled());

        let toml_src =
            format!("{MINIMAL}\n[aichat.social]\nrenoteAck = false\nfollowBack = true\n");
        let config: crate::Config = toml::from_str(&toml_src).expect("parse");
        let social = config.aichat_social().expect("social");
        assert!(!social.renote_ack_enabled());
        assert!(social.follow_back_enabled());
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

    #[test]
    fn internal_host_overrides_api_and_ws_urls() {
        let raw = r#"
[server]
host = "https://misskey.example.com"
internalHost = "http://host.docker.internal:3123"

[bot]
token = "test-token"
"#;
        let config = load_str(raw).unwrap();
        assert_eq!(config.server.host, "https://misskey.example.com");
        assert_eq!(
            config.server.api_url(),
            "http://host.docker.internal:3123/api"
        );
        assert_eq!(config.server.ws_url(), "ws://host.docker.internal:3123");
        assert_eq!(config.server.base_url(), "http://host.docker.internal:3123");
    }

    #[test]
    fn base_url_prefers_internal_host() {
        let raw = r#"
[server]
host = "https://misskey.example.com"
internalHost = "http://host.docker.internal:3123"

[bot]
token = "test-token"
"#;
        let config = load_str(raw).unwrap();
        assert_eq!(config.server.base_url(), "http://host.docker.internal:3123");
    }

    #[test]
    fn internal_host_trailing_slash_is_trimmed() {
        let raw = r#"
[server]
host = "https://misskey.example.com"
internalHost = "http://host.docker.internal:3123/"

[bot]
token = "test-token"
"#;
        let config = load_str(raw).unwrap();
        assert_eq!(
            config.server.api_url(),
            "http://host.docker.internal:3123/api"
        );
        assert_eq!(config.server.ws_url(), "ws://host.docker.internal:3123");
        assert_eq!(config.server.base_url(), "http://host.docker.internal:3123");
    }

    #[test]
    fn empty_internal_host_falls_back_to_host() {
        let raw = r#"
[server]
host = "https://misskey.example.com"
internalHost = ""

[bot]
token = "test-token"
"#;
        let config = load_str(raw).unwrap();
        assert_eq!(config.server.api_url(), "https://misskey.example.com/api");
        assert_eq!(config.server.ws_url(), "wss://misskey.example.com");
    }

    #[test]
    fn lenient_i64_accepts_integer_valued_float() {
        let toml_src = r#"
    [server]
    host = "https://example.com"
    [bot]
    token = "tok"
    names = ["ai"]
    [aichat.wander]
    minAffinity = 0.0
    maxReactionsPerRun = 2.0
    [llm.openai]
    maxTokens = 2048.0
    timeoutMs = 30000.0
    "#;
        let config: crate::Config = toml::from_str(toml_src).expect("parse");
        let wander = config
            .aichat
            .as_ref()
            .and_then(|s| s.wander.as_ref())
            .expect("wander");
        assert_eq!(wander.min_affinity, Some(0));
        assert_eq!(wander.max_reactions_per_run, Some(2));
        let openai = config
            .llm
            .as_ref()
            .and_then(|s| s.openai.as_ref())
            .expect("openai");
        assert_eq!(openai.max_tokens, Some(2048));
        assert_eq!(openai.timeout_ms, Some(30000));
    }

    #[test]
    fn lenient_i64_rejects_fractional_and_string() {
        for snippet in ["minAffinity = 0.5", "minAffinity = \"zero\""] {
            let toml_src = format!(
                r#"
    [server]
    host = "https://example.com"
    [bot]
    token = "tok"
    names = ["ai"]
    [aichat.wander]
    {snippet}
    "#
            );
            assert!(
                toml::from_str::<crate::Config>(&toml_src).is_err(),
                "expected parse error for {snippet}"
            );
        }
    }

    #[test]
    fn aichat_typed_section_roundtrip() {
        let toml_src = r#"
    [server]
    host = "https://example.com"
    [bot]
    token = "tok"
    names = ["ai"]
    [aichat]
    enabled = true
    followingOnly = true
    respondToAllMentions = false
    [aichat.orchestrator]
    enabled = true
    mode = "full"
    maxActionsPerTurn = 3
    [aichat.wander]
    enabled = true
    minAffinity = 5
    [aichat.reactionFollowUp]
    probability = 0.25
    [llm.openai]
    apiKey = "sk-x"
    timeoutMs = 120000
    temperature = 0.7
    "#;
        let config: crate::Config = toml::from_str(toml_src).expect("parse");
        let aichat = config.aichat.as_ref().expect("aichat");
        assert_eq!(aichat.enabled, Some(true));
        assert_eq!(aichat.following_only, Some(true));
        assert_eq!(aichat.respond_to_all_mentions, Some(false));
        let orch = aichat.orchestrator.as_ref().expect("orchestrator");
        assert_eq!(orch.enabled, Some(true));
        assert_eq!(orch.mode, Some(crate::OrchestratorMode::Full));
        assert_eq!(orch.max_actions_per_turn, Some(3));
        let wander = aichat.wander.as_ref().expect("wander");
        assert_eq!(wander.min_affinity, Some(5));
        let rfu = aichat.reaction_follow_up.as_ref().expect("rfu");
        assert_eq!(rfu.probability, Some(0.25));
        let openai = config
            .llm
            .as_ref()
            .and_then(|l| l.openai.as_ref())
            .expect("openai");
        assert_eq!(openai.api_key.as_deref(), Some("sk-x"));
        assert_eq!(openai.timeout_ms, Some(120000));
        assert_eq!(openai.temperature, Some(0.7));
    }

    #[test]
    fn orchestrator_hybrid_alias_maps_to_assist() {
        let config: crate::Config = toml::from_str(
            r#"
    [server]
    host = "https://example.com"
    [bot]
    token = "tok"
    names = ["ai"]
    [aichat.orchestrator]
    mode = "hybrid"
    "#,
        )
        .expect("parse");
        assert_eq!(
            config.aichat_orchestrator().and_then(|o| o.mode),
            Some(crate::OrchestratorMode::Assist)
        );
    }

    #[test]
    fn aichat_playbook_max_chars_deserializes_camel_case() {
        let toml_src = r#"
    [server]
    host = "https://example.com"
    [bot]
    token = "tok"
    names = ["ai"]
    [aichat]
    playbookMaxChars = 12000
    "#;
        let config: crate::Config = toml::from_str(toml_src).expect("parse");
        let aichat = config.aichat.as_ref().expect("aichat");
        assert_eq!(aichat.playbook_max_chars, Some(12000));
    }

    #[test]
    fn aichat_playbook_max_chars_defaults_to_none() {
        let with_aichat = format!("{MINIMAL}\n[aichat]\nenabled = true\n");
        let config = load_str(&with_aichat).unwrap();
        assert_eq!(
            config.aichat.as_ref().and_then(|a| a.playbook_max_chars),
            None
        );
    }

    #[test]
    fn aichat_self_improvement_deserializes_camel_case() {
        let toml_src = r#"
    [server]
    host = "https://example.com"
    [bot]
    token = "tok"
    names = ["ai"]
    [aichat.selfImprovement]
    enabled = true
    intervalHours = 6
    outputPath = "/workspace/GROWTH.md"
    requestsPath = "/workspace/REQUESTS.md"
    "#;
        let config: crate::Config = toml::from_str(toml_src).expect("parse");
        let growth = config.aichat_self_improvement().expect("selfImprovement");
        assert_eq!(growth.enabled, Some(true));
        assert_eq!(growth.interval_hours, Some(6));
        assert_eq!(growth.output_path.as_deref(), Some("/workspace/GROWTH.md"));
        assert_eq!(
            growth.requests_path.as_deref(),
            Some("/workspace/REQUESTS.md")
        );
    }

    #[test]
    fn aichat_subagent_deserializes_camel_case() {
        let toml_src = r#"
    [server]
    host = "https://example.com"
    [bot]
    token = "tok"
    names = ["ai"]
    [aichat.subagent]
    enabled = true
    maxConcurrent = 2
    timeoutSeconds = 300
    maxRounds = 6
    "#;
        let config: crate::Config = toml::from_str(toml_src).expect("parse");
        let subagent = config.aichat_subagent().expect("subagent");
        assert_eq!(subagent.enabled, Some(true));
        assert_eq!(subagent.max_concurrent, Some(2));
        assert_eq!(subagent.timeout_seconds, Some(300));
        assert_eq!(subagent.max_rounds, Some(6));
    }

    #[test]
    fn aichat_llm_guard_user_daily_limit() {
        let toml_src = format!("{MINIMAL}\n[aichat.llmGuard]\nmaxCallsPerUserPerDay = 123\n");
        let config: crate::Config = toml::from_str(&toml_src).expect("parse");
        let guard = config.aichat_llm_guard().expect("llmGuard");
        assert_eq!(guard.max_calls_per_user_per_day, Some(123));
        assert_eq!(guard.max_calls_per_user_per_day(), 123);

        let default_src = format!("{MINIMAL}\n[aichat.llmGuard]\n");
        let config: crate::Config = toml::from_str(&default_src).expect("parse");
        let guard = config.aichat_llm_guard().expect("llmGuard");
        assert_eq!(guard.max_calls_per_user_per_day, None);
        assert_eq!(guard.max_calls_per_user_per_day(), 200);
    }

    #[test]
    fn aichat_tools_max_rounds_deserializes_camel_case() {
        let toml_src = format!("{MINIMAL}\n[aichat.tools]\nmaxRounds = 0\n");
        let config: crate::Config = toml::from_str(&toml_src).expect("parse");
        let tools = config.aichat_tools().expect("tools");
        assert_eq!(tools.max_rounds, Some(0));
    }

    #[test]
    fn sentry_section_parses_typed_fields() {
        let raw = format!("{MINIMAL}\n[sentry]\nenabled = true\ndsn = \"https://public@example.com/1\"\nenvironment = \"production\"\n");
        let config = load_str(&raw).unwrap();
        let s = config.sentry.as_ref().unwrap();
        assert!(s.enabled);
        assert_eq!(s.dsn.as_deref(), Some("https://public@example.com/1"));
        assert_eq!(s.environment.as_deref(), Some("production"));
    }

    #[test]
    fn sentry_section_rejects_unknown_key() {
        let raw = format!("{MINIMAL}\n[sentry]\nenabled = true\ntracesSampleRate = 0.2\n");
        assert!(load_str(&raw).is_err());
    }

    #[test]
    fn sentry_section_defaults_disabled() {
        let raw = format!("{MINIMAL}\n[sentry]\n");
        let config = load_str(&raw).unwrap();
        assert!(!config.sentry.as_ref().unwrap().enabled);
    }

    #[test]
    fn llm_exa_and_kagi_parse_typed_fields() {
        let raw = format!(
            r#"{MINIMAL}
[llm.exa]
enabled = true
apiKey = "exa-key"
[llm.exa.search]
maxResults = 7
[llm.kagi]
enabled = true
apiKey = "kagi-key"
[llm.kagi.search]
workflow = "news"
timeoutSeconds = 4
extractCount = 3
extractTimeoutSeconds = 4
extractMaxCharacters = 4000
"#
        );
        let config = load_str(&raw).unwrap();
        let llm = config.llm.as_ref().expect("llm");
        let exa = llm.exa.as_ref().expect("exa");
        assert_eq!(exa.enabled, Some(true));
        assert_eq!(exa.api_key.as_deref(), Some("exa-key"));
        assert_eq!(
            exa.search.as_ref().and_then(|s| s.max_results),
            Some(7),
            "exa.search.maxResults"
        );
        let kagi = llm.kagi.as_ref().expect("kagi");
        assert_eq!(kagi.enabled, Some(true));
        assert_eq!(kagi.api_key.as_deref(), Some("kagi-key"));
        let search = kagi.search.as_ref().expect("kagi.search");
        assert_eq!(search.workflow, Some(KagiSearchWorkflow::News));
        assert_eq!(search.timeout_seconds, Some(4));
        assert_eq!(search.extract_count, Some(3));
        assert_eq!(search.extract_timeout_seconds, Some(4));
        assert_eq!(search.extract_max_characters, Some(4000));
    }

    #[test]
    fn rejects_invalid_kagi_workflow_and_timeout() {
        let cases = [
            (
                "[llm.kagi.search]\nworkflow = \"bogus\"\n",
                "unknown workflow",
            ),
            (
                "[llm.kagi.search]\ntimeoutSeconds = 0\n",
                "search timeout 0",
            ),
            (
                "[llm.kagi.search]\ntimeoutSeconds = 5\n",
                "search timeout 5",
            ),
            (
                "[llm.kagi.search]\nextractTimeoutSeconds = 5\n",
                "search extract timeout 5",
            ),
            ("[llm.kagi.read]\ntimeoutSeconds = 11\n", "read timeout 11"),
        ];
        for (snippet, label) in cases {
            let raw = format!("{MINIMAL}\n{snippet}");
            let err = load_str(&raw).expect_err(label);
            assert!(
                matches!(err, ConfigError::Parse(_)),
                "{label}: expected ConfigError::Parse, got {err:?}"
            );
        }

        let err = load_str(&format!(
            "{MINIMAL}\n[llm.kagi.search]\nextractTimeoutSeconds = 5\n"
        ))
        .expect_err("extractTimeoutSeconds out of range");
        assert!(
            err.to_string()
                .contains("kagi.search.extractTimeoutSeconds"),
            "error should name the extract timeout key: {err}"
        );
    }

    #[test]
    fn mcp_server_config_is_typed_and_rejects_unknown_key() {
        let raw = format!(
            r#"{MINIMAL}
[aichat.tools.mcpServers.foo]
url = "http://example.com/mcp"
"#
        );
        let config = load_str(&raw).unwrap();
        let tools = config.aichat_tools().expect("tools");
        let servers = tools.mcp_servers.as_ref().expect("mcpServers");
        assert_eq!(
            servers.get("foo").and_then(|s| s.url.as_deref()),
            Some("http://example.com/mcp")
        );

        let bad = format!(
            r#"{MINIMAL}
[aichat.tools.mcpServers.foo]
url = "http://example.com/mcp"
unknownField = true
"#
        );
        assert!(load_str(&bad).is_err());
    }

    #[test]
    fn guardrail_features_are_typed_and_reject_unknown_key() {
        let raw = format!("{MINIMAL}\n[aichat.guardrails.features]\nwanderReply = false\n");
        let config = load_str(&raw).unwrap();
        let guardrails = config.aichat_guardrails().expect("guardrails");
        let features = guardrails.features.as_ref().expect("features");
        assert_eq!(features.wander_reply, Some(false));
        assert_eq!(features.wander_post, None);

        let bad = format!("{MINIMAL}\n[aichat.guardrails.features]\nwanderReaktio = true\n");
        assert!(load_str(&bad).is_err());
    }

    #[test]
    fn prod_migrated_config_parses() {
        let raw = include_str!("../tests/fixtures/prod-migrated.toml");
        let config = load_str(raw).expect("migrated prod config must parse");
        let guard = config.aichat_llm_guard().expect("llmGuard");
        assert_eq!(guard.max_calls_per_day, Some(1500));
        assert_eq!(guard.error_backoff_minutes, Some(10));
        let coalesce = config.aichat_turn_coalesce().expect("turnCoalesce");
        assert_eq!(coalesce.window_ms, Some(3000));
        let wander = config.aichat_wander().expect("wander");
        assert_eq!(wander.timeline, Some(crate::WanderTimeline::Hybrid));
        assert_eq!(wander.active_hours_start, Some(6));
        assert_eq!(wander.active_hours_end, Some(23));
        let kagi = config
            .llm
            .as_ref()
            .and_then(|l| l.kagi.as_ref())
            .and_then(|k| k.search.as_ref())
            .unwrap();
        assert_eq!(kagi.workflow, Some(KagiSearchWorkflow::Search));
        assert_eq!(kagi.extract_count, Some(3));
        assert!(config.sentry.as_ref().unwrap().enabled);
        let servers = config
            .aichat_tools()
            .and_then(|tools| tools.mcp_servers.clone())
            .expect("mcpServers");
        let gemini = servers.get("gemini_web2api").expect("gemini_web2api");
        assert_eq!(gemini.timeout_ms, Some(300_000));
        assert_eq!(gemini.allow_non_master, Some(false));
        assert_eq!(gemini.allow_in_third_party_context, Some(true));
        assert!(gemini
            .allow_tools
            .as_ref()
            .is_some_and(|tools| tools.iter().any(|tool| tool == "generate_image")));
    }
}
