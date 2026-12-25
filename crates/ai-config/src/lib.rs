//! ai-config: TOML 設定の厳格スキーマ + 値参照解決。
//!
//! トップレベルのセクション名は `deny_unknown_fields` で厳格に検証する。
//! aichat など拡張性の高いセクションは既知キーを型付けし、未知キーは
//! `flatten` / `extra` に保持してモジュール側で解釈する。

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
    // こうしないと生の `toml::Value` として保持するセクション内の参照が残ってしまう。
    let mut tree: toml::Value = toml::from_str(raw)?;
    value_ref::resolve_value_tree(&mut tree).map_err(ConfigError::ValueReference)?;
    let mut config: Config = tree
        .try_into()
        .map_err(|e: toml::de::Error| ConfigError::Parse(e))?;
    resolve_value_references(&mut config).map_err(ConfigError::ValueReference)?;
    Ok(config)
}

/// トップレベルスキーマ。セクション名は厳格、拡張セクション内は extra を許容する。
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
    /// aichat セクション。既知キーは型付けし、未知キーは extra に保持する。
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
    pub sentry: Option<toml::Value>,
    #[serde(default)]
    pub update_checker: UpdateCheckerConfig,
    /// info セクション。現状は互換性のため生の TOML として保持する。
    #[serde(default)]
    pub info: Option<toml::Value>,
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
    pub fn aichat_profile_mood(&self) -> Option<&AichatProfileMood> {
        self.aichat.as_ref()?.profile_mood.as_ref()
    }
    pub fn aichat_self_thread(&self) -> Option<&AichatSelfThread> {
        self.aichat.as_ref()?.self_thread.as_ref()
    }
    pub fn aichat_tl_atmosphere(&self) -> Option<&AichatTlAtmosphere> {
        self.aichat.as_ref()?.tl_atmosphere.as_ref()
    }
    pub fn aichat_ops_digest(&self) -> Option<&AichatOpsDigest> {
        self.aichat.as_ref()?.ops_digest.as_ref()
    }
    pub fn aichat_memory_consolidation(&self) -> Option<&AichatMemoryConsolidation> {
        self.aichat.as_ref()?.memory_consolidation.as_ref()
    }
    pub fn aichat_inquiry_project(&self) -> Option<&AichatInquiryProject> {
        self.aichat.as_ref()?.inquiry_project.as_ref()
    }
    pub fn aichat_tool_gap_rfc(&self) -> Option<&AichatToolGapRfc> {
        self.aichat.as_ref()?.tool_gap_rfc.as_ref()
    }
    pub fn aichat_behavior_calibration(&self) -> Option<&AichatBehaviorCalibration> {
        self.aichat.as_ref()?.behavior_calibration.as_ref()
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

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmSection {
    pub openai: Option<LlmOpenaiSection>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmOpenaiSection {
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub vision_model: Option<String>,
    pub temperature: Option<f64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_tokens: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub timeout_ms: Option<i64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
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
    pub profile_mood: Option<AichatProfileMood>,
    pub self_thread: Option<AichatSelfThread>,
    pub tl_atmosphere: Option<AichatTlAtmosphere>,
    pub ops_digest: Option<AichatOpsDigest>,
    pub memory_consolidation: Option<AichatMemoryConsolidation>,
    pub inquiry_project: Option<AichatInquiryProject>,
    pub tool_gap_rfc: Option<AichatToolGapRfc>,
    pub behavior_calibration: Option<AichatBehaviorCalibration>,
    pub tools: Option<AichatTools>,
    pub conversation: Option<AichatConversation>,
    pub respond_to_all_mentions: Option<bool>,
    pub random_talk: Option<AichatRandomTalk>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// 自律的な振り返り (growth journal) の設定。
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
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
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatSubagent {
    pub enabled: Option<bool>,
    pub max_concurrent: Option<usize>,
    pub timeout_seconds: Option<u64>,
    pub max_rounds: Option<usize>,
}

/// プロフィールの静かな衣替え（カスタムフィールド1枠のみ気分連動更新）の設定。
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatProfileMood {
    pub enabled: Option<bool>,
    pub field_name: Option<String>,
    pub max_updates_per_day: Option<usize>,
}

/// 自己スレッドでの「言いそびれ・余韻」設定。
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatSelfThread {
    pub enabled: Option<bool>,
    pub probability: Option<f64>,
    pub min_delay_minutes: Option<u64>,
    pub max_delay_minutes: Option<u64>,
}

/// ローカルTLの空気・速度同調（意図的沈黙）と匿名集計お題pollの設定。
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatTlAtmosphere {
    pub enabled: Option<bool>,
    pub suppress_max_hours: Option<u64>,
}

/// master限定・日次運用＆安全ダイジェストの設定。
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatOpsDigest {
    pub enabled: Option<bool>,
    pub interval_hours: Option<u64>,
    pub send_to_master: Option<bool>,
    pub output_path: Option<String>,
}

/// 睡眠時コンソリデーション（成長メモ剪定・矛盾検出・期限切れ予定棚卸し）の設定。
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatMemoryConsolidation {
    pub enabled: Option<bool>,
    pub active_hour_jst: Option<u32>,
    pub max_diff_ratio: Option<f64>,
    pub interval_hours: Option<u64>,
}

/// ゆるい定点観測・自由研究ループの設定。
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatInquiryProject {
    pub enabled: Option<bool>,
    pub duration_days: Option<u64>,
    pub min_samples: Option<usize>,
    pub post_results: Option<bool>,
}

/// Tool Gap 検知とプラグイン試作 RFC 提案の設定（自動適用なし・master承認必須）。
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatToolGapRfc {
    pub enabled: Option<bool>,
    pub threshold_count: Option<usize>,
    pub window_days: Option<u64>,
    pub max_proposals_per_week: Option<usize>,
    pub reject_cooldown_days: Option<u64>,
}

/// 衛生指標に基づく行動パラメータ自己校正の設定。
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatBehaviorCalibration {
    pub enabled: Option<bool>,
    pub interval_days: Option<u64>,
    pub max_delta_ratio: Option<f64>,
}

/// オーケストレーターモード (TS capabilities/mode.ts parity)。
/// assist/hybrid = 既存モジュール応答を残しつつLLMツールを補助利用、
/// full = 対象モジュールのmention応答をLLMへ完全集約。
/// TS 版が "hybrid"、初期の Rust 版が "assist" と呼んだため両方を受け付ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OrchestratorMode {
    #[serde(alias = "hybrid")]
    Assist,
    Full,
}

/// wander の参照タイムライン種別 (TS TIMELINE_KINDS parity)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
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

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatOrchestrator {
    pub enabled: Option<bool>,
    pub mode: Option<OrchestratorMode>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_actions_per_turn: Option<i64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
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
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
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

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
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
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatAffinity {
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub decay_interval_days: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub decay_idle_days: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub ignore_threshold: Option<i64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatPresenceReaction {
    pub enabled: Option<bool>,
    pub thinking_emoji: Option<String>,
    pub searching_emoji: Option<String>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub delay_ms: Option<i64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatLlmGuard {
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_calls_per_day: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_calls_per_user_per_day: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_consecutive_errors: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub error_backoff_minutes: Option<i64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl AichatLlmGuard {
    /// 未設定時は 1 ユーザーあたり 200 回/日。
    pub fn max_calls_per_user_per_day(&self) -> i64 {
        self.max_calls_per_user_per_day.unwrap_or(200)
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatTurnCoalesce {
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub window_ms: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_wait_ms: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub max_abort_retries: Option<i64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatEmojis {
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub cache_ttl_hours: Option<i64>,
    pub nsfw_categories: Option<Vec<String>>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatAutoNote {
    pub enabled: Option<bool>,
    pub prompt: Option<String>,
    pub disable_night_posting: Option<bool>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub interval_minutes: Option<i64>,
    pub probability: Option<f64>,
    pub night_hours: Option<AichatNightHours>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatNightHours {
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub start: Option<i64>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub end: Option<i64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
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
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatAudit {
    pub enabled: Option<bool>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatChat {
    pub web_search: Option<bool>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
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
    /// 機能別フラグは動的キーのため生のまま保持
    pub features: Option<toml::Value>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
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
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl AichatReactionFollowUp {
    pub fn invited_only_enabled(&self) -> bool {
        self.invited_only.unwrap_or(true)
    }
}

/// 受信側の社会的行動 (リノート/引用への反応、フォローバック)。
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatSocial {
    /// リノート/引用通知への絵文字リアクション (既定 true)
    pub renote_ack: Option<bool>,
    /// フォロー通知へのフォローバック (既定 false)
    pub follow_back: Option<bool>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl AichatSocial {
    pub fn renote_ack_enabled(&self) -> bool {
        self.renote_ack.unwrap_or(true)
    }
    pub fn follow_back_enabled(&self) -> bool {
        self.follow_back.unwrap_or(false)
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatTools {
    pub misskey: Option<AichatToolsMisskey>,
    /// MCP サーバー設定は構造が動的なので生のまま保持
    pub mcp_servers: Option<toml::Value>,
    /// 1ターン内のツール実行ラウンド上限。0 は無制限、未設定は既定 5。
    pub max_rounds: Option<usize>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatConversation {
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub auto_downgrade_visibility_after_turns: Option<i64>,
    pub enable_horizon_guidance: Option<bool>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatRandomTalk {
    pub enabled: Option<bool>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AichatToolsMisskey {
    pub enabled: Option<bool>,
    pub allow_reaction: Option<bool>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WeatherSection {
    pub place: Option<String>,
    #[serde(default, deserialize_with = "de_lenient_opt_i64")]
    pub post_hour: Option<i64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MecabSection {
    pub path: Option<String>,
    pub dictionary_path: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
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
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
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
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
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

// ---- aichat/llm 型付きセクション (リファクタ: untyped toml::Value からの移行) ----
// 全フィールド Option — 読み出し側が TS parity のデフォルトを適用する。
// 未知キーは flatten で保持し、将来のキー追加で設定が壊れないようにする。

use std::collections::BTreeMap;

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
    unknownFutureKey = 42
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
        assert!(aichat.extra.contains_key("unknownFutureKey"));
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
        assert!(!aichat.extra.contains_key("playbookMaxChars"));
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
        assert!(!guard.extra.contains_key("maxCallsPerUserPerDay"));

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
        assert!(!tools.extra.contains_key("maxRounds"));
    }
}
