//! モジュール capability の実装群 (TS 版各モジュールの getModuleCapabilities parity)。
//! aichat のオーケストレーターが LLM ツールとして公開する。

/// TS typeof number parity — 小数表記の整数も読む共通ヘルパー
fn arg_u64(args: &serde_json::Value, key: &str) -> Option<u64> {
    let f = args.get(key).and_then(serde_json::Value::as_f64)?;
    // 負値や非有限値を `as u64` で巨大値に変換しない。
    if !f.is_finite() || f < 0.0 {
        return None;
    }
    Some(f.trunc() as u64)
}

use ai_core::capability::{
    Capability, CapabilityExecutionContext, CapabilityResult, CapabilityRisk,
};
use async_trait::async_trait;
use std::path::PathBuf;

/// dice_roll — nDm 形式のダイス (TS dice/index.ts parity)
pub struct DiceCapability;

#[async_trait]
impl Capability for DiceCapability {
    fn name(&self) -> &'static str {
        "dice_roll"
    }
    fn module_name(&self) -> &'static str {
        "dice"
    }
    fn risk(&self) -> CapabilityRisk {
        CapabilityRisk::Read
    }
    fn description(&self) -> &str {
        "nDm形式のダイスを振ります。timesは1〜10、sidesは2〜1000です。サイコロやダイスロールを求められたときだけ使ってください。"
    }
    fn examples(&self) -> Vec<String> {
        vec!["2d6振って".to_string(), "10面ダイスを3個振って".to_string()]
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "times": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 10,
                    "description": "振るダイスの個数",
                },
                "sides": {
                    "type": "integer",
                    "minimum": 2,
                    "maximum": 1000,
                    "description": "ダイスの面数",
                },
            },
            "required": ["times", "sides"],
        })
    }
    async fn execute(
        &self,
        _ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let times = arg_u64(&args, "times").unwrap_or(1) as u32;
        let sides = arg_u64(&args, "sides").unwrap_or(6) as u32;
        if !(1..=10).contains(&times) || !(2..=1000).contains(&sides) {
            return Ok(CapabilityResult::error(
                "ダイスの指定が不正です。timesは1〜10、sidesは2〜1000です。",
            ));
        }
        let spec = crate::dice::DiceSpec { times, sides };
        let results = crate::dice::roll_dice(spec);
        let total: u32 = results.iter().sum();
        let mut result = CapabilityResult::ok(format!(
            "{}d{}の出目は {} です。合計は{}です。",
            times,
            sides,
            results
                .iter()
                .map(std::string::ToString::to_string)
                .collect::<Vec<_>>()
                .join(" "),
            total
        ));
        result.data = Some(serde_json::json!({
            "times": times,
            "sides": sides,
            "results": results,
            "total": total,
        }));
        Ok(result)
    }
}

/// fortune_draw — 今日の運勢 (TS fortune/index.ts parity)
pub struct FortuneCapability;

#[async_trait]
impl Capability for FortuneCapability {
    fn name(&self) -> &'static str {
        "fortune_draw"
    }
    fn module_name(&self) -> &'static str {
        "fortune"
    }
    fn risk(&self) -> CapabilityRisk {
        CapabilityRisk::Read
    }
    fn description(&self) -> &str {
        "ユーザーの今日の運勢とラッキーアイテムを決定論的に占います。占い、おみくじ、運勢を求められたときだけ使ってください。"
    }
    fn examples(&self) -> Vec<String> {
        vec![
            "今日の運勢を占って".to_string(),
            "おみくじ引きたい".to_string(),
        ]
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {},
            "required": [],
        })
    }
    async fn execute(
        &self,
        ctx: &CapabilityExecutionContext,
        _args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let result = crate::fortune::draw_fortune(&ctx.user_id, ctx.friend_name.as_deref());
        let mut r = CapabilityResult::ok(format!(
            "今日の運勢は{}、ラッキーアイテムは{}です。",
            result.omikuji, result.lucky_item
        ));
        r.data = Some(serde_json::json!({
            "omikuji": result.omikuji,
            "luckyItem": result.lucky_item,
        }));
        Ok(r)
    }
}

