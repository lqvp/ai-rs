//! capability ポート。設計書 §3.3 — `#556` 自然言語モジュール実行基盤の Rust 版。
//!
//! ai-aichat が LLM tool として他モジュールの機能を呼び出すための抽象。
//! 確認待ち (NeedsConfirmation) の保留状態は ai-core が `contexts` テーブルに
//! 永続化し、aichat は会話 UX のみ担当する (所有権固定)。

use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokio::sync::RwLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CapabilityRisk {
    Read,
    UserState,
    PrivateWrite,
    PublicWrite,
    Privileged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapabilityStatus {
    Ok,
    Error,
    Denied,
    NeedsConfirmation,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct CapabilityArtifact {
    pub id: String,
    pub filename: Option<String>,
    pub role: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CapabilityResult {
    pub status: CapabilityStatus,
    /// LLM へ返す事実。装飾済みの最終返信文ではなく結果の正確な内容。
    pub summary: String,
    pub data: Option<Value>,
    pub artifacts: Vec<CapabilityArtifact>,
    /// ライセンス表示など最終返信へ必ず付けるべき出典。
    pub attributions: Vec<String>,
    pub created_note_ids: Vec<String>,
    pub reaction: Option<String>,
}

impl CapabilityResult {
    pub fn ok(summary: impl Into<String>) -> Self {
        Self {
            status: CapabilityStatus::Ok,
            summary: summary.into(),
            data: None,
            artifacts: Vec::new(),
            attributions: Vec::new(),
            created_note_ids: Vec::new(),
            reaction: None,
        }
    }

    pub fn error(summary: impl Into<String>) -> Self {
        Self {
            status: CapabilityStatus::Error,
            summary: summary.into(),
            ..Self::ok("")
        }
    }
}

/// 実行コンテキスト。risk ベースのアクセス制御に使う情報を保持。
/// TS 版の `ctx.msg` 相当のフィールドを持ち、capability が依頼者に応答できるようにする。
#[derive(Clone)]
pub struct CapabilityExecutionContext {
    pub is_master: bool,
    /// 設定済み masterUserId とローカルユーザーの ID が厳密一致した場合だけ true。
    pub is_verified_master_user_id: bool,
    /// 返信チェーンや引用など第三者本文がモデルコンテキストに含まれる場合 true。
    pub has_third_party_context: bool,
    /// master の明示確認を済ませた保存済み操作を deterministic に実行するときだけ true。
    pub is_confirmed_write_action: bool,
    /// 依頼者のユーザー ID (タイマー通知先など)。
    pub user_id: String,
    /// 依頼者の表示名 (friend name)。
    pub friend_name: Option<String>,
    /// チャット経由なら true。
    pub is_chat: bool,
    /// 依頼元メッセージ ID (返信対象)。
    pub msg_id: String,
    /// 依頼元ノートの visibility (返信継承用)。
    pub visibility: Option<String>,
    /// specified visibility の宛先。
    pub visible_user_ids: Vec<String>,
    /// ツール結果や URL プレビューなど外部コンテンツがモデル文脈へ入った場合 true。
    pub external_content_seen: Arc<AtomicBool>,
    /// 直接ユーザー発言の生テキスト (T1 grounding 判定用)。
    pub t1_user_text: String,
    /// MCP が生成したメディアの一時ストア (アップロード capability 用)。
    pub media_store: Arc<crate::media::MediaStore>,
    /// 現在の依頼メッセージへ返信するノートを capability が作成した場合 true。
    /// 最終応答の重複投稿を避けるため chat_turn が参照する。
    pub reply_note_posted: Arc<AtomicBool>,
}

impl CapabilityExecutionContext {
    /// テストや capability 単体実行向けの最小コンテキスト。
    pub fn for_user(user_id: impl Into<String>) -> Self {
        Self {
            is_master: false,
            is_verified_master_user_id: false,
            has_third_party_context: false,
            is_confirmed_write_action: false,
            user_id: user_id.into(),
            friend_name: None,
            is_chat: false,
            msg_id: String::new(),
            visibility: None,
            visible_user_ids: Vec::new(),
            external_content_seen: Arc::new(AtomicBool::new(false)),
            t1_user_text: String::new(),
            media_store: Arc::new(crate::media::MediaStore::new()),
            reply_note_posted: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[async_trait]
pub trait Capability: Send + Sync {
    fn name(&self) -> &'static str;
    fn risk(&self) -> CapabilityRisk;
    /// LLM tool 定義用の JSON Schema。
    fn parameters_schema(&self) -> Value;
    async fn execute(
        &self,
        ctx: &CapabilityExecutionContext,
        args: Value,
    ) -> anyhow::Result<CapabilityResult>;

    /// 所属モジュール名 (ログ用)
    fn module_name(&self) -> &'static str {
        ""
    }
    /// LLM tool の description
    fn description(&self) -> &str {
        ""
    }
    /// 使用例 (description に `例: ` として連結される)
    fn examples(&self) -> Vec<String> {
        Vec::new()
    }
    /// master のみ公開
    fn master_only(&self) -> bool {
        false
    }
    /// true の場合 masterUserId 未設定や username だけの一致では公開しない
    fn requires_master_user_id(&self) -> bool {
        false
    }
    /// 同義引数の1ターン重複実行を除く正規化キー。省略時は引数そのもの
    fn dedupe_key(&self, args: &Value) -> Value {
        args.clone()
    }
}

/// ターン単位の実行状態 (TS ModuleCapabilityRuntime parity)。
/// アクション上限・重複排除・成果物/出典の収集を行う
pub struct CapabilityRuntime {
    registry: std::sync::Arc<CapabilityRegistry>,
    base_ctx: CapabilityExecutionContext,
    /// 1ターンあたりのアクション上限。`None` は無制限。
    action_limit: Option<usize>,
    allowed_risks: Option<Vec<CapabilityRisk>>,
    action_count: std::sync::atomic::AtomicUsize,
    executed_keys: tokio::sync::Mutex<std::collections::HashSet<String>>,
    artifacts: tokio::sync::Mutex<Vec<CapabilityArtifact>>,
    attributions: tokio::sync::Mutex<Vec<String>>,
}

const MAX_TOOL_RESULT_CHARS: usize = 4000;

// ---- 引数バリデーション (TS capabilities/validate.ts parity) ----

fn type_matches(value: &Value, type_name: Option<&str>) -> bool {
    let Some(t) = type_name else { return true };
    match t {
        "string" => value.is_string(),
        "number" => value.is_number(),
        // TS Number.isInteger parity — 0.0 のような小数表記の整数も許容する
        "integer" => {
            value.as_i64().is_some()
                || value.as_u64().is_some()
                || value
                    .as_f64()
                    .is_some_and(|f| f.is_finite() && f.fract() == 0.0)
        }
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "null" => value.is_null(),
        _ => false,
    }
}

fn validate_value(value: &Value, schema: &Value, path: &str, issues: &mut Vec<String>) {
    let type_name = schema.get("type").and_then(|t| t.as_str());
    if !type_matches(value, type_name) {
        issues.push(format!(
            "{path} は {} である必要があります",
            type_name.unwrap_or("unknown")
        ));
        return;
    }
    if let Some(enum_values) = schema.get("enum").and_then(|e| e.as_array()) {
        if !enum_values.iter().any(|e| e == value) {
            let joined = enum_values
                .iter()
                .map(|e| match e {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect::<Vec<_>>()
                .join(" / ");
            issues.push(format!("{path} は {joined} のいずれかである必要があります"));
        }
    }
    if let Some(n) = value.as_f64() {
        if let Some(min) = schema.get("minimum").and_then(serde_json::Value::as_f64) {
            if n < min {
                issues.push(format!(
                    "{path} は {} 以上である必要があります",
                    schema.get("minimum").unwrap()
                ));
            }
        }
        if let Some(max) = schema.get("maximum").and_then(serde_json::Value::as_f64) {
            if n > max {
                issues.push(format!(
                    "{path} は {} 以下である必要があります",
                    schema.get("maximum").unwrap()
                ));
            }
        }
    }
    if let Some(s) = value.as_str() {
        if let Some(min) = schema.get("minLength").and_then(serde_json::Value::as_u64) {
            if (s.chars().count() as u64) < min {
                issues.push(format!("{path} は {min} 文字以上である必要があります"));
            }
        }
        if let Some(max) = schema.get("maxLength").and_then(serde_json::Value::as_u64) {
            if (s.chars().count() as u64) > max {
                issues.push(format!("{path} は {max} 文字以下である必要があります"));
            }
        }
    }
    if let Some(arr) = value.as_array() {
        if let Some(min) = schema.get("minItems").and_then(serde_json::Value::as_u64) {
            if (arr.len() as u64) < min {
                issues.push(format!("{path} は {min} 件以上である必要があります"));
            }
        }
        if let Some(max) = schema.get("maxItems").and_then(serde_json::Value::as_u64) {
            if (arr.len() as u64) > max {
                issues.push(format!("{path} は {max} 件以下である必要があります"));
            }
        }
        if let Some(item_schema) = schema.get("items") {
            if item_schema.is_object() {
                for (index, item) in arr.iter().enumerate() {
                    validate_value(item, item_schema, &format!("{path}[{index}]"), issues);
                }
            }
        }
    }
    if let Some(obj) = value.as_object() {
        if let Some(properties) = schema.get("properties").filter(|p| p.is_object()) {
            if let Some(required) = schema.get("required").and_then(|r| r.as_array()) {
                for key in required.iter().filter_map(|k| k.as_str()) {
                    if !obj.contains_key(key) {
                        issues.push(format!("{path}.{key} は必須です"));
                    }
                }
            }
            if let Some(props) = properties.as_object() {
                for (key, child_schema) in props {
                    let Some(child) = obj.get(key) else { continue };
                    if child_schema.is_object() {
                        validate_value(child, child_schema, &format!("{path}.{key}"), issues);
                    }
                }
            }
        }
    }
}

/// TS validateCapabilityArguments parity — JSON Schema subset の検証
pub fn validate_capability_arguments(parameters: &Value, args: &Value) -> Vec<String> {
    let mut issues = Vec::new();
    validate_value(args, parameters, "arguments", &mut issues);
    issues
}

fn canonical_args(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(canonical_args).collect();
            format!("[{}]", inner.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let inner: Vec<String> = keys
                .iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonical_args(&map[*k])
                    )
                })
                .collect();
            format!("{{{}}}", inner.join(","))
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn format_result(result: &CapabilityResult) -> String {
    let mut payload = serde_json::json!({
        "status": match result.status {
            CapabilityStatus::Ok => "ok",
            CapabilityStatus::Error => "error",
            CapabilityStatus::Denied => "denied",
            CapabilityStatus::NeedsConfirmation => "needs_confirmation",
            CapabilityStatus::Cancelled => "cancelled",
        },
        "summary": result.summary,
    });
    if let Some(data) = &result.data {
        payload["data"] = data.clone();
    }
    if !result.artifacts.is_empty() {
        payload["artifacts"] = serde_json::json!(result
            .artifacts
            .iter()
            .map(|a| { serde_json::json!({"id": a.id, "filename": a.filename, "role": a.role}) })
            .collect::<Vec<_>>());
    }
    if !result.attributions.is_empty() {
        payload["attributions"] = serde_json::json!(result.attributions);
    }
    if !result.created_note_ids.is_empty() {
        payload["createdNoteIds"] = serde_json::json!(result.created_note_ids);
    }

    let mut serialized = serde_json::to_string(&payload).unwrap_or_default();
    if serialized.len() <= MAX_TOOL_RESULT_CHARS {
        return serialized;
    }
    // data を省略して再試行 (TS parity — 有効なJSONを保つ)
    if result.data.is_some() {
        payload["data"] = serde_json::json!("[omitted: tool result too large]");
        serialized = serde_json::to_string(&payload).unwrap_or_default();
        if serialized.len() <= MAX_TOOL_RESULT_CHARS {
            return serialized;
        }
    }
    let truncated: String = result.summary.chars().take(MAX_TOOL_RESULT_CHARS).collect();
    payload["summary"] = serde_json::json!(format!("{truncated}…[truncated]"));
    serde_json::to_string(&payload).unwrap_or_default()
}

impl CapabilityRuntime {
    pub fn new(
        registry: std::sync::Arc<CapabilityRegistry>,
        base_ctx: CapabilityExecutionContext,
        max_actions_per_turn: Option<usize>,
        allowed_risks: Option<Vec<CapabilityRisk>>,
    ) -> Self {
        Self {
            registry,
            base_ctx,
            // 0 は無制限。未設定は従来の既定 2 アクション/ターン
            action_limit: match max_actions_per_turn {
                Some(0) => None,
                Some(n) => Some(n),
                None => Some(2),
            },
            allowed_risks,
            action_count: std::sync::atomic::AtomicUsize::new(0),
            executed_keys: tokio::sync::Mutex::new(std::collections::HashSet::new()),
            artifacts: tokio::sync::Mutex::new(Vec::new()),
            attributions: tokio::sync::Mutex::new(Vec::new()),
        }
    }

    fn is_available(&self, capability: &Arc<dyn Capability>) -> bool {
        if capability.master_only() && !self.base_ctx.is_master {
            return false;
        }
        if capability.requires_master_user_id() && !self.base_ctx.is_verified_master_user_id {
            return false;
        }
        if let Some(risks) = &self.allowed_risks {
            if !risks.contains(&capability.risk()) {
                return false;
            }
        }
        true
    }

    /// 公開対象のツール定義 (TS getToolSpecs parity)
    pub async fn tool_specs(&self) -> Vec<Value> {
        let all = self.registry.list(None).await;
        all.iter()
            .filter(|c| self.is_available(c))
            .map(|c| {
                let mut desc = c.description().to_string();
                let examples = c.examples();
                if !examples.is_empty() {
                    desc = format!("{desc}\n例: {}", examples.join(" / "));
                }
                serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": c.name(),
                        "description": desc,
                        "parameters": c.parameters_schema(),
                    }
                })
            })
            .collect()
    }

    pub async fn has_tool(&self, name: &str) -> bool {
        match self.registry.get(name).await {
            Some(c) => self.is_available(&c),
            None => false,
        }
    }

    pub async fn get_artifacts(&self) -> Vec<CapabilityArtifact> {
        self.artifacts.lock().await.clone()
    }

    pub async fn get_attributions(&self) -> Vec<String> {
        self.attributions.lock().await.clone()
    }

    /// ツール呼び出しの実行 (TS execute parity) —
    /// 上限・引数検証・重複排除・結果フォーマットを行う
    pub async fn execute(&self, name: &str, arguments: &str) -> String {
        let Some(capability) = self.registry.get(name).await else {
            return format!("Error: module capability \"{name}\" is not available.");
        };
        if !self.is_available(&capability) {
            return format!("Error: module capability \"{name}\" is not available.");
        }
        if let Some(limit) = self.action_limit {
            if self.action_count.load(std::sync::atomic::Ordering::SeqCst) >= limit {
                return format!(
                    "Error: module capability action limit ({limit}) reached for this turn."
                );
            }
        }

        let args: Value = match serde_json::from_str(if arguments.is_empty() {
            "{}"
        } else {
            arguments
        }) {
            Ok(v) => v,
            Err(e) => {
                return format!(
                    "Error: {} arguments JSON parse failed: {}",
                    capability.name(),
                    e
                );
            }
        };
        if !args.is_object() {
            return format!(
                "Error: {} requires a JSON object argument.",
                capability.name()
            );
        }

        // TS parity — スキーマ検証は dedupe/カウント消費より前
        let validation_issues =
            validate_capability_arguments(&capability.parameters_schema(), &args);
        if !validation_issues.is_empty() {
            return format!(
                "Error: invalid {} arguments: {}",
                capability.name(),
                validation_issues.join("; ")
            );
        }

        let dedupe = format!(
            "{}:{}",
            capability.name(),
            canonical_args(&capability.dedupe_key(&args))
        );
        {
            let mut keys = self.executed_keys.lock().await;
            if keys.contains(&dedupe) {
                return "Error: the same module capability call was already executed in this turn. Use the existing result instead of repeating it.".to_string();
            }
            keys.insert(dedupe);
        }
        self.action_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        match capability.execute(&self.base_ctx, args).await {
            Ok(result) => {
                {
                    let mut artifacts = self.artifacts.lock().await;
                    for a in &result.artifacts {
                        if !artifacts.iter().any(|x| x.id == a.id) {
                            artifacts.push(a.clone());
                        }
                    }
                }
                {
                    let mut attributions = self.attributions.lock().await;
                    for a in &result.attributions {
                        if !attributions.contains(a) {
                            attributions.push(a.clone());
                        }
                    }
                }
                format_result(&result)
            }
            Err(e) => {
                tracing::warn!(capability = capability.name(), error = %e, "capability execution failed");
                format!("Error: {} execution failed.", capability.name())
            }
        }
    }
}

#[derive(Default)]
pub struct CapabilityRegistry {
    capabilities: RwLock<HashMap<String, Arc<dyn Capability>>>,
}

impl CapabilityRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn register(&self, capability: Arc<dyn Capability>) {
        let name = capability.name().to_string();
        self.capabilities.write().await.insert(name, capability);
    }

    pub async fn get(&self, name: &str) -> Option<Arc<dyn Capability>> {
        self.capabilities.read().await.get(name).cloned()
    }

    /// 公開対象の一覧。`allowed_risks` 指定時はその risk のみ。
    pub async fn list(&self, allowed_risks: Option<&[CapabilityRisk]>) -> Vec<Arc<dyn Capability>> {
        self.capabilities
            .read()
            .await
            .values()
            .filter(|c| allowed_risks.is_none_or(|risks| risks.contains(&c.risk())))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_required_and_type() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "minLength": 1, "maxLength": 5},
                "times": {"type": "integer", "minimum": 1, "maximum": 10},
            },
            "required": ["text"],
        });
        let issues = validate_capability_arguments(&schema, &serde_json::json!({}));
        assert!(issues.iter().any(|i| i == "arguments.text は必須です"));
        let issues = validate_capability_arguments(&schema, &serde_json::json!({"text": 3}));
        assert!(issues
            .iter()
            .any(|i| i == "arguments.text は string である必要があります"));
        let issues =
            validate_capability_arguments(&schema, &serde_json::json!({"text": "ok", "times": 20}));
        assert!(issues
            .iter()
            .any(|i| i.contains("10 以下である必要があります")));
        let issues =
            validate_capability_arguments(&schema, &serde_json::json!({"text": "abcdefg"}));
        assert!(issues
            .iter()
            .any(|i| i.contains("5 文字以下である必要があります")));
        let issues =
            validate_capability_arguments(&schema, &serde_json::json!({"text": "abc", "times": 3}));
        assert_eq!(issues, [] as [std::string::String; 0]);
    }

    #[test]
    fn validate_enum_and_nested() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "visibility": {"type": "string", "enum": ["public", "home", "followers"]},
                "arr": {"type": "array", "minItems": 1, "items": {"type": "string"}},
            },
        });
        let issues =
            validate_capability_arguments(&schema, &serde_json::json!({"visibility": "private"}));
        assert!(issues
            .iter()
            .any(|i| i.contains("のいずれかである必要があります")));
        let issues = validate_capability_arguments(&schema, &serde_json::json!({"arr": []}));
        assert!(issues
            .iter()
            .any(|i| i.contains("1 件以上である必要があります")));
        let issues = validate_capability_arguments(&schema, &serde_json::json!({"arr": [1]}));
        assert!(issues
            .iter()
            .any(|i| i.contains("arguments.arr[0] は string")));
    }

    #[test]
    fn validate_integer_accepts_float_zero() {
        // TS Number.isInteger(0.0) === true parity — 小数表記の整数は許容
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"minutes": {"type": "integer", "minimum": 0}},
        });
        let issues = validate_capability_arguments(
            &schema,
            &serde_json::json!({"minutes": 1, "seconds_dummy": 0}),
        );
        let _ = issues;
        let issues = validate_capability_arguments(&schema, &serde_json::json!({"minutes": 0.0}));
        assert!(issues.is_empty(), "0.0 should be valid integer: {issues:?}");
        // 真の小数は拒否
        let issues = validate_capability_arguments(&schema, &serde_json::json!({"minutes": 1.5}));
        assert_ne!(issues, [] as [std::string::String; 0]);
    }
}
