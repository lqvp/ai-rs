//! モジュール capability の実装群 (TS 版各モジュールの getModuleCapabilities parity)。
//! aichat のオーケストレーターが LLM ツールとして公開する。

use ai_core::capability::{
    Capability, CapabilityExecutionContext, CapabilityResult, CapabilityRisk,
};
use async_trait::async_trait;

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
        let times = args.get("times").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
        let sides = args.get("sides").and_then(|v| v.as_u64()).unwrap_or(6) as u32;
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
                .map(|r| r.to_string())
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
        let fresh = s
            .observed_at_ms
            .map(|ms| chrono::Utc::now().timestamp_millis() - ms < 6 * 3_600_000)
            .unwrap_or(false);
        if !fresh {
            return Ok(CapabilityResult::error(
                "最新の気圧データを取得できませんでした。",
            ));
        }
        let loc = s.spot.clone().unwrap_or_else(|| "設定地点".to_string());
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
            "locationName": s.spot,
            "delta3h": delta,
            "alerting": s.alerting.unwrap_or(false),
            "observedAtLocal": s.observed_at_local,
        }));
        Ok(r)
    }
}

/// 全 capability をレジストリへ登録する (TS ModuleCapabilityRegistry parity)
pub async fn register_all_capabilities(
    registry: &ai_core::capability::CapabilityRegistry,
    store: std::sync::Arc<ai_store::Store>,
) {
    use std::sync::Arc;
    registry.register(Arc::new(DiceCapability)).await;
    registry.register(Arc::new(FortuneCapability)).await;
    registry
        .register(Arc::new(KiatsuCapability { store }))
        .await;
}