/// timer_set — 単発タイマー (TS timer/index.ts parity)。
/// runtime の永続タイマー機構で実際にスケジュールする
pub struct TimerCapability {
    pub runtime: std::sync::Arc<ai_core::context::Runtime>,
}

#[async_trait]
impl Capability for TimerCapability {
    fn name(&self) -> &'static str {
        "timer_set"
    }
    fn module_name(&self) -> &'static str {
        "timer"
    }
    fn risk(&self) -> CapabilityRisk {
        CapabilityRisk::PrivateWrite
    }
    fn description(&self) -> &str {
        "指定時間後に本人へ通知する一回限りのタイマーを設定します。最大24時間です。リマインダやtodoではなく、単発の時間経過通知だけに使ってください。"
    }
    fn examples(&self) -> Vec<String> {
        vec![
            "10分後に起こして".to_string(),
            "1時間30分後に教えて".to_string(),
        ]
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "hours": {"type": "integer", "minimum": 0, "maximum": 24, "description": "時間。省略時0"},
                "minutes": {"type": "integer", "minimum": 0, "maximum": 1440, "description": "分。省略時0"},
                "seconds": {"type": "integer", "minimum": 0, "maximum": 86400, "description": "秒。省略時0"},
            },
            "required": [],
        })
    }
    fn dedupe_key(&self, args: &serde_json::Value) -> serde_json::Value {
        // durationMs 正規化 (TS getDedupeKey parity)
        // TS typeof args.x === 'number' parity — 0.0 のような小数表記も整数として読む
        let num = |k: &str| arg_u64(args, k).unwrap_or(0);
        match crate::timer::create_timer_spec(num("seconds"), num("minutes"), num("hours")) {
            Some(spec) => serde_json::json!({"durationMs": spec.ms}),
            None => args.clone(),
        }
    }
    async fn execute(
        &self,
        ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let num = |k: &str| arg_u64(&args, k).unwrap_or(0);
        let Some(spec) =
            crate::timer::create_timer_spec(num("seconds"), num("minutes"), num("hours"))
        else {
            return Ok(CapabilityResult::error(
                "タイマー時間が不正です。1秒以上24時間以内で指定する必要があります。",
            ));
        };
        // TS scheduleTimer parity — メンション経路と同じ永続タイマーペイロード
        let persisted = self
            .runtime
            .set_timeout_with_persistence(
                "timer",
                std::time::Duration::from_millis(spec.ms),
                Some(serde_json::json!({
                    "isChat": ctx.is_chat,
                    "msgId": ctx.msg_id,
                    "userId": ctx.user_id,
                    "time": spec.label,
                    "visibility": ctx.visibility,
                    "visibleUserIds": ctx.visible_user_ids,
                })),
            )
            .await;
        if !persisted {
            return Ok(CapabilityResult::error(
                "タイマーの保存に失敗しました。時間をおいて再度お試しください。",
            ));
        }
        let mut result = CapabilityResult::ok(format!(
            "{}後に通知するタイマーを設定しました。",
            spec.label
        ));
        result.data = Some(serde_json::json!({
            "durationMs": spec.ms,
            "durationLabel": spec.label,
            "target": if ctx.is_chat { "chat" } else { "note_reply" },
        }));
        Ok(result)
    }
}

/// weather_get_forecast — 天気予報 (TS weather/index.ts parity)
pub struct WeatherCapability {
    pub default_place: String,
}

#[async_trait]
impl Capability for WeatherCapability {
    fn name(&self) -> &'static str {
        "weather_get_forecast"
    }
    fn module_name(&self) -> &'static str {
        "weather"
    }
    fn risk(&self) -> CapabilityRisk {
        CapabilityRisk::Read
    }
    fn description(&self) -> &str {
        "指定地点の今日・明日・明後日の天気、気温、降水確率をOpen-Meteoから取得します。天気や気温を尋ねられたときだけ使ってください。地点省略時は設定済みの既定地点を使います。"
    }
    fn examples(&self) -> Vec<String> {
        vec![
            "明日の高崎の天気を教えて".to_string(),
            "東京の今日の天気は？".to_string(),
        ]
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "day": {
                    "type": "string",
                    "enum": ["今日", "明日", "明後日"],
                    "description": "対象日。省略時は今日",
                },
                "place": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 100,
                    "description": "日本国内の地点名。省略時はbot設定の既定地点",
                },
            },
            "required": [],
        })
    }
    async fn execute(
        &self,
        _ctx: &CapabilityExecutionContext,
        args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let day = args.get("day").and_then(|v| v.as_str()).unwrap_or("今日");
        let day = match day {
            "明日" | "あした" => "明日",
            "明後日" | "あさって" => "明後日",
            _ => "今日",
        };
        let place = args
            .get("place")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || self.default_place.clone(),
                std::string::ToString::to_string,
            );

        match crate::weather::WeatherModule::lookup(&place, day).await {
            crate::weather::Lookup::NotFound => {
                let mut r =
                    CapabilityResult::error(format!("地点「{place}」が見つかりませんでした。"));
                r.data = Some(serde_json::json!({"place": place}));
                Ok(r)
            }
            crate::weather::Lookup::Error => {
                let mut r = CapabilityResult::error("天気予報の取得に失敗しました。");
                r.data = Some(serde_json::json!({"place": place, "day": day}));
                Ok(r)
            }
            crate::weather::Lookup::Ok { location, forecast } => {
                let mut r = CapabilityResult::ok(crate::weather::summarize_forecast(
                    &location.name,
                    &forecast,
                ));
                r.attributions
                    .push(crate::weather::OPEN_METEO_ATTRIBUTION.to_string());
                r.data = Some(serde_json::json!({
                    "location": location.name,
                    "date": forecast.date,
                    "dateLabel": forecast.date_label,
                }));
                Ok(r)
            }
        }
    }
}

/// kiatsu_status — 気圧状態 (TS kiatsu/index.ts parity)。
/// 定期監視が module data に永続化した最新スナップショットを返す
pub struct KiatsuCapability {
    pub store: std::sync::Arc<ai_store::Store>,
}

#[async_trait]
impl Capability for KiatsuCapability {
    fn name(&self) -> &'static str {
        "kiatsu_status"
    }
    fn module_name(&self) -> &'static str {
        "kiatsu"
    }
    fn risk(&self) -> CapabilityRisk {
        CapabilityRisk::Read
    }
    fn description(&self) -> &str {
        "現在の気圧変化（3時間変化量 ΔP hPa）と低気圧警報状態を取得します。頭痛・だるさ・気圧の話題が出たときに使ってください。"
    }
    fn examples(&self) -> Vec<String> {
        vec!["今の気圧どう？".to_string(), "低気圧きてる？".to_string()]
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {},
        })
    }
    async fn execute(
        &self,
        _ctx: &CapabilityExecutionContext,
        _args: serde_json::Value,
    ) -> anyhow::Result<CapabilityResult> {
        let summary: Option<crate::kiatsu::KiatsuPressureSummary> =
            self.store.get_module_data("kiatsu").await.ok().flatten();
        let Some(s) = summary else {
            return Ok(CapabilityResult::error(
                "気圧監視モジュールのデータがまだありません。",
            ));
        };
        let Some(delta) = s.latest_delta3h else {
            return Ok(CapabilityResult::error(
                "最新の気圧データを取得できませんでした。",
            ));
        };
        // 鮮度チェック (TS isSnapshotFresh parity — 6時間以内)
        let fresh = s.observed_at_ms.is_some_and(|ms| {
            let diff = chrono::Utc::now().timestamp_millis() - ms;
            // 未来日時は負値になり常に fresh 扱いになるため両側を検査する
            (0..6 * 3_600_000).contains(&diff)
        });
        if !fresh {
            return Ok(CapabilityResult::error(
                "最新の気圧データを取得できませんでした。",
            ));
        }
        let loc = s
            .location_name
            .clone()
            .unwrap_or_else(|| "設定地点".to_string());
        let delta_text = format!("{}{:.1}hPa", if delta >= 0.0 { "+" } else { "" }, delta);
        let alert_text = if s.alerting.unwrap_or(false) {
            "低気圧注意・急降下中"
        } else {
            "通常範囲"
        };
        let observed = s
            .observed_at_local
            .clone()
            .unwrap_or_else(|| "不明".to_string());
        let mut r = CapabilityResult::ok(format!(
            "{loc}の直近3時間気圧変化は {delta_text}（{alert_text}、観測: {observed}）です。"
        ));
        r.data = Some(serde_json::json!({
            "locationName": s.location_name,
            "delta3h": delta,
            "alerting": s.alerting.unwrap_or(false),
            "observedAtLocal": s.observed_at_local,
        }));
        Ok(r)
    }
}

/// 全 capability をレジストリへ登録する (TS ModuleCapabilityRegistry parity)
/// 全 capability を runtime の共有レジストリへ登録する。
/// dice/fortune/timer/weather/kiatsu — TS 各モジュールの getModuleCapabilities parity
pub async fn register_all_capabilities(
    runtime: std::sync::Arc<ai_core::context::Runtime>,
    default_weather_place: String,
    server_host: String,
    bot_user_id: String,
    pending_confirmations: std::sync::Arc<
        crate::misskey_actions::pending_confirmations::PendingConfirmations,
    >,
) {
    use std::sync::Arc;
    let registry = &runtime.capabilities;
    registry.register(Arc::new(DiceCapability)).await;
    registry.register(Arc::new(FortuneCapability)).await;
    registry
        .register(Arc::new(TimerCapability {
            runtime: runtime.clone(),
        }))
        .await;
    registry
        .register(Arc::new(KiatsuCapability {
            store: std::sync::Arc::new(runtime.store.clone()),
        }))
        .await;
    registry
        .register(Arc::new(WeatherCapability {
            default_place: default_weather_place,
        }))
        .await;

    // misskey-actions write capability 群 (TS misskey-actions/index.ts parity)
    use crate::misskey_action_capabilities as mac;
    let ledger = Arc::new(crate::misskey_actions::action_ledger::ActionLedger::new(
        PathBuf::from(&runtime.config.bot.memory_dir).join("aichat-action-ledger.json"),
    ));
    let deps = mac::MisskeyActionDeps {
        api: runtime.api.clone(),
        server_host: server_host.clone(),
        pending: pending_confirmations,
        bot_user_id,
        ledger,
    };
    registry
        .register(Arc::new(mac::FollowUserCapability {
            deps: deps.clone(),
            follow: true,
        }))
        .await;
    registry
        .register(Arc::new(mac::FollowUserCapability {
            deps: deps.clone(),
            follow: false,
        }))
        .await;
    registry
        .register(Arc::new(mac::CreateNoteCapability { deps: deps.clone() }))
        .await;
    registry
        .register(Arc::new(mac::UploadFileCapability { deps: deps.clone() }))
        .await;
    registry
        .register(Arc::new(mac::DeleteNoteCapability { deps: deps.clone() }))
        .await;
    registry
        .register(Arc::new(mac::RenoteCapability { deps: deps.clone() }))
        .await;
    registry
        .register(Arc::new(mac::UnrenoteCapability { deps: deps.clone() }))
        .await;
    registry
        .register(Arc::new(mac::ReactCapability { deps: deps.clone() }))
        .await;
    registry
        .register(Arc::new(mac::UnreactCapability { deps }))
        .await;
}
