//! earthquake_warning モジュール。TS 版 `src/modules/earthquake_warning/` の移植。
//!
//! Wolfx (jma_eew/jma_eqlist/jma_tsunami/jma_special_eq) + P2PQuake + 気象庁XML
//! の計6経路から地震/津波情報を受けて投稿する。EEW/津波の状態機械・
//! イベントライフサイクル・重複排除はTS parity。震度速報と震源・震度情報は
//! ユーザー指定により返信ツリーへ繋がず、P2P画像付き独立ノートを正本とする。
//!
//! TS 版はチャネルごとに Promise チェーンで直列化していたが、Rust 版は
//! 全状態を1つの tokio Mutex で保持する。TS より強い直列化だが、
//! 地震情報は低頻度なため実害はなく、イベント間の状態不整合は防げる。

pub mod arrival;
pub mod format;
pub mod jma_xml;
pub mod kyoshin;
pub mod kyoshin_detect;
pub mod render;
pub mod socket;
pub mod types;
pub mod validation;

use ai_core::{InstallOutcome, MentionResult, Message, Module, ModuleContext};
use async_trait::async_trait;
use format::{
    append_source_footer, generate_earthquake_info_message, generate_earthquake_message,
    generate_p2p_quake_earthquake_info_message, generate_tsunami_message,
    generate_wolfx_special_eq_message, generate_wolfx_tsunami_message, get_earthquake_magnitude,
    parse_jst_date_time, WOLFX_SOURCE_FOOTER,
};
use jma_xml::{
    format_jma_xml_supplement_message, is_jma_xml_supplemental_report, parse_jma_xml_feed,
    parse_jma_xml_report, JmaXmlFeedEntry, JmaXmlReport,
};
use serde::{Deserialize, Serialize};
use socket::{spawn_managed_socket, HeartbeatOptions, ManagedSocketOptions, SocketEvent};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::Mutex;
use types::{
    P2PEarthquake, P2PHypocenter, P2PQuakeEarthquakeData, P2PQuakeTsunamiData, WolfxEarthquakeData,
    WolfxEarthquakeListEntry, WolfxSpecialEqData, WolfxTsunamiData,
};
use validation::{
    earthquake_info_signature, earthquake_minute_location_key, extract_earthquake_list_entries,
    is_reportable_wolfx_tsunami, is_trusted_wolfx_tsunami, normalize_p2p_id_fields,
    should_report_earthquake, should_report_earthquake_info, should_report_p2p_quake_earthquake,
    validate_earthquake_data, validate_p2p_quake_earthquake_data, validate_tsunami_data,
    validate_wolfx_tsunami_data, wolfx_tsunami_event_key, wolfx_tsunami_signature, ReportThreshold,
};

const STALE_NEW_EVENT_MS: i64 = 10 * 60 * 1000;
const TERMINAL_EVENT_TTL_MS: i64 = 60 * 60 * 1000;
const ACTIVE_EVENT_TTL_MS: i64 = 2 * 60 * 60 * 1000;
const EARTHQUAKE_INFO_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Wolfx のテキスト fallback までの猶予。通常は数秒以内に届く P2P の
/// 画像付き投稿を優先し、P2P 欠損時だけ遅れて Wolfx を投げる。
const WOLFX_INFO_FALLBACK_DELAY_MS: u64 = 30_000;
/// 再起動時に未投稿の fallback を再予約する猶予。古いイベントの再投稿を避ける
const WOLFX_INFO_FALLBACK_RESUME_WINDOW_MS: i64 = WOLFX_INFO_FALLBACK_DELAY_MS as i64 * 10;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EarthquakeEvent {
    #[serde(rename = "eventId", default)]
    pub event_id: String,
    #[serde(rename = "initialPostId", default)]
    pub initial_post_id: String,
    #[serde(rename = "latestPostId", default)]
    pub latest_post_id: String,
    #[serde(rename = "lastUpdate", default)]
    pub last_update: i64,
    #[serde(rename = "reportCount", default)]
    pub report_count: i64,
    #[serde(rename = "lastSerial", default)]
    pub last_serial: f64,
    #[serde(rename = "isFinal", default)]
    pub is_final: bool,
    #[serde(rename = "isCancel", default)]
    pub is_cancel: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EarthquakeInfoEvent {
    #[serde(rename = "eventId", default)]
    pub event_id: String,
    #[serde(default)]
    pub signature: String,
    #[serde(rename = "initialPostId")]
    pub initial_post_id: Option<String>,
    #[serde(rename = "lastUpdate", default)]
    pub last_update: i64,
    #[serde(rename = "suppressedByDetail", default)]
    pub suppressed_by_detail: bool,
    /// 投稿前の Wolfx fallback signature。再起動時の再予約判定にだけ使う
    #[serde(rename = "fallbackPendingSignature", default)]
    pub fallback_pending_signature: Option<String>,
    /// 震源・震度情報の発生分+震源地キー。同分同震源の衝突検出に使う
    #[serde(rename = "detailKey", default)]
    pub detail_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WolfxTsunamiEvent {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub signature: String,
    #[serde(rename = "initialPostId")]
    pub initial_post_id: Option<String>,
    #[serde(rename = "latestPostId")]
    pub latest_post_id: Option<String>,
    #[serde(rename = "lastUpdate", default)]
    pub last_update: i64,
    #[serde(default)]
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WolfxSpecialEqEvent {
    #[serde(default)]
    pub product: String,
    #[serde(default)]
    pub signature: String,
    #[serde(rename = "initialPostId")]
    pub initial_post_id: Option<String>,
    #[serde(rename = "latestPostId")]
    pub latest_post_id: Option<String>,
    #[serde(rename = "lastUpdate", default)]
    pub last_update: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PendingJmaXmlEntry {
    pub entry_json: serde_json::Value,
    pub report_json: serde_json::Value,
    #[serde(rename = "firstAttempt", default)]
    pub first_attempt: i64,
    #[serde(rename = "lastAttempt", default)]
    pub last_attempt: i64,
}

/// 永続化される状態 (TS EarthquakeWarningData parity)。
/// WolfxEarthquakeData は Serialize 非対応のため raw JSON で保持する
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PersistedData {
    #[serde(rename = "activeEvents", default)]
    active_events: HashMap<String, EarthquakeEvent>,
    #[serde(rename = "lastEarthquakeData", default)]
    last_earthquake_data: HashMap<String, serde_json::Value>,
    #[serde(rename = "processedTsunamiIds", default)]
    processed_tsunami_ids: HashMap<String, i64>,
    #[serde(rename = "processedEarthquakeIds", default)]
    processed_earthquake_ids: HashMap<String, i64>,
    /// 震度速報 (ScalePrompt) 専用の処理済み ID。
    /// DetailScale と ID を共有するため、detail 側の `processed_earthquake_ids`
    /// と分けないと速報の後に詳細投稿が抑止されてしまう。
    #[serde(rename = "processedScalepromptIds", default)]
    processed_scaleprompt_ids: HashMap<String, i64>,
    #[serde(rename = "detailedEarthquakeKeys", default)]
    detailed_earthquake_keys: HashMap<String, i64>,
    #[serde(rename = "earthquakeInfoEvents", default)]
    earthquake_info_events: HashMap<String, EarthquakeInfoEvent>,
    #[serde(rename = "wolfxTsunamiEvents", default)]
    wolfx_tsunami_events: HashMap<String, WolfxTsunamiEvent>,
    #[serde(rename = "wolfxSpecialEqEvents", default)]
    wolfx_special_eq_events: HashMap<String, WolfxSpecialEqEvent>,
    #[serde(rename = "detailedEarthquakePosts", default)]
    detailed_earthquake_posts: HashMap<String, String>,
    /// P2P 由来で投稿済みの地震情報キー。Wolfx fallback の抑止に使う。
    /// Wolfx 側の投稿とは混ぜない (従来 detailedEarthquakePosts を共有すると
    /// テキスト fallback が画像付き投稿済みと誤認する)
    #[serde(rename = "p2pInfoPostedKeys", default)]
    p2p_info_posted_keys: HashMap<String, i64>,
    /// 震度速報の投稿記録 (key = 発生時刻の分までの数字列)。
    /// 同じ分に別々の地震が起きうるため Vec で保持し区域照合で区別する。
    /// 投稿自体は独立ノートだが、Wolfx fallback 抑止と発生時刻照合に使う
    #[serde(rename = "scalepromptPosts", default)]
    scaleprompt_posts: HashMap<String, Vec<ScalepromptPost>>,
    /// 報文ごとの描画済み画像ファイル (key = "発生時刻分|kind|識別子|発表時刻秒")。
    /// 同一報文の再送では再描画・再アップロードせず同じ drive file を再利用する
    #[serde(rename = "quakeRenderedFiles", default)]
    quake_rendered_files: HashMap<String, RenderedQuakeFile>,
    #[serde(rename = "processedJmaXmlIds", default)]
    processed_jma_xml_ids: HashMap<String, i64>,
    #[serde(rename = "pendingJmaXmlEntries", default)]
    pending_jma_xml_entries: HashMap<String, PendingJmaXmlEntry>,
}

impl PersistedData {
    /// 震度速報の check-and-claim。既に処理済みなら false。
    fn claim_scaleprompt(&mut self, id: &str, now: i64) -> bool {
        if self.processed_scaleprompt_ids.contains_key(id) {
            return false;
        }
        self.processed_scaleprompt_ids.insert(id.to_string(), now);
        true
    }

    /// 投稿失敗時に速報の claim を戻し、再送でのリトライを許可する。
    fn release_scaleprompt(&mut self, id: &str) {
        self.processed_scaleprompt_ids.remove(id);
    }
}

/// 揮発状態を含む全体 (TS のフィールド群 parity)
#[derive(Default)]
struct EqState {
    persisted: PersistedData,
    failed_jma_xml_ids: HashMap<String, i64>,
    wolfx_tsunami_skip_log_signatures: HashMap<String, String>,
    wolfx_tsunami_started_at: i64,
    wolfx_tsunami_trusted_until: i64,
    has_wolfx_special_eq_baseline: bool,
    has_earthquake_info_baseline: bool,
    /// eventId+title ごとの Wolfx fallback 予約世代。古い遅延投稿を無効化する
    wolfx_info_fallback_generations: HashMap<String, u64>,
    /// eventId ごとの最新の地震情報 signature 順序。古い投稿成功で新しい状態を上書きしない
    wolfx_info_fallback_sequences: HashMap<String, u64>,
}

/// 描画済み地震マップ画像 (同一地震内で再利用)
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct RenderedQuakeFile {
    pub file_id: String,
    pub rendered_at: i64,
}

/// 画像生成パイプラインの計測結果 (perf リプライ用)
#[derive(Debug, Clone, Default)]
pub struct RenderPerf {
    pub render_ms: Option<u64>,
    pub upload_ms: Option<u64>,
    pub cache_hit: bool,
}

/// 震度速報の投稿記録 (TS parity なし — renderer 拡張)
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ScalepromptPost {
    pub post_id: String,
    pub posted_at: i64,
    /// 発生時刻 (P2P earthquake.time — DetailScale の文脈判定に使う)
    #[serde(default)]
    pub occurrence_time: String,
    /// 震度速報に含まれた細分区域名のリスト (照合の補助)
    #[serde(default)]
    pub areas: Vec<String>,
}

pub struct EarthquakeWarningModule {
    state: Arc<Mutex<EqState>>,
}

impl EarthquakeWarningModule {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(Mutex::new(EqState::default())),
        })
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn report_threshold(ctx: &ModuleContext) -> ReportThreshold {
    ReportThreshold {
        min_intensity: ctx
            .runtime
            .config
            .earthquake_warning_section()
            .and_then(|k| k.min_intensity_threshold)
            .unwrap_or(3),
        min_magnitude_for_weak: ctx
            .runtime
            .config
            .earthquake_warning_section()
            .and_then(|k| k.min_magnitude_for_weak)
            .unwrap_or(4.0),
    }
}

fn user_agent_http(ctx: &ModuleContext) -> String {
    ctx.runtime
        .config
        .bot
        .user_agent
        .as_ref()
        .and_then(|u| u.http.clone())
        .unwrap_or_else(|| "Misskey-Ai-Bot(https://github.com/lqvp/ai)".to_string())
}

fn user_agent_ws(ctx: &ModuleContext) -> Option<String> {
    ctx.runtime
        .config
        .bot
        .user_agent
        .as_ref()
        .and_then(|u| u.websocket.clone())
}

async fn post_note(
    ctx: &ModuleContext,
    text: &str,
    reply_id: Option<String>,
) -> Result<String, String> {
    post_note_with_file(ctx, text, reply_id, None).await
}

async fn post_note_with_file(
    ctx: &ModuleContext,
    text: &str,
    reply_id: Option<String>,
    file_id: Option<String>,
) -> Result<String, String> {
    ctx.runtime
        .api
        .create_note(ai_misskey::CreateNote {
            text: Some(text.to_string()),
            reply_id,
            file_ids: file_id.map(|f| vec![f]),
            ..Default::default()
        })
        .await
        .map(|n| n.id)
        .map_err(|e| e.to_string())
}

/// 計測値を home+localOnly の独立リプライとして投稿する。
/// 地震の続報チェインとは無関係の情報ノイズなので公開範囲を絞り、
/// チェイン対象にもしない (ユーザーの指定仕様)
/// 計測リプライは情報ノイズなので投げっぱなしにする — 応答待ち (最悪30s) で
/// EEW 受信ループの続報・取消処理が遅延するのを防ぐ (レビュー指摘)
fn spawn_perf_stats(
    ctx: &ModuleContext,
    reply_to: String,
    kind: &'static str,
    perf: RenderPerf,
    post_ms: u64,
    total_ms: u64,
) {
    let enabled = ctx
        .runtime
        .config
        .earthquake_warning_section()
        .and_then(|k| k.perf_stats_enabled)
        .unwrap_or(true);
    if !enabled {
        return;
    }
    let ctx = ctx.clone();
    tokio::spawn(async move {
        post_perf_stats(&ctx, &reply_to, kind, &perf, post_ms, total_ms).await;
    });
}

async fn post_perf_stats(
    ctx: &ModuleContext,
    reply_to: &str,
    kind: &str,
    perf: &RenderPerf,
    post_ms: u64,
    total_ms: u64,
) {
    let render_part = if perf.cache_hit {
        "cache".to_string()
    } else {
        perf.render_ms
            .map_or_else(|| "-".to_string(), |v| format!("{v}ms"))
    };
    let upload_part = if perf.cache_hit {
        "cache".to_string()
    } else {
        perf.upload_ms
            .map_or_else(|| "-".to_string(), |v| format!("{v}ms"))
    };
    let text = format!(
        "**【計測】** {kind}\nrender: {render_part} / upload: {upload_part} / post+保存: {post_ms}ms / 合計: {total_ms}ms"
    );
    let result = ctx
        .runtime
        .api
        .create_note(ai_misskey::CreateNote {
            text: Some(text),
            visibility: Some("home".to_string()),
            local_only: Some(true),
            reply_id: Some(reply_to.to_string()),
            ..Default::default()
        })
        .await;
    if let Err(e) = result {
        tracing::warn!(error = %e, "earthquake: perf stats post failed");
    }
}

/// 画像A (震源・震度情報マップ) — 同一報文では描画済みファイルを再利用する。
/// 独立ノートでは画像もその報文時点の内容である必要があるため、訂正・続報では
/// issue.time をキーに含めて描き直す
async fn render_and_upload_quake_map(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    data: &P2PQuakeEarthquakeData,
) -> (Option<String>, RenderPerf) {
    let enabled = ctx
        .runtime
        .config
        .earthquake_warning_section()
        .and_then(|k| k.image_enabled)
        .unwrap_or(true);
    if !enabled {
        return (None, RenderPerf::default());
    }
    // 同分の別地震と区別するため震源地もキーに含める。
    // 訂正・続報は独立ノートの本文と画像を一致させるため issue 時刻まで見る
    let cache_key = detail_image_cache_key(data);
    if let Some(key) = &cache_key {
        let st = state.lock().await;
        if let Some(cached) = st.persisted.quake_rendered_files.get(key) {
            tracing::info!("earthquake: image cache hit");
            return (
                Some(cached.file_id.clone()),
                RenderPerf {
                    cache_hit: true,
                    ..Default::default()
                },
            );
        }
    }
    let render_start = std::time::Instant::now();
    let Some(png) = render::render_quake_map(data) else {
        return (None, RenderPerf::default());
    };
    let render_ms = render_start.elapsed().as_millis();
    let upload_start = std::time::Instant::now();
    match ctx
        .runtime
        .api
        .upload_drive_file(png, "earthquake.png", "image/png")
        .await
    {
        Ok(file) => {
            tracing::info!(
                render_ms = render_ms as u64,
                upload_ms = upload_start.elapsed().as_millis() as u64,
                kind = "detail",
                "earthquake: image timing"
            );
            if let Some(key) = &cache_key {
                let mut st = state.lock().await;
                st.persisted.quake_rendered_files.insert(
                    key.clone(),
                    RenderedQuakeFile {
                        file_id: file.id.clone(),
                        rendered_at: now_ms(),
                    },
                );
                // ここで persist しない — 投稿成功時の永続化に載せる
                // (先に保存すると未投稿の報告が処理済みとして残る)
            }
            (
                Some(file.id.clone()),
                RenderPerf {
                    render_ms: Some(render_ms as u64),
                    upload_ms: Some(upload_start.elapsed().as_millis() as u64),
                    cache_hit: false,
                },
            )
        }
        Err(e) => {
            tracing::warn!(error = %e, "earthquake: image upload failed");
            (None, RenderPerf::default())
        }
    }
}

/// 画像C (EEW 波到達予測マップ) を描画してアップロードする。
/// キャッシュは持たない — 初報1回限りの使い切りで再利用の機会がないため
async fn render_and_upload_eew_arrival_map(
    ctx: &ModuleContext,
    data: &WolfxEarthquakeData,
) -> (Option<String>, RenderPerf) {
    let enabled = ctx
        .runtime
        .config
        .earthquake_warning_section()
        .and_then(|k| k.image_enabled)
        .unwrap_or(true);
    if !enabled {
        return (None, RenderPerf::default());
    }
    // 強震モニタのオーバーレイは個人利用専用ゲート。
    // 連合を切断した個人 bot でのみ有効化すること (NIED 利用条件)
    let kyoshin_enabled = ctx
        .runtime
        .config
        .earthquake_warning_section()
        .and_then(|k| k.kyoshin_enabled)
        .unwrap_or(false);
    // 初報の速報性が最優先: 取得ループ全体に 3 秒の総デッドラインをかける。
    // 各試行 2.5 秒 × 6 回だと最悪 15 秒遅延しうる (レビュー指摘)
    let kyoshin_samples = if kyoshin_enabled {
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            kyoshin::fetch_realtime_intensities(6),
        )
        .await
        .unwrap_or(None)
    } else {
        None
    };

    let render_start = std::time::Instant::now();
    let Some(png) = arrival::render_eew_arrival_map(data, now_ms(), kyoshin_samples.as_deref())
    else {
        return (None, RenderPerf::default());
    };
    let render_ms = render_start.elapsed().as_millis();
    let upload_start = std::time::Instant::now();
    // EEW は秒を争うので、アップロードが病理的に遅い場合は画像を諦めて
    // 本文だけでも速やかに投稿する (レビュー指摘: 30s タイムアウト待ちの遅延)
    let upload = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        ctx.runtime
            .api
            .upload_drive_file(png, "eew_arrival.png", "image/png"),
    )
    .await;
    match upload {
        Err(_) => {
            tracing::warn!("earthquake: eew arrival image upload timed out");
            (None, RenderPerf::default())
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "earthquake: eew arrival image upload failed");
            (None, RenderPerf::default())
        }
        Ok(Ok(file)) => {
            tracing::info!(
                render_ms = render_ms as u64,
                upload_ms = upload_start.elapsed().as_millis() as u64,
                kind = "eew_arrival",
                "earthquake: image timing"
            );
            (
                Some(file.id),
                RenderPerf {
                    render_ms: Some(render_ms as u64),
                    upload_ms: Some(upload_start.elapsed().as_millis() as u64),
                    cache_hit: false,
                },
            )
        }
    }
}

async fn persist_state(ctx: &ModuleContext, state: &EqState) {
    if let Err(e) = ctx
        .runtime
        .store
        .set_module_data("earthquake_warning", &state.persisted)
        .await
    {
        tracing::warn!(error = %e, "earthquake: failed to persist state");
    }
}

async fn restore_state(ctx: &ModuleContext, state: &Arc<Mutex<EqState>>) {
    let data: Option<PersistedData> = ctx
        .runtime
        .store
        .get_module_data("earthquake_warning")
        .await
        .ok()
        .flatten();
    if let Some(data) = data {
        state.lock().await.persisted = data;
    }
}

fn socket_options(ctx: &ModuleContext, url: String, label: &str) -> ManagedSocketOptions {
    ManagedSocketOptions {
        url,
        label: label.to_string(),
        user_agent: user_agent_ws(ctx),
        max_reconnect_attempts: ctx
            .runtime
            .config
            .earthquake_warning_section()
            .and_then(|k| k.websocket_reconnect_max_attempts)
            .map_or(10, |v| v as u32),
        reconnect_delay_ms: ctx
            .runtime
            .config
            .earthquake_warning_section()
            .and_then(|k| k.websocket_reconnect_delay)
            .map_or(5000, |v| v as u64),
        max_reconnect_delay_ms: ctx
            .runtime
            .config
            .earthquake_warning_section()
            .and_then(|k| k.max_reconnect_delay)
            .map_or(300_000, |v| v as u64),
        heartbeat: Some(HeartbeatOptions {
            interval_ms: ctx
                .runtime
                .config
                .earthquake_warning_section()
                .and_then(|k| k.heartbeat_interval_ms)
                .map_or(60_000, |v| v as u64),
            timeout_ms: ctx
                .runtime
                .config
                .earthquake_warning_section()
                .and_then(|k| k.heartbeat_timeout_ms)
                .map_or(120_000, |v| v as u64),
        }),
    }
}

fn is_heartbeat(v: &serde_json::Value) -> bool {
    v.get("type").and_then(|t| t.as_str()) == Some("heartbeat")
}

// ===== EEW (jma_eew) ハンドラ =====

fn is_stale_new_event(data: &WolfxEarthquakeData) -> bool {
    let Some(announced) = parse_jst_date_time(&data.announced_time) else {
        return false;
    };
    now_ms() - announced.timestamp_millis() > STALE_NEW_EVENT_MS
}

async fn process_new_earthquake(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    data: &WolfxEarthquakeData,
) {
    let message = generate_earthquake_message(data, true);
    let final_message = if data.is_final {
        format!("【最終報】\n{message}")
    } else {
        message
    };

    // 波到達予測マップ (画像C): EEW の震源・発生時刻から物理計算で推定する。
    // 初報のみ添付 — 続報で何度も描画・投稿するほどの情報追加はない
    let started = std::time::Instant::now();
    let (file_id, perf) = render_and_upload_eew_arrival_map(ctx, data).await;
    let has_image = file_id.is_some();

    let post_start = std::time::Instant::now();
    match post_note_with_file(ctx, &final_message, None, file_id).await {
        Ok(post_id) => {
            let post_ms = post_start.elapsed().as_millis() as u64;
            let total_ms = started.elapsed().as_millis() as u64;
            let mut st = state.lock().await;
            st.persisted.last_earthquake_data.insert(
                data.event_id.clone(),
                serde_json::to_value(data).unwrap_or_default(),
            );
            st.persisted.active_events.insert(
                data.event_id.clone(),
                EarthquakeEvent {
                    event_id: data.event_id.clone(),
                    initial_post_id: post_id.clone(),
                    latest_post_id: post_id.clone(),
                    last_update: now_ms(),
                    report_count: 1,
                    last_serial: data.serial,
                    is_final: data.is_final,
                    is_cancel: data.is_cancel,
                },
            );
            persist_state(ctx, &st).await;
            tracing::info!(hypocenter = %data.hypocenter, "earthquake: new report posted");
            drop(st);
            // 計測リプライ (独立 — チェイン対象にしない)。画像がある場合のみ
            // (震度速報と同じユーザー仕様)
            if has_image {
                spawn_perf_stats(
                    ctx,
                    post_id.clone(),
                    "EEW波到達予測マップ",
                    perf,
                    post_ms,
                    total_ms,
                );
            }
        }
        Err(e) => {
            // 初期投稿失敗時はプレースホルダを除去 (TS parity)
            let mut st = state.lock().await;
            st.persisted.active_events.remove(&data.event_id);
            persist_state(ctx, &st).await;
            tracing::warn!(error = %e, "earthquake: initial post failed");
        }
    }
}

async fn process_update_report(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    data: &WolfxEarthquakeData,
    existing: &EarthquakeEvent,
) {
    let report_number = existing.report_count + 1;
    let message = format!(
        "【続報 #{report_number}】\n{}",
        generate_earthquake_message(data, false)
    );
    let reply_id = if !existing.latest_post_id.is_empty() {
        Some(existing.latest_post_id.clone())
    } else if !existing.initial_post_id.is_empty() {
        Some(existing.initial_post_id.clone())
    } else {
        None
    };

    match post_note(ctx, &message, reply_id).await {
        Ok(post_id) => {
            let mut st = state.lock().await;
            st.persisted.last_earthquake_data.insert(
                data.event_id.clone(),
                serde_json::to_value(data).unwrap_or_default(),
            );
            if let Some(event) = st.persisted.active_events.get_mut(&data.event_id) {
                event.latest_post_id = post_id;
                event.last_update = now_ms();
                event.report_count = report_number;
                event.last_serial = data.serial;
            }
            persist_state(ctx, &st).await;
            tracing::info!("earthquake: update posted");
        }
        Err(e) => tracing::warn!(error = %e, "earthquake: update post failed"),
    }
}

async fn process_cancellation(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    data: &WolfxEarthquakeData,
    existing: &EarthquakeEvent,
) {
    let message = append_source_footer(
        "さきほどの緊急地震速報は取り消されました。最新の公式情報を確認してください。",
        WOLFX_SOURCE_FOOTER,
    );
    let reply_id = if !existing.latest_post_id.is_empty() {
        Some(existing.latest_post_id.clone())
    } else if !existing.initial_post_id.is_empty() {
        Some(existing.initial_post_id.clone())
    } else {
        None
    };

    match post_note(ctx, &message, reply_id).await {
        Ok(post_id) => {
            let mut st = state.lock().await;
            if let Some(event) = st.persisted.active_events.get_mut(&data.event_id) {
                event.latest_post_id = post_id;
                event.is_cancel = true;
                event.last_update = now_ms();
                event.last_serial = data.serial;
            }
            persist_state(ctx, &st).await;
            tracing::info!("earthquake: cancellation posted");
        }
        Err(e) => tracing::warn!(error = %e, "earthquake: cancellation post failed"),
    }
}

async fn process_final_report(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    data: &WolfxEarthquakeData,
    existing: &EarthquakeEvent,
) {
    let message = format!("【最終報】\n{}", generate_earthquake_message(data, false));
    let reply_id = if !existing.latest_post_id.is_empty() {
        Some(existing.latest_post_id.clone())
    } else if !existing.initial_post_id.is_empty() {
        Some(existing.initial_post_id.clone())
    } else {
        None
    };

    match post_note(ctx, &message, reply_id).await {
        Ok(post_id) => {
            let mut st = state.lock().await;
            st.persisted.last_earthquake_data.insert(
                data.event_id.clone(),
                serde_json::to_value(data).unwrap_or_default(),
            );
            if let Some(event) = st.persisted.active_events.get_mut(&data.event_id) {
                event.latest_post_id = post_id;
                event.is_final = true;
                event.last_update = now_ms();
                event.last_serial = data.serial;
            }
            persist_state(ctx, &st).await;
            tracing::info!("earthquake: final report posted");
        }
        Err(e) => tracing::warn!(error = %e, "earthquake: final report post failed"),
    }
}

/// EEW データの処理 (TS processEarthquakeData parity)
async fn process_earthquake_data(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    data: &WolfxEarthquakeData,
) {
    // トレーニング・試験データは無視 (TS parity)
    if data.is_training
        || data
            .issue
            .as_ref()
            .is_some_and(|i| !i.status.is_empty() && i.status != "通常")
    {
        tracing::info!("earthquake: training/test data skipped");
        return;
    }

    let event_id = data.event_id.clone();
    let existing_event = {
        let st = state.lock().await;
        st.persisted.active_events.get(&event_id).cloned()
    };

    if existing_event.is_none() && is_stale_new_event(data) {
        tracing::info!(hypocenter = %data.hypocenter, "earthquake: stale new event ignored");
        return;
    }

    let Some(existing) = existing_event else {
        if data.is_cancel {
            tracing::info!("earthquake: cancel for untracked event ignored");
            return;
        }
        let threshold = report_threshold(ctx);
        if !should_report_earthquake(data, &threshold) {
            tracing::info!(hypocenter = %data.hypocenter, mag = get_earthquake_magnitude(data), "earthquake: below report threshold");
            return;
        }

        // 楽観ロック: プレースホルダを先に置く (TS parity)。
        // 競合して既に別タスクが claim 済みなら二重処理しない —
        // 確認と挿入の間にロックを手放すと初報の同時到着で二重投稿しうる
        let claimed = {
            let mut st = state.lock().await;
            if st.persisted.active_events.contains_key(&event_id) {
                false
            } else {
                st.persisted.active_events.insert(
                    event_id.clone(),
                    EarthquakeEvent {
                        event_id: event_id.clone(),
                        ..Default::default()
                    },
                );
                true
            }
        };
        if claimed {
            process_new_earthquake(ctx, state, data).await;
        } else {
            tracing::info!(
                event_id,
                "earthquake: concurrent first report already claimed"
            );
        }
        return;
    };

    if data.serial <= existing.last_serial {
        tracing::info!(
            event_id,
            serial = data.serial,
            "earthquake: already-processed serial ignored"
        );
        return;
    }
    if existing.is_cancel {
        tracing::info!("earthquake: report for cancelled event ignored");
        return;
    }
    if existing.is_final && !data.is_cancel {
        tracing::info!("earthquake: report for finalized event ignored");
        return;
    }

    if data.is_cancel && !existing.is_cancel {
        process_cancellation(ctx, state, data, &existing).await;
    } else if data.is_final && !existing.is_final {
        process_final_report(ctx, state, data, &existing).await;
    } else {
        process_update_report(ctx, state, data, &existing).await;
    }
}

async fn handle_earthquake_data(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    raw: &serde_json::Value,
) {
    if !validate_earthquake_data(raw) {
        tracing::warn!("earthquake: invalid data, skipping");
        return;
    }
    let Ok(data) = serde_json::from_value::<WolfxEarthquakeData>(raw.clone()) else {
        tracing::warn!("earthquake: deserialize failed");
        return;
    };
    // TS はイベントごとに直列化するが、ここでは状態ロックで全体が
    // 自然に直列化されるため特別な仕組みは不要
    process_earthquake_data(ctx, state, &data).await;
}

// ===== 地震情報 (jma_eqlist) ハンドラ =====

fn apply_earthquake_info_baseline(
    st: &mut EqState,
    entries: &[WolfxEarthquakeListEntry],
    now: i64,
) -> Option<Vec<WolfxEarthquakeListEntry>> {
    if st.has_earthquake_info_baseline {
        return None;
    }
    let mut detail_key_counts: HashMap<String, usize> = HashMap::new();
    for entry in entries
        .iter()
        .filter(|entry| entry.title == "震源・震度情報")
    {
        *detail_key_counts
            .entry(earthquake_minute_location_key(
                wolfx_entry_time(entry),
                &entry.location,
            ))
            .or_default() += 1;
    }
    let mut reschedule = Vec::new();
    for entry in entries {
        let detail_key = earthquake_minute_location_key(wolfx_entry_time(entry), &entry.location);
        let detail_key_conflicted = detail_key_counts.get(&detail_key).copied().unwrap_or(0) > 1
            || detail_key_used_by_other_event(st, &detail_key, &entry.event_id);
        let detail_post_id = if detail_key_conflicted {
            None
        } else {
            st.persisted
                .detailed_earthquake_posts
                .get(&detail_key)
                .cloned()
        };
        if let Some(dp) = &detail_post_id {
            st.persisted
                .detailed_earthquake_posts
                .insert(format!("event:{}", entry.event_id), dp.clone());
        }
        let existing = st
            .persisted
            .earthquake_info_events
            .get(&entry.event_id)
            .cloned();
        let current_signature = earthquake_info_signature(entry);
        let resume_pending = existing.as_ref().is_some_and(|event| {
            should_resume_wolfx_fallback(event, now)
                && event.fallback_pending_signature.as_deref() == Some(current_signature.as_str())
        });
        if resume_pending {
            reschedule.push(entry.clone());
        }
        st.persisted.earthquake_info_events.insert(
            entry.event_id.clone(),
            EarthquakeInfoEvent {
                event_id: entry.event_id.clone(),
                signature: if resume_pending {
                    String::new()
                } else {
                    current_signature
                },
                initial_post_id: existing
                    .as_ref()
                    .and_then(|e| e.initial_post_id.clone())
                    .or(detail_post_id.clone()),
                last_update: existing.as_ref().map_or(now, |e| e.last_update),
                suppressed_by_detail: existing
                    .as_ref()
                    .map_or(detail_post_id.is_some(), |e| e.suppressed_by_detail),
                fallback_pending_signature: if resume_pending {
                    existing
                        .as_ref()
                        .and_then(|e| e.fallback_pending_signature.clone())
                } else {
                    None
                },
                detail_key: if entry.title == "震源・震度情報" {
                    detail_key.clone()
                } else {
                    existing
                        .as_ref()
                        .map_or_else(String::new, |e| e.detail_key.clone())
                },
            },
        );
    }
    st.has_earthquake_info_baseline = true;
    Some(reschedule)
}

async fn mark_earthquake_info_baseline(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    data: &serde_json::Value,
) -> Option<Vec<WolfxEarthquakeListEntry>> {
    let entries = extract_earthquake_list_entries(data);
    let mut st = state.lock().await;
    let reschedule = apply_earthquake_info_baseline(&mut st, &entries, now_ms())?;
    persist_state(ctx, &st).await;
    Some(reschedule)
}

async fn initialize_earthquake_info_baseline(ctx: &ModuleContext, state: &Arc<Mutex<EqState>>) {
    let url = ctx
        .runtime
        .config
        .earthquake_warning_section()
        .and_then(|k| k.wolfx_earthquake_info_snapshot_url.clone())
        .unwrap_or_else(|| "https://api.wolfx.jp/jma_eqlist.json".to_string());
    let client = match ai_misskey::bundled_roots_client_builder()
        .timeout(std::time::Duration::from_secs(10))
        .user_agent(user_agent_http(ctx))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "earthquake: http client build failed");
            return;
        }
    };
    match client.get(&url).send().await {
        Ok(res) => match res.json::<serde_json::Value>().await {
            Ok(payload) => {
                if let Some(reschedule) = mark_earthquake_info_baseline(ctx, state, &payload).await
                {
                    for entry in reschedule {
                        process_earthquake_info_entry(ctx, state, &entry).await;
                    }
                    tracing::info!("earthquake: eqlist baseline initialized");
                }
            }
            Err(e) => tracing::warn!(error = %e, "earthquake: eqlist baseline parse failed"),
        },
        Err(e) => tracing::warn!(error = %e, "earthquake: eqlist baseline fetch failed"),
    }
}

fn earthquake_minute_digits(time: &str) -> String {
    time.chars().filter(char::is_ascii_digit).take(12).collect()
}

fn earthquake_second_digits(time: &str) -> String {
    time.chars().filter(char::is_ascii_digit).take(14).collect()
}

fn wolfx_entry_time(entry: &WolfxEarthquakeListEntry) -> &str {
    if entry.time_full.is_empty() {
        &entry.time
    } else {
        &entry.time_full
    }
}

fn normalize_location_for_key(location: &str) -> String {
    let compact: String = location.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.is_empty() || compact.contains("調査中") {
        "unknown".to_string()
    } else {
        compact
    }
}

fn normalize_p2p_scale_for_key(scale: i64) -> String {
    match scale {
        10 => "1",
        20 => "2",
        30 => "3",
        40 => "4",
        45 | 46 => "5弱",
        50 => "5強",
        55 => "6弱",
        60 => "6強",
        70 => "7",
        _ => "unknown",
    }
    .to_string()
}

fn normalize_wolfx_intensity_for_key(shindo: &str) -> String {
    let display = format::convert_intensity_display(shindo.trim());
    if display.is_empty() || display.contains("不明") || display.contains("調査中") {
        "unknown".to_string()
    } else {
        display
    }
}

fn normalize_magnitude_for_key(value: f64) -> String {
    if !value.is_finite() || value < 0.0 {
        "unknown".to_string()
    } else {
        format!("{value:.1}")
    }
}

fn normalize_magnitude_text(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.contains("不明") || trimmed.contains("調査中") {
        return "unknown".to_string();
    }
    match trimmed.parse::<f64>() {
        Ok(v) => normalize_magnitude_for_key(v),
        Err(_) => trimmed.to_string(),
    }
}

fn normalize_depth_for_key(value: f64) -> String {
    if !value.is_finite() || value < 0.0 {
        "unknown".to_string()
    } else {
        format!("{value}")
    }
}

fn normalize_depth_text(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.contains("不明") || trimmed.contains("調査中") {
        return "unknown".to_string();
    }
    if trimmed == "ごく浅い" {
        return "0".to_string();
    }
    let numeric = trimmed.strip_suffix("km").unwrap_or(trimmed).trim();
    match numeric.parse::<f64>() {
        Ok(v) => normalize_depth_for_key(v),
        Err(_) => trimmed.to_string(),
    }
}

fn p2p_scaleprompt_posted_key(eq: &P2PEarthquake) -> String {
    format!(
        "scaleprompt|{}|{}",
        earthquake_minute_digits(&eq.time),
        normalize_p2p_scale_for_key(eq.max_scale)
    )
}

fn p2p_detail_posted_key(eq: &P2PEarthquake, hypocenter: &P2PHypocenter) -> String {
    format!(
        "detail|{}|{}|{}|{}|{}",
        earthquake_minute_digits(&eq.time),
        normalize_location_for_key(&hypocenter.name),
        normalize_p2p_scale_for_key(eq.max_scale),
        normalize_magnitude_for_key(hypocenter.magnitude),
        normalize_depth_for_key(hypocenter.depth),
    )
}

fn wolfx_fallback_p2p_key(entry: &WolfxEarthquakeListEntry) -> Option<String> {
    let minute = earthquake_minute_digits(wolfx_entry_time(entry));
    if minute.len() != 12 {
        return None;
    }
    match entry.title.as_str() {
        "震度速報" => Some(format!(
            "scaleprompt|{}|{}",
            minute,
            normalize_wolfx_intensity_for_key(&entry.shindo)
        )),
        "震源・震度情報" => Some(format!(
            "detail|{}|{}|{}|{}|{}",
            minute,
            normalize_location_for_key(&entry.location),
            normalize_wolfx_intensity_for_key(&entry.shindo),
            normalize_magnitude_text(&entry.magnitude),
            normalize_depth_text(&entry.depth),
        )),
        _ => None,
    }
}

fn earthquake_info_detail_key(event: &EarthquakeInfoEvent) -> Option<String> {
    if !event.detail_key.is_empty() {
        return Some(event.detail_key.clone());
    }
    // 既存データには detailKey がないため、signature から復元する。
    // signature は [title,time_full,location,...] の順で作られる。
    let signature: serde_json::Value = serde_json::from_str(&event.signature).ok()?;
    let values = signature.as_array()?;
    if values.first().and_then(serde_json::Value::as_str) != Some("震源・震度情報") {
        return None;
    }
    let time = values.get(1)?.as_str()?;
    let location = values.get(2)?.as_str()?;
    if earthquake_minute_digits(time).len() != 12 || location.is_empty() {
        return None;
    }
    Some(earthquake_minute_location_key(time, location))
}

fn detail_key_collision_exists(st: &EqState, detail_key: &str) -> bool {
    !detail_key.is_empty()
        && st
            .persisted
            .earthquake_info_events
            .values()
            .filter(|event| earthquake_info_detail_key(event).as_deref() == Some(detail_key))
            .count()
            > 1
}

fn detail_key_used_by_other_event(st: &EqState, detail_key: &str, event_id: &str) -> bool {
    !detail_key.is_empty()
        && st
            .persisted
            .earthquake_info_events
            .iter()
            .any(|(id, event)| {
                id != event_id && earthquake_info_detail_key(event).as_deref() == Some(detail_key)
            })
}

fn earthquake_info_event_is_ambiguous(st: &EqState, event_id: &str) -> bool {
    st.persisted
        .earthquake_info_events
        .get(event_id)
        .and_then(earthquake_info_detail_key)
        .is_some_and(|detail_key| detail_key_collision_exists(st, &detail_key))
}

fn should_suppress_wolfx_fallback(
    st: &EqState,
    entry: &WolfxEarthquakeListEntry,
    p2p_key: &str,
) -> bool {
    let detail_prefix = format!(
        "detail|{}|",
        earthquake_minute_digits(wolfx_entry_time(entry))
    );
    st.persisted.p2p_info_posted_keys.contains_key(p2p_key)
        || (entry.title == "震度速報"
            && st
                .persisted
                .p2p_info_posted_keys
                .keys()
                .any(|key| key.starts_with(&detail_prefix)))
}

fn is_latest_fallback_sequence(st: &EqState, event_id: &str, seq: u64) -> bool {
    st.wolfx_info_fallback_sequences
        .get(event_id)
        .copied()
        .unwrap_or(seq)
        <= seq
}

fn should_resume_wolfx_fallback(event: &EarthquakeInfoEvent, now: i64) -> bool {
    event.fallback_pending_signature.is_some()
        && !event.suppressed_by_detail
        && now.saturating_sub(event.last_update) <= WOLFX_INFO_FALLBACK_RESUME_WINDOW_MS
}

fn quake_issue_cache_digits(data: &P2PQuakeEarthquakeData) -> String {
    match &data.issue {
        Some(issue) => {
            let digits = earthquake_second_digits(&issue.time);
            if digits.is_empty() {
                data.id.clone()
            } else {
                digits
            }
        }
        None => data.id.clone(),
    }
}

fn detail_image_cache_key(data: &P2PQuakeEarthquakeData) -> Option<String> {
    let eq = data.earthquake.as_ref()?;
    let hypo = eq.hypocenter.as_ref().map_or("", |h| h.name.as_str());
    let digits: String = eq
        .time
        .chars()
        .filter(char::is_ascii_digit)
        .take(12)
        .collect();
    Some(format!(
        "{digits}|detail|{hypo}|{}",
        quake_issue_cache_digits(data)
    ))
}

fn scaleprompt_image_cache_key(data: &P2PQuakeEarthquakeData) -> Option<String> {
    let eq = data.earthquake.as_ref()?;
    let first_area = data
        .points
        .as_ref()
        .and_then(|pts| pts.iter().find(|p| p.is_area))
        .map_or_default(|p| p.addr.clone());
    let digits: String = eq
        .time
        .chars()
        .filter(char::is_ascii_digit)
        .take(12)
        .collect();
    Some(format!(
        "{digits}|scaleprompt|{first_area}|{}",
        quake_issue_cache_digits(data)
    ))
}

struct WolfxInfoFallbackTask {
    entry: WolfxEarthquakeListEntry,
    generation_key: String,
    generation: u64,
    signature: String,
    p2p_key: String,
    seq: u64,
}

async fn schedule_wolfx_info_fallback(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    entry: &WolfxEarthquakeListEntry,
    signature: String,
    seq: u64,
    generation: u64,
) {
    let Some(p2p_key) = wolfx_fallback_p2p_key(entry) else {
        tracing::info!(
            title = %entry.title,
            "earthquake: wolfx info fallback unsupported title, skipped"
        );
        return;
    };
    {
        let mut st = state.lock().await;
        if st.persisted.p2p_info_posted_keys.contains_key(&p2p_key) {
            return;
        }
        let marked_pending =
            if let Some(event) = st.persisted.earthquake_info_events.get_mut(&entry.event_id) {
                if event.signature == signature {
                    event.fallback_pending_signature = Some(signature.clone());
                    event.last_update = now_ms();
                    true
                } else {
                    false
                }
            } else {
                false
            };
        if marked_pending {
            persist_state(ctx, &st).await;
        }
    }
    let generation_key = format!("{}|{}", entry.event_id, entry.title);

    let task = WolfxInfoFallbackTask {
        entry: entry.clone(),
        generation_key,
        generation,
        signature,
        p2p_key,
        seq,
    };
    let state2 = state.clone();
    ctx.later(
        std::time::Duration::from_millis(WOLFX_INFO_FALLBACK_DELAY_MS),
        move |task_ctx| async move {
            run_wolfx_info_fallback(&task_ctx, &state2, task).await;
        },
    );
}

async fn run_wolfx_info_fallback(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    task: WolfxInfoFallbackTask,
) {
    let WolfxInfoFallbackTask {
        entry,
        generation_key,
        generation,
        signature,
        p2p_key,
        seq,
    } = task;
    let should_post = {
        let mut st = state.lock().await;
        if st.wolfx_info_fallback_generations.get(&generation_key) != Some(&generation) {
            return;
        }
        // 世代は消さずに残す。消すと投稿中に届いた同titleの訂正が世代1へ戻り、
        // 古い投稿と新しい投稿が両方とも最新として走ってしまう。
        // 別title (震度速報→震源・震度情報) の到着で event 全体の signature が
        // 更新されても速報 fallback は残す。同titleの訂正だけ generation で無効化する。
        // 速報が欠損しても詳細画像が既に出ていれば、遅れて速報テキストを返さない。
        let suppressed = should_suppress_wolfx_fallback(&st, &entry, &p2p_key);
        if suppressed {
            let cleared =
                if let Some(event) = st.persisted.earthquake_info_events.get_mut(&entry.event_id) {
                    if event.fallback_pending_signature.as_deref() == Some(signature.as_str()) {
                        event.fallback_pending_signature = None;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
            if cleared {
                persist_state(ctx, &st).await;
            }
        }
        !suppressed
    };
    if !should_post {
        tracing::info!(location = %entry.location, "earthquake: wolfx fallback suppressed by p2p post");
        return;
    }

    let text = generate_earthquake_info_message(&entry);
    match post_note(ctx, &text, None).await {
        Ok(post_id) => {
            let mut st = state.lock().await;
            if is_latest_fallback_sequence(&st, &entry.event_id, seq) {
                let now = now_ms();
                let detail_key = if entry.title == "震源・震度情報" {
                    earthquake_minute_location_key(wolfx_entry_time(&entry), &entry.location)
                } else {
                    st.persisted
                        .earthquake_info_events
                        .get(&entry.event_id)
                        .and_then(earthquake_info_detail_key)
                        .unwrap_or_default()
                };
                st.persisted.earthquake_info_events.insert(
                    entry.event_id.clone(),
                    EarthquakeInfoEvent {
                        event_id: entry.event_id.clone(),
                        signature: signature.clone(),
                        initial_post_id: Some(post_id.clone()),
                        last_update: now,
                        suppressed_by_detail: false,
                        fallback_pending_signature: None,
                        detail_key,
                    },
                );
                st.persisted
                    .detailed_earthquake_posts
                    .insert(format!("event:{}", entry.event_id), post_id.clone());
                if entry.title == "震源・震度情報" {
                    let detail_key =
                        earthquake_minute_location_key(wolfx_entry_time(&entry), &entry.location);
                    st.persisted
                        .detailed_earthquake_posts
                        .insert(detail_key.clone(), post_id);
                    st.persisted
                        .detailed_earthquake_keys
                        .insert(detail_key, now);
                }
                persist_state(ctx, &st).await;
            } else if let Some(event) = st.persisted.earthquake_info_events.get_mut(&entry.event_id)
            {
                // 未対応 title やしきい値未満の新報が seq を進めた場合でも、
                // 先に予約していた fallback の投稿 ID は返信先として記録する。
                // ただしより新しい投稿が既に紐づいている場合は上書きしない。
                let mut changed = false;
                if event.fallback_pending_signature.as_deref() == Some(signature.as_str()) {
                    event.fallback_pending_signature = None;
                    changed = true;
                }
                if event.initial_post_id.is_none() {
                    let now = now_ms();
                    event.initial_post_id = Some(post_id.clone());
                    event.last_update = now;
                    changed = true;
                    st.persisted
                        .detailed_earthquake_posts
                        .insert(format!("event:{}", entry.event_id), post_id.clone());
                    if entry.title == "震源・震度情報" {
                        let detail_key = earthquake_minute_location_key(
                            wolfx_entry_time(&entry),
                            &entry.location,
                        );
                        if !st
                            .persisted
                            .detailed_earthquake_posts
                            .contains_key(&detail_key)
                        {
                            st.persisted
                                .detailed_earthquake_posts
                                .insert(detail_key.clone(), post_id);
                            st.persisted
                                .detailed_earthquake_keys
                                .insert(detail_key, now);
                        }
                    }
                }
                if changed {
                    persist_state(ctx, &st).await;
                }
            }
            tracing::info!(location = %entry.location, "earthquake: wolfx fallback info posted");
        }
        Err(e) => {
            // 予約時点で signature を処理済みにしているため、投稿失敗時は同じ報文や
            // 直前の報文の再受信で再試行できるよう signature だけ未処理へ戻す。
            // ノートIDは残し、別title/訂正へ進んでいる場合は新しい状態を消さない。
            let mut st = state.lock().await;
            let rolled_back = if is_latest_fallback_sequence(&st, &entry.event_id, seq) {
                if let Some(event) = st.persisted.earthquake_info_events.get_mut(&entry.event_id) {
                    if event.signature == signature {
                        event.signature.clear();
                        event.last_update = now_ms();
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if rolled_back {
                persist_state(ctx, &st).await;
            }
            drop(st);
            tracing::warn!(error = %e, "earthquake: wolfx fallback info post failed");
        }
    }
}

async fn process_earthquake_info_entry(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    entry: &WolfxEarthquakeListEntry,
) {
    let signature = earthquake_info_signature(entry);
    let detail_key = earthquake_minute_location_key(wolfx_entry_time(entry), &entry.location);
    let p2p_key = wolfx_fallback_p2p_key(entry);
    let is_detail = entry.title == "震源・震度情報";
    let (seq, generation) = {
        let mut st = state.lock().await;
        let existing = st
            .persisted
            .earthquake_info_events
            .get(&entry.event_id)
            .cloned();
        let p2p_detail_post = st
            .persisted
            .detailed_earthquake_posts
            .get(&detail_key)
            .cloned();
        let p2p_posted_current = p2p_key
            .as_ref()
            .is_some_and(|key| st.persisted.p2p_info_posted_keys.contains_key(key));
        let detail_key_shared = detail_key_used_by_other_event(&st, &detail_key, &entry.event_id);
        if existing.as_ref().map(|e| e.signature.as_str()) == Some(signature.as_str()) {
            if is_detail && p2p_posted_current && !detail_key_shared {
                if let Some(post) = p2p_detail_post {
                    let event_key = format!("event:{}", entry.event_id);
                    let event_post_id =
                        existing.as_ref().and_then(|e| e.initial_post_id.as_deref());
                    if event_post_id != Some(post.as_str())
                        || st.persisted.detailed_earthquake_posts.get(&event_key) != Some(&post)
                    {
                        if let Some(event) =
                            st.persisted.earthquake_info_events.get_mut(&entry.event_id)
                        {
                            event.initial_post_id = Some(post.clone());
                            event.last_update = now_ms();
                        }
                        st.persisted
                            .detailed_earthquake_posts
                            .insert(event_key, post);
                        persist_state(ctx, &st).await;
                    }
                }
            }
            return;
        }
        let seq = st
            .wolfx_info_fallback_sequences
            .get(&entry.event_id)
            .map_or(1, |v| v + 1);
        st.wolfx_info_fallback_sequences
            .insert(entry.event_id.clone(), seq);
        let generation_key = format!("{}|{}", entry.event_id, entry.title);
        let generation = st
            .wolfx_info_fallback_generations
            .get(&generation_key)
            .map_or(1, |v| v + 1);
        st.wolfx_info_fallback_generations
            .insert(generation_key, generation);
        let mut initial_post_id = existing.as_ref().and_then(|e| e.initial_post_id.clone());
        if is_detail && p2p_posted_current && !detail_key_shared {
            if let Some(post) = p2p_detail_post {
                initial_post_id = Some(post.clone());
                st.persisted
                    .detailed_earthquake_posts
                    .insert(format!("event:{}", entry.event_id), post);
            }
        }
        st.persisted.earthquake_info_events.insert(
            entry.event_id.clone(),
            EarthquakeInfoEvent {
                event_id: entry.event_id.clone(),
                signature: signature.clone(),
                initial_post_id,
                last_update: now_ms(),
                suppressed_by_detail: existing.as_ref().is_some_and(|e| e.suppressed_by_detail),
                fallback_pending_signature: None,
                detail_key: if is_detail {
                    detail_key.clone()
                } else {
                    existing
                        .as_ref()
                        .map_or_else(String::new, |e| e.detail_key.clone())
                },
            },
        );
        persist_state(ctx, &st).await;
        (seq, generation)
    };

    if entry.title == "震度速報"
        && ctx
            .runtime
            .config
            .earthquake_warning_section()
            .and_then(|k| k.scaleprompt_enabled)
            == Some(false)
    {
        return;
    }
    let threshold = report_threshold(ctx);
    // 震度速報 fallback は P2P ScalePrompt の代替なので、P2P 側と同じく
    // 通常の地震情報しきい値を適用しない (速報自体が震度3以上でのみ発表される)
    if entry.title != "震度速報" && !should_report_earthquake_info(entry, &threshold) {
        tracing::info!(location = %entry.location, "earthquake: info below threshold, skipped");
        return;
    }
    schedule_wolfx_info_fallback(ctx, state, entry, signature, seq, generation).await;
}

async fn process_earthquake_info_data(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    data: &serde_json::Value,
) {
    // 初回 payload をそのまま投稿すると過去50件が流れるため必ず基準化 (TS parity)。
    // HTTP スナップショットと WS 初回 payload が並行しても基準化は1回だけ行う。
    if let Some(reschedule) = mark_earthquake_info_baseline(ctx, state, data).await {
        for entry in reschedule {
            process_earthquake_info_entry(ctx, state, &entry).await;
        }
        tracing::info!("earthquake: first eqlist payload used as baseline");
        return;
    }
    for entry in extract_earthquake_list_entries(data) {
        process_earthquake_info_entry(ctx, state, &entry).await;
    }
}

// ===== Wolfx 津波ハンドラ =====

async fn process_wolfx_tsunami_data(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    raw: &serde_json::Value,
) {
    if !validate_wolfx_tsunami_data(raw) {
        tracing::warn!("earthquake: invalid wolfx tsunami data");
        return;
    }
    let Ok(data) = serde_json::from_value::<WolfxTsunamiData>(raw.clone()) else {
        return;
    };

    // trusted 期間の更新 (TS parity)
    if data.trusted == Some(true) {
        if let Some(valid_until) = &data.valid_until {
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(valid_until) {
                let mut st = state.lock().await;
                st.wolfx_tsunami_trusted_until =
                    st.wolfx_tsunami_trusted_until.max(dt.timestamp_millis());
            }
        }
    }

    let key = wolfx_tsunami_event_key(&data);
    let signature = wolfx_tsunami_signature(raw);
    let existing = {
        let st = state.lock().await;
        st.persisted.wolfx_tsunami_events.get(&key).cloned()
    };
    if existing.as_ref().map(|e| e.signature.as_str()) == Some(signature.as_str()) {
        return;
    }

    let is_cancellation = data.report.as_ref().map(|r| r.status.as_deref())
        == Some(Some("cancelled"))
        && existing
            .as_ref()
            .and_then(|e| e.latest_post_id.clone())
            .is_some();

    if !is_cancellation {
        let skip_message = if !is_reportable_wolfx_tsunami(&data) {
            Some(format!(
                "投稿対象外の津波状態をスキップしました: {}",
                data.status
            ))
        } else if !is_trusted_wolfx_tsunami(&data, now_ms()) {
            Some(format!(
                "信頼期限切れ/未確認の津波情報をスキップしました: {}",
                data.status
            ))
        } else {
            None
        };
        if let Some(msg) = skip_message {
            let skip_signature = format!("{signature}:{msg}");
            let mut st = state.lock().await;
            if st.wolfx_tsunami_skip_log_signatures.get(&key) != Some(&skip_signature) {
                tracing::info!("{msg}");
                st.wolfx_tsunami_skip_log_signatures
                    .insert(key, skip_signature);
            }
            return;
        }
    }

    // findTsunamiReplyTarget parity — eventIds の EEW スレッドを探す
    let tsunami_reply_target = {
        let ids = data
            .report
            .as_ref()
            .and_then(|r| r.event_ids.clone())
            .unwrap_or_default();
        let st = state.lock().await;
        ids.iter().find_map(|id| {
            st.persisted.active_events.get(id).and_then(|e| {
                if !e.latest_post_id.is_empty() {
                    Some(e.latest_post_id.clone())
                } else if !e.initial_post_id.is_empty() {
                    Some(e.initial_post_id.clone())
                } else {
                    None
                }
            })
        })
    };

    let reply_id = existing
        .as_ref()
        .and_then(|e| e.latest_post_id.clone().or(e.initial_post_id.clone()))
        .or(tsunami_reply_target);

    let text = if is_cancellation {
        append_source_footer(
            "さきほどの津波情報は取り消されました。最新の公式情報を確認してください。",
            WOLFX_SOURCE_FOOTER,
        )
    } else {
        generate_wolfx_tsunami_message(&data)
    };

    match post_note(ctx, &text, reply_id).await {
        Ok(post_id) => {
            let mut st = state.lock().await;
            st.wolfx_tsunami_skip_log_signatures.remove(&key);
            st.persisted.wolfx_tsunami_events.insert(
                key.clone(),
                WolfxTsunamiEvent {
                    key: key.clone(),
                    signature,
                    initial_post_id: existing
                        .as_ref()
                        .and_then(|e| e.initial_post_id.clone())
                        .or(Some(post_id.clone())),
                    latest_post_id: Some(post_id),
                    last_update: now_ms(),
                    status: data.status.clone(),
                },
            );
            persist_state(ctx, &st).await;
            tracing::info!("earthquake: wolfx tsunami posted");
        }
        Err(e) => tracing::warn!(error = %e, "earthquake: wolfx tsunami post failed"),
    }
}

// ===== Wolfx 特別地震情報ハンドラ =====

fn special_eq_signature(report: &types::WolfxSpecialEqReport, appendix: Option<&str>) -> String {
    // TS parity: JSON.stringify([report, appendix])
    serde_json::json!([serde_json::to_value(report).unwrap_or_default(), appendix]).to_string()
}

async fn initialize_wolfx_special_eq_baseline(ctx: &ModuleContext, state: &Arc<Mutex<EqState>>) {
    let url = ctx
        .runtime
        .config
        .earthquake_warning_section()
        .and_then(|k| k.wolfx_special_eq_snapshot_url.clone())
        .unwrap_or_else(|| "https://api.wolfx.jp/jma_special_eq.json".to_string());
    let client = match ai_misskey::bundled_roots_client_builder()
        .timeout(std::time::Duration::from_secs(10))
        .user_agent(user_agent_http(ctx))
        .build()
    {
        Ok(c) => c,
        Err(_) => return,
    };
    let payload: serde_json::Value = match client.get(&url).send().await {
        Ok(res) => match res.json().await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "earthquake: special eq baseline parse failed");
                return;
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, "earthquake: special eq baseline fetch failed");
            return;
        }
    };
    let Ok(data) = serde_json::from_value::<WolfxSpecialEqData>(payload) else {
        return;
    };
    let mut st = state.lock().await;
    for report in data.reports.clone().unwrap_or_default() {
        let Some(product) = report.product.clone() else {
            continue;
        };
        let appendix = report
            .appendix
            .as_ref()
            .and_then(serde_json::Value::as_u64)
            .and_then(|i| data.appendices.as_ref().and_then(|arr| arr.get(i as usize)))
            .map(std::string::String::as_str);
        let existing = st.persisted.wolfx_special_eq_events.get(&product).cloned();
        st.persisted.wolfx_special_eq_events.insert(
            product.clone(),
            WolfxSpecialEqEvent {
                product,
                signature: special_eq_signature(&report, appendix),
                initial_post_id: existing.as_ref().and_then(|e| e.initial_post_id.clone()),
                latest_post_id: existing.as_ref().and_then(|e| e.latest_post_id.clone()),
                last_update: existing.as_ref().map_or_else(now_ms, |e| e.last_update),
            },
        );
    }
    st.has_wolfx_special_eq_baseline = true;
    persist_state(ctx, &st).await;
}

async fn process_wolfx_special_eq_data(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    raw: &serde_json::Value,
) {
    if !validation::validate_wolfx_special_eq_data(raw) {
        return;
    }
    let Ok(payload) = serde_json::from_value::<WolfxSpecialEqData>(raw.clone()) else {
        return;
    };

    let has_baseline = state.lock().await.has_wolfx_special_eq_baseline;
    if !has_baseline {
        let mut st = state.lock().await;
        for report in payload.reports.clone().unwrap_or_default() {
            let Some(product) = report.product.clone() else {
                continue;
            };
            let appendix = report
                .appendix
                .as_ref()
                .and_then(serde_json::Value::as_u64)
                .and_then(|i| {
                    payload
                        .appendices
                        .as_ref()
                        .and_then(|arr| arr.get(i as usize))
                })
                .map(std::string::String::as_str);
            st.persisted.wolfx_special_eq_events.insert(
                product.clone(),
                WolfxSpecialEqEvent {
                    product,
                    signature: special_eq_signature(&report, appendix),
                    last_update: now_ms(),
                    ..Default::default()
                },
            );
        }
        st.has_wolfx_special_eq_baseline = true;
        persist_state(ctx, &st).await;
        return;
    }

    for report in payload.reports.clone().unwrap_or_default() {
        let Some(product) = report.product.clone() else {
            continue;
        };
        let appendix = report
            .appendix
            .as_ref()
            .and_then(serde_json::Value::as_u64)
            .and_then(|i| {
                payload
                    .appendices
                    .as_ref()
                    .and_then(|arr| arr.get(i as usize))
            })
            .map(std::string::String::as_str);
        let signature = special_eq_signature(&report, appendix);
        let existing = {
            let st = state.lock().await;
            st.persisted.wolfx_special_eq_events.get(&product).cloned()
        };
        if existing.as_ref().map(|e| e.signature.as_str()) == Some(signature.as_str()) {
            continue;
        }

        let reply_id = existing
            .as_ref()
            .and_then(|e| e.latest_post_id.clone().or(e.initial_post_id.clone()));
        let text = generate_wolfx_special_eq_message(&report, appendix);
        match post_note(ctx, &text, reply_id).await {
            Ok(post_id) => {
                let mut st = state.lock().await;
                st.persisted.wolfx_special_eq_events.insert(
                    product.clone(),
                    WolfxSpecialEqEvent {
                        product: product.clone(),
                        signature,
                        initial_post_id: existing
                            .as_ref()
                            .and_then(|e| e.initial_post_id.clone())
                            .or(Some(post_id.clone())),
                        latest_post_id: Some(post_id),
                        last_update: now_ms(),
                    },
                );
                persist_state(ctx, &st).await;
                tracing::info!("earthquake: special eq posted");
            }
            Err(e) => tracing::warn!(error = %e, "earthquake: special eq post failed"),
        }
    }
}

// ===== P2P ハンドラ =====

/// Wolfx 津波が使えない間だけ P2P 津波へ落とす (TS parity)
async fn should_use_p2p_tsunami_fallback(ctx: &ModuleContext, state: &Arc<Mutex<EqState>>) -> bool {
    if ctx
        .runtime
        .config
        .earthquake_warning_section()
        .and_then(|k| k.wolfx_tsunami_enabled)
        == Some(false)
    {
        return true;
    }
    let st = state.lock().await;
    let now = now_ms();
    if now - st.wolfx_tsunami_started_at < 10_000 {
        return false;
    }
    let heartbeat_timeout_ms = ctx
        .runtime
        .config
        .earthquake_warning_section()
        .and_then(|k| k.heartbeat_timeout_ms)
        .unwrap_or(120_000);
    // socket 側で heartbeat 監視しているため、ここでは trustedUntil のみ見る
    // (TS は isOpen + heartbeat も見るが、接続状態は socket task が張り直すので
    //  実質 trustedUntil がフォールバックの決定要素になる)
    let _ = heartbeat_timeout_ms;
    now >= st.wolfx_tsunami_trusted_until
}

async fn handle_tsunami_data(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    raw: &serde_json::Value,
) {
    let mut normalized = raw.clone();
    if !normalize_p2p_id_fields(&mut normalized) || !validate_tsunami_data(&normalized) {
        tracing::warn!("earthquake: invalid p2p tsunami data");
        return;
    }
    let Ok(data) = serde_json::from_value::<P2PQuakeTsunamiData>(normalized) else {
        return;
    };

    {
        let st = state.lock().await;
        if st.persisted.processed_tsunami_ids.contains_key(&data.id) {
            return;
        }
    }

    {
        let mut st = state.lock().await;
        st.persisted
            .processed_tsunami_ids
            .insert(data.id.clone(), now_ms());
    }

    let message = generate_tsunami_message(&data);
    match post_note(ctx, &message, None).await {
        Ok(_) => {
            let mut st = state.lock().await;
            // pruneProcessedTsunamiIds parity
            if st.persisted.processed_tsunami_ids.len() >= 500 {
                let expiry = now_ms() - 24 * 60 * 60 * 1000;
                let expiry_keys: Vec<String> =
                    st.persisted.processed_tsunami_ids.keys().cloned().collect();
                for k in expiry_keys {
                    if st
                        .persisted
                        .processed_tsunami_ids
                        .get(&k)
                        .is_some_and(|t| *t < expiry)
                    {
                        st.persisted.processed_tsunami_ids.remove(&k);
                    }
                }
            }
            persist_state(ctx, &st).await;
            tracing::info!(id = %data.id, "earthquake: p2p tsunami posted");
        }
        Err(e) => {
            // 投稿失敗時は再受信で再試行できるようにする (TS parity)
            let mut st = state.lock().await;
            st.persisted.processed_tsunami_ids.remove(&data.id);
            persist_state(ctx, &st).await;
            tracing::warn!(error = %e, "earthquake: p2p tsunami post failed");
        }
    }
}

/// 震度速報の投稿検索: 発生時刻が近い (±10分) 速報投稿を返す。
/// 同時刻帯に独立した大地震が複数発生するケースは稀なため時刻のみで照合する
/// (細分区域名と DetailScale 観測点の pref は命名体系が違い厳密照合が困難なため)
/// "yyyy/MM/dd HH:mm:ss" 形式をエポックミリ秒にパース (JST として解釈)
fn parse_p2p_time_ms(value: &str) -> Option<i64> {
    let naive = chrono::NaiveDateTime::parse_from_str(value.trim(), "%Y/%m/%d %H:%M:%S").ok()?;
    let jst = chrono::FixedOffset::east_opt(9 * 3600)?;
    Some(naive.and_local_timezone(jst).single()?.timestamp_millis())
}

/// 震度速報の投稿検索: 発生時刻が近い (±10分) 速報投稿を返す。
/// 同時刻帯に独立した大地震が複数発生するケースは稀なため時刻のみで照合する
/// (細分区域名と DetailScale 観測点の pref は命名体系が違い厳密照合が困難なため)
fn find_matching_scaleprompt_post(st: &EqState, data: &P2PQuakeEarthquakeData) -> Option<String> {
    let eq = data.earthquake.as_ref()?;
    let detail_ms = parse_p2p_time_ms(&eq.time)?;
    let mut best: Option<(i64, String)> = None;
    for entries in st.persisted.scaleprompt_posts.values() {
        for post in entries {
            let Some(sp_ms) = parse_p2p_time_ms(&post.occurrence_time) else {
                continue;
            };
            let diff_min = (detail_ms - sp_ms).abs() / 60000;
            if diff_min <= 10 && best.as_ref().is_none_or(|(b, _)| sp_ms > *b) {
                best = Some((sp_ms, post.post_id.clone()));
            }
        }
    }
    best.map(|(_, id)| id)
}

/// 震度速報 (ScalePrompt) の処理 — 区域塗り分けマップ画像つきで投稿する。
/// 震度速報は震度3以上でのみ発表されるため、しきい値フィルタは行わない
/// (config の image_enabled が false なら画像なしテキスト投稿)。
/// ただし renderer 画像生成自体は image_enabled に従う。
async fn handle_p2p_scaleprompt(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    data: &P2PQuakeEarthquakeData,
) {
    let started = std::time::Instant::now();
    if ctx
        .runtime
        .config
        .earthquake_warning_section()
        .and_then(|k| k.scaleprompt_enabled)
        == Some(false)
    {
        return;
    }
    let Some(eq) = &data.earthquake else { return };
    {
        // check-and-claim を同一ロック内で (二重投稿防止 — DetailScale と同じ)。
        // ただし DetailScale とは別の set を使う。同じ ID を共有すると、
        // 速報の後に届く詳細投稿が「処理済み」として抑止されてしまう。
        let mut st = state.lock().await;
        if !st.persisted.claim_scaleprompt(&data.id, now_ms()) {
            return;
        }
    }

    // 投稿テキスト — 既存のメッセージ生成が DetailScale 前提のため速報用に組み立てる
    let max_intensity_label = match eq.max_scale {
        30 => "3",
        40 => "4",
        45 => "5弱",
        46 => "5弱以上(推定)",
        50 => "5強",
        55 => "6弱",
        60 => "6強",
        70 => "7",
        _ => "不明",
    };
    let time_str = format::format_p2p_date_time(&eq.time);
    let mut lines = vec![
        "**【震度速報】**".to_string(),
        String::new(),
        format!("最大震度: **{max_intensity_label}**"),
        format!("発生時刻: {time_str} ごろ"),
        String::new(),
        "震源については現在調査中です。".to_string(),
    ];
    // 震度3以上の区域を列挙 (降順・先頭数件)
    if let Some(points) = &data.points {
        let mut areas: Vec<(i64, String)> = points
            .iter()
            .filter(|p| p.is_area && p.scale >= 30)
            .map(|p| (p.scale, p.addr.clone()))
            .collect();
        areas.sort_by_key(|a| std::cmp::Reverse(a.0));
        let areas: std::collections::BTreeMap<i64, Vec<String>> =
            areas
                .into_iter()
                .fold(std::collections::BTreeMap::default(), |mut acc, (s, n)| {
                    acc.entry(s).or_default().push(n);
                    acc
                });
        lines.push(String::new());
        for (scale, names) in areas.iter().rev().take(3) {
            let label = match scale {
                30 => "3",
                40 => "4",
                45 => "5弱",
                46 => "5弱以上(推定)",
                50 => "5強",
                55 => "6弱",
                60 => "6強",
                70 => "7",
                _ => "?",
            };
            let joined = names.join(" ");
            lines.push(format!("震度{label}: {joined}"));
        }
    }
    let text = lines.join("\n");

    // 速報はEEWツリーにも速報ツリーにも繋がず、常に独立ノートにする。
    // key は発生時刻の分 — 投稿記録と画像キャッシュの対応付けに使う
    let key: String = eq
        .time
        .chars()
        .filter(char::is_ascii_digit)
        .take(12)
        .collect();
    let (file_id, perf) = render_and_upload_scaleprompt_map(ctx, state, data).await;
    let has_image = file_id.is_some();
    let post_start = std::time::Instant::now();
    match post_note_with_file(ctx, &text, None, file_id).await {
        Ok(post_id) => {
            let post_ms = post_start.elapsed().as_millis() as u64;
            let total_ms = started.elapsed().as_millis() as u64;
            let mut st = state.lock().await;
            let area_names: Vec<String> = data.points.as_ref().map_or_default(|pts| {
                pts.iter()
                    .filter(|p| p.is_area)
                    .map(|p| p.addr.clone())
                    .collect()
            });
            let entries = st.persisted.scaleprompt_posts.entry(key).or_default();
            // 区域が重なる既存エントリ = 同一地震とみなし最新投稿で更新、
            // なければ別地震として新規エントリを追加 (review finding)
            let overlap = entries.iter().position(|p| {
                !p.areas.is_empty() && p.areas.iter().any(|a| area_names.contains(a))
            });
            match overlap {
                Some(i) => {
                    entries[i].post_id = post_id.clone();
                    entries[i].posted_at = now_ms();
                    entries[i].areas = area_names;
                }
                None => {
                    entries.push(ScalepromptPost {
                        post_id: post_id.clone(),
                        posted_at: now_ms(),
                        occurrence_time: eq.time.clone(),
                        areas: area_names,
                    });
                }
            }
            st.persisted
                .p2p_info_posted_keys
                .insert(p2p_scaleprompt_posted_key(eq), now_ms());
            // TTL 整理 — 2時間以上前の速報投稿はフォールバック抑止対象外なので捨てる
            let cutoff = now_ms() - 2 * 3600 * 1000;
            st.persisted.scaleprompt_posts.retain(|_, entries| {
                entries.retain(|p| p.posted_at > cutoff);
                !entries.is_empty()
            });
            st.persisted
                .quake_rendered_files
                .retain(|_, f| f.rendered_at > cutoff);
            persist_state(ctx, &st).await;
            tracing::info!(
                id = %data.id,
                total_ms = total_ms,
                "earthquake: scaleprompt posted"
            );
            drop(st);
            // 計測リプライ (独立 — チェイン対象にしない)
            // ユーザー仕様は「画像を載せた投稿に」なので画像がない投稿には付けない
            if has_image {
                spawn_perf_stats(
                    ctx,
                    post_id.clone(),
                    "震度速報マップ",
                    perf,
                    post_ms,
                    total_ms,
                );
            }
        }
        Err(e) => {
            // detail と同じく画像キャッシュを無効化 (添付起因の失敗に備える)
            let mut st = state.lock().await;
            st.persisted
                .quake_rendered_files
                .retain(|k, _| !k.starts_with(&key));
            // claim をロールバック — 失敗したまま処理済みが残ると再送されても
            // 破棄され、読者に届かない (重複防止とのトレードオフは失敗時は再試行優先)
            st.persisted.release_scaleprompt(&data.id);
            persist_state(ctx, &st).await;
            tracing::warn!(error = %e, "earthquake: scaleprompt post failed");
        }
    }
}

/// 震度速報マップ (画像B) — detail と同じく同一報文内で再利用
async fn render_and_upload_scaleprompt_map(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    data: &P2PQuakeEarthquakeData,
) -> (Option<String>, RenderPerf) {
    let enabled = ctx
        .runtime
        .config
        .earthquake_warning_section()
        .and_then(|k| k.image_enabled)
        .unwrap_or(true);
    if !enabled {
        return (None, RenderPerf::default());
    }
    // 速報は震源不明なので先頭区域を判別子にする (同分の別地震の誤添付防止)
    let cache_key = scaleprompt_image_cache_key(data);
    if let Some(key) = &cache_key {
        let st = state.lock().await;
        if let Some(cached) = st.persisted.quake_rendered_files.get(key) {
            tracing::info!("earthquake: image cache hit");
            return (
                Some(cached.file_id.clone()),
                RenderPerf {
                    cache_hit: true,
                    ..Default::default()
                },
            );
        }
    }
    let render_start = std::time::Instant::now();
    let Some(png) = render::render_scaleprompt_map(data) else {
        return (None, RenderPerf::default());
    };
    let render_ms = render_start.elapsed().as_millis();
    let upload_start = std::time::Instant::now();
    match ctx
        .runtime
        .api
        .upload_drive_file(png, "quake_scaleprompt.png", "image/png")
        .await
    {
        Ok(file) => {
            tracing::info!(
                render_ms = render_ms as u64,
                upload_ms = upload_start.elapsed().as_millis() as u64,
                kind = "scaleprompt",
                "earthquake: image timing"
            );
            if let Some(key) = &cache_key {
                let mut st = state.lock().await;
                st.persisted.quake_rendered_files.insert(
                    key.clone(),
                    RenderedQuakeFile {
                        file_id: file.id.clone(),
                        rendered_at: now_ms(),
                    },
                );
                // ここで persist しない — 投稿成功時の永続化に載せる
                // (先に保存すると未投稿の報告が処理済みとして残る)
            }
            (
                Some(file.id.clone()),
                RenderPerf {
                    render_ms: Some(render_ms as u64),
                    upload_ms: Some(upload_start.elapsed().as_millis() as u64),
                    cache_hit: false,
                },
            )
        }
        Err(e) => {
            tracing::warn!(error = %e, "earthquake: scaleprompt image upload failed");
            (None, RenderPerf::default())
        }
    }
}

fn find_matching_earthquake_event(
    st: &EqState,
    data: &P2PQuakeEarthquakeData,
) -> Option<EarthquakeEvent> {
    let eq = data.earthquake.as_ref()?;
    let hypocenter = eq.hypocenter.as_ref()?;
    // 震源名が空だと contains("") が常に真になり、任意の EEW イベントに
    // 誤マッチする。照合不能として扱う。
    if hypocenter.name.trim().is_empty() {
        return None;
    }
    let minute: String = eq
        .time
        .chars()
        .filter(char::is_ascii_digit)
        .take(12)
        .collect();
    let mut best: Option<EarthquakeEvent> = None;

    for event in st.persisted.active_events.values() {
        if !event.event_id.starts_with(&minute) {
            continue;
        }
        let event_hypocenter = st
            .persisted
            .last_earthquake_data
            .get(&event.event_id)
            .and_then(|v| v.get("Hypocenter"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !event_hypocenter.is_empty()
            && event_hypocenter != hypocenter.name
            && !event_hypocenter.contains(&hypocenter.name)
            && !hypocenter.name.contains(&event_hypocenter)
        {
            continue;
        }
        if best
            .as_ref()
            .is_none_or(|b| event.last_update > b.last_update)
        {
            best = Some(event.clone());
        }
    }
    best
}

async fn handle_p2p_quake_earthquake_data(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    raw: &serde_json::Value,
) {
    let started = std::time::Instant::now();
    let mut normalized = raw.clone();
    if !normalize_p2p_id_fields(&mut normalized) || !validate_p2p_quake_earthquake_data(&normalized)
    {
        tracing::warn!("earthquake: invalid p2p earthquake data");
        return;
    }
    let Ok(data) = serde_json::from_value::<P2PQuakeEarthquakeData>(normalized) else {
        return;
    };
    if ctx
        .runtime
        .config
        .earthquake_warning_section()
        .and_then(|k| k.earthquake_info_enabled)
        == Some(false)
    {
        return;
    }
    let issue_type = data.issue.as_ref().map_or("", |i| i.r#type.as_str());
    // 震度速報 (ScalePrompt) は震源未確定のため hypocenter を持たない — 専用パス
    if issue_type == "ScalePrompt" {
        handle_p2p_scaleprompt(ctx, state, &data).await;
        return;
    }
    let Some(eq) = &data.earthquake else { return };
    let Some(hypocenter) = &eq.hypocenter else {
        return;
    };

    if !["DetailScale", "ScaleAndDestination"].contains(&issue_type) {
        let mut st = state.lock().await;
        st.persisted
            .processed_earthquake_ids
            .insert(data.id.clone(), now_ms());
        persist_state(ctx, &st).await;
        return;
    }

    {
        // check-and-claim を同一ロック内で行う — 別々だと同時到着で二重投稿する
        let mut st = state.lock().await;
        if st.persisted.processed_earthquake_ids.contains_key(&data.id) {
            return;
        }
        st.persisted
            .processed_earthquake_ids
            .insert(data.id.clone(), now_ms());
    }

    let detail_key = earthquake_minute_location_key(&eq.time, &hypocenter.name);
    let (matched_event, detail_post) = {
        let st = state.lock().await;
        (
            find_matching_earthquake_event(&st, &data),
            st.persisted
                .detailed_earthquake_posts
                .get(&detail_key)
                .cloned(),
        )
    };
    // EEW/速報/前回詳細の存在は投稿要否の文脈としてだけ使い、返信ツリーには繋がない。
    let scaleprompt_reply = {
        let st = state.lock().await;
        find_matching_scaleprompt_post(&st, &data)
    };
    let has_prior_context =
        matched_event.is_some() || detail_post.is_some() || scaleprompt_reply.is_some();
    let threshold = report_threshold(ctx);
    let should_post = has_prior_context || should_report_p2p_quake_earthquake(&data, &threshold);

    {
        let mut st = state.lock().await;
        st.persisted
            .processed_earthquake_ids
            .insert(data.id.clone(), now_ms());
        st.persisted
            .detailed_earthquake_keys
            .insert(detail_key.clone(), now_ms());
    }

    if !should_post {
        let st = state.lock().await;
        persist_state(ctx, &st).await;
        tracing::info!(hypocenter = %hypocenter.name, "earthquake: p2p detail below threshold");
        return;
    }

    let text = generate_p2p_quake_earthquake_info_message(&data);
    let (file_id, perf) = render_and_upload_quake_map(ctx, state, &data).await;
    let has_image = file_id.is_some();
    let post_start = std::time::Instant::now();
    match post_note_with_file(ctx, &text, None, file_id).await {
        Ok(post_id) => {
            let post_ms = post_start.elapsed().as_millis() as u64;
            let total_ms = started.elapsed().as_millis() as u64;
            let mut st = state.lock().await;
            st.persisted
                .detailed_earthquake_posts
                .insert(detail_key, post_id.clone());
            st.persisted
                .p2p_info_posted_keys
                .insert(p2p_detail_posted_key(eq, hypocenter), now_ms());
            persist_state(ctx, &st).await;
            drop(st);
            tracing::info!(
                hypocenter = %hypocenter.name,
                total_ms = total_ms,
                "earthquake: p2p detail posted"
            );
            // 計測リプライ (独立 — チェイン対象にしない)。画像がある場合のみ
            if has_image {
                spawn_perf_stats(
                    ctx,
                    post_id.clone(),
                    "震源・震度情報マップ",
                    perf,
                    post_ms,
                    total_ms,
                );
            }
        }
        Err(e) => {
            let mut st = state.lock().await;
            st.persisted.processed_earthquake_ids.remove(&data.id);
            // 添付ファイル起因の失敗に備えて画像キャッシュも無効化する
            // (drive で削除済みだと再投稿も同じ ID で失敗し続ける)
            let cache_prefix: String = eq
                .time
                .chars()
                .filter(char::is_ascii_digit)
                .take(12)
                .collect();
            st.persisted
                .quake_rendered_files
                .retain(|k, _| !k.starts_with(&cache_prefix));
            // scaleprompt と同じく claim をロールバックし再送でのリトライを許可
            st.persisted.processed_earthquake_ids.remove(&data.id);
            persist_state(ctx, &st).await;
            tracing::warn!(error = %e, "earthquake: p2p detail post failed");
        }
    }
}

// ===== JMA XML フィード =====

fn find_jma_xml_reply_target(
    st: &EqState,
    event_id: Option<&str>,
    origin_time: Option<&str>,
    hypocenter_name: Option<&str>,
) -> Option<String> {
    if let Some(event_id) = event_id {
        if let Some(event) = st.persisted.active_events.get(event_id) {
            if !event.latest_post_id.is_empty() {
                return Some(event.latest_post_id.clone());
            }
            if !event.initial_post_id.is_empty() {
                return Some(event.initial_post_id.clone());
            }
        }
        let ambiguous = earthquake_info_event_is_ambiguous(st, event_id);
        if !ambiguous {
            if let Some(info) = st.persisted.earthquake_info_events.get(event_id) {
                if let Some(post) = &info.initial_post_id {
                    return Some(post.clone());
                }
            }
            if let Some(post) = st
                .persisted
                .detailed_earthquake_posts
                .get(&format!("event:{event_id}"))
            {
                return Some(post.clone());
            }
        }
    }
    if let (Some(origin), Some(hypo)) = (origin_time, hypocenter_name) {
        let key = earthquake_minute_location_key(origin, hypo);
        if !detail_key_collision_exists(st, &key) {
            return st.persisted.detailed_earthquake_posts.get(&key).cloned();
        }
    }
    None
}

async fn post_jma_xml_report(
    ctx: &ModuleContext,
    report: &JmaXmlReport,
    reply_id: Option<String>,
) -> Result<String, String> {
    let text = format_jma_xml_supplement_message(report);
    post_note(ctx, &text, reply_id).await
}

async fn defer_jma_xml_report(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    entry: &JmaXmlFeedEntry,
    report: &JmaXmlReport,
) {
    let mut st = state.lock().await;
    st.persisted.processed_jma_xml_ids.remove(&entry.id);
    let now = now_ms();
    let first_attempt = st
        .persisted
        .pending_jma_xml_entries
        .get(&entry.id)
        .map_or(now, |p| p.first_attempt);
    st.persisted.pending_jma_xml_entries.insert(
        entry.id.clone(),
        PendingJmaXmlEntry {
            entry_json: serde_json::json!({
                "id": entry.id,
                "title": entry.title,
                "updated": entry.updated,
                "url": entry.url,
                "product": entry.product,
            }),
            report_json: serde_json::json!({
                "id": report.id,
                "url": report.url,
                "product": report.product,
                "title": report.title,
                "controlStatus": report.control_status,
                "reportDateTime": report.report_date_time,
                "eventId": report.event_id,
                "infoType": report.info_type,
                "serial": report.serial,
                "originTime": report.origin_time,
                "hypocenterName": report.hypocenter_name,
                "magnitude": report.magnitude,
                "maxIntensity": report.max_intensity,
                "maxLongPeriod": report.max_long_period,
                "longPeriodAreas": report.long_period_areas,
                "longPeriodAreaCount": report.long_period_area_count,
                "comments": report.comments,
                "headlineText": report.headline_text,
                "bodyText": report.body_text,
            }),
            first_attempt,
            last_attempt: now,
        },
    );
    persist_state(ctx, &st).await;
}

fn report_from_json(v: &serde_json::Value) -> JmaXmlReport {
    // 永続化した JSON から復元
    let s = |key: &str| {
        v.get(key)
            .and_then(|x| x.as_str())
            .map(std::string::ToString::to_string)
    };
    let arr = |key: &str| {
        v.get(key).and_then(|x| x.as_array()).map_or_default(|a| {
            a.iter()
                .filter_map(|i| i.as_str().map(std::string::ToString::to_string))
                .collect()
        })
    };
    JmaXmlReport {
        id: s("id").unwrap_or_default(),
        url: s("url").unwrap_or_default(),
        product: s("product").unwrap_or_default(),
        title: s("title").unwrap_or_default(),
        control_status: s("controlStatus"),
        report_date_time: s("reportDateTime"),
        event_id: s("eventId"),
        info_type: s("infoType"),
        serial: s("serial"),
        origin_time: s("originTime"),
        hypocenter_name: s("hypocenterName"),
        magnitude: s("magnitude"),
        max_intensity: s("maxIntensity"),
        max_long_period: s("maxLongPeriod"),
        long_period_areas: arr("longPeriodAreas"),
        long_period_area_count: v
            .get("longPeriodAreaCount")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as usize,
        comments: arr("comments"),
        headline_text: s("headlineText"),
        body_text: s("bodyText"),
    }
}

fn entry_from_json(v: &serde_json::Value) -> JmaXmlFeedEntry {
    let s = |key: &str| {
        v.get(key)
            .and_then(|x| x.as_str())
            .map_or_default(std::string::ToString::to_string)
    };
    JmaXmlFeedEntry {
        id: s("id"),
        title: s("title"),
        updated: s("updated"),
        url: s("url"),
        product: s("product"),
    }
}

async fn fetch_text(ctx: &ModuleContext, url: &str) -> Result<String, String> {
    let client = ai_misskey::bundled_roots_client_builder()
        .timeout(std::time::Duration::from_secs(10))
        .user_agent(user_agent_http(ctx))
        .build()
        .map_err(|e| e.to_string())?;
    let res = client.get(url).send().await.map_err(|e| e.to_string())?;
    res.text().await.map_err(|e| e.to_string())
}

async fn process_jma_xml_entry(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    entry: &JmaXmlFeedEntry,
) {
    {
        let mut st = state.lock().await;
        st.persisted
            .processed_jma_xml_ids
            .insert(entry.id.clone(), now_ms());
    }

    // feed の href を無検証で GET すると任意 URL フェッチに使えるため
    // JMA の配信ドメイン + https に限定する (EQ-CORE-12)
    let url_ok = url::Url::parse(&entry.url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some_and(|h| {
                let h = h.to_lowercase();
                h == "data.jma.go.jp" || h == "www.data.jma.go.jp"
            })
    });
    if !url_ok {
        tracing::warn!(url = %entry.url, "earthquake: JMA XML entry URL is not a trusted JMA host, skipping");
        return;
    }

    let report = match fetch_text(ctx, &entry.url).await {
        Ok(xml) => parse_jma_xml_report(&xml, entry),
        Err(e) => {
            let mut st = state.lock().await;
            st.persisted.processed_jma_xml_ids.remove(&entry.id);
            st.failed_jma_xml_ids.insert(entry.id.clone(), now_ms());
            persist_state(ctx, &st).await;
            tracing::warn!(error = %e, "earthquake: jma xml fetch failed");
            return;
        }
    };

    if !is_jma_xml_supplemental_report(&report) {
        let st = state.lock().await;
        persist_state(ctx, &st).await;
        return;
    }

    let reply_id = {
        let st = state.lock().await;
        find_jma_xml_reply_target(
            &st,
            report.event_id.as_deref(),
            report.origin_time.as_deref(),
            report.hypocenter_name.as_deref(),
        )
    };
    let Some(reply_id) = reply_id else {
        defer_jma_xml_report(ctx, state, entry, &report).await;
        tracing::info!("earthquake: jma xml supplement deferred (no reply target yet)");
        return;
    };

    match post_jma_xml_report(ctx, &report, Some(reply_id)).await {
        Ok(_) => {
            let mut st = state.lock().await;
            st.persisted.pending_jma_xml_entries.remove(&entry.id);
            persist_state(ctx, &st).await;
            tracing::info!("earthquake: jma xml supplement posted");
        }
        Err(e) => {
            defer_jma_xml_report(ctx, state, entry, &report).await;
            tracing::warn!(error = %e, "earthquake: jma xml post failed");
        }
    }
}

async fn process_pending_jma_xml_entry(
    ctx: &ModuleContext,
    state: &Arc<Mutex<EqState>>,
    id: &str,
    _entry: &JmaXmlFeedEntry,
    report: &JmaXmlReport,
) {
    let reply_id = {
        let st = state.lock().await;
        find_jma_xml_reply_target(
            &st,
            report.event_id.as_deref(),
            report.origin_time.as_deref(),
            report.hypocenter_name.as_deref(),
        )
    };
    let Some(reply_id) = reply_id else {
        let mut st = state.lock().await;
        if let Some(p) = st.persisted.pending_jma_xml_entries.get_mut(id) {
            p.last_attempt = now_ms();
        }
        persist_state(ctx, &st).await;
        return;
    };

    match post_jma_xml_report(ctx, report, Some(reply_id)).await {
        Ok(_) => {
            let mut st = state.lock().await;
            st.persisted.pending_jma_xml_entries.remove(id);
            st.persisted
                .processed_jma_xml_ids
                .insert(id.to_string(), now_ms());
            persist_state(ctx, &st).await;
            tracing::info!("earthquake: pending jma xml supplement posted");
        }
        Err(e) => {
            let mut st = state.lock().await;
            if let Some(p) = st.persisted.pending_jma_xml_entries.get_mut(id) {
                p.last_attempt = now_ms();
            }
            persist_state(ctx, &st).await;
            tracing::warn!(error = %e, "earthquake: pending jma xml post failed");
        }
    }
}

async fn initialize_jma_xml_baseline(ctx: &ModuleContext, state: &Arc<Mutex<EqState>>) {
    {
        let st = state.lock().await;
        if !st.persisted.processed_jma_xml_ids.is_empty()
            || !st.persisted.detailed_earthquake_posts.is_empty()
            || !st.persisted.earthquake_info_events.is_empty()
        {
            return;
        }
    }
    let url = ctx
        .runtime
        .config
        .earthquake_warning_section()
        .and_then(|k| k.jma_xml_feed_url.clone())
        .unwrap_or_else(|| "https://www.data.jma.go.jp/developer/xml/feed/eqvol.xml".to_string());
    match fetch_text(ctx, &url).await {
        Ok(xml) => {
            let mut st = state.lock().await;
            for entry in parse_jma_xml_feed(&xml) {
                st.persisted
                    .processed_jma_xml_ids
                    .insert(entry.id, now_ms());
            }
            persist_state(ctx, &st).await;
            tracing::info!("earthquake: jma xml baseline initialized");
        }
        Err(e) => tracing::warn!(error = %e, "earthquake: jma xml baseline fetch failed"),
    }
}

async fn process_jma_xml_feed(ctx: &ModuleContext, state: &Arc<Mutex<EqState>>) {
    let now = now_ms();
    let stale_before = now - 24 * 60 * 60 * 1000;

    // 失敗/保留のクリーンアップ (TS parity)
    {
        let mut st = state.lock().await;
        let failed_ids: Vec<String> = st.failed_jma_xml_ids.keys().cloned().collect();
        for id in failed_ids {
            if st
                .failed_jma_xml_ids
                .get(&id)
                .is_some_and(|t| *t < stale_before)
            {
                st.failed_jma_xml_ids.remove(&id);
            }
        }
        let pending_ids: Vec<String> = st
            .persisted
            .pending_jma_xml_entries
            .keys()
            .cloned()
            .collect();
        for id in pending_ids {
            let stale = st
                .persisted
                .pending_jma_xml_entries
                .get(&id)
                .is_some_and(|p| p.first_attempt < stale_before);
            if stale {
                st.persisted.pending_jma_xml_entries.remove(&id);
            }
        }
    }

    // 保留分の再処理 (60秒以上前のもの、古い順)
    let due: Vec<(String, JmaXmlFeedEntry, JmaXmlReport)> = {
        let st = state.lock().await;
        let mut items: Vec<_> = st
            .persisted
            .pending_jma_xml_entries
            .iter()
            .filter(|(_, p)| now - p.last_attempt >= 60 * 1000)
            .map(|(id, p)| {
                (
                    id.clone(),
                    entry_from_json(&p.entry_json),
                    report_from_json(&p.report_json),
                )
            })
            .collect();
        items.sort_by_key(|(_, _, r)| {
            r.report_date_time
                .as_deref()
                .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
                .map_or(0, |dt| dt.timestamp_millis())
        });
        items
    };
    for (id, entry, report) in due {
        process_pending_jma_xml_entry(ctx, state, &id, &entry, &report).await;
    }

    let url = ctx
        .runtime
        .config
        .earthquake_warning_section()
        .and_then(|k| k.jma_xml_feed_url.clone())
        .unwrap_or_else(|| "https://www.data.jma.go.jp/developer/xml/feed/eqvol.xml".to_string());
    let xml = match fetch_text(ctx, &url).await {
        Ok(x) => x,
        Err(e) => {
            tracing::warn!(error = %e, "earthquake: jma xml feed fetch failed");
            return;
        }
    };

    let mut entries: Vec<JmaXmlFeedEntry> = {
        let st = state.lock().await;
        parse_jma_xml_feed(&xml)
            .into_iter()
            .filter(|e| ["VXSE53", "VXSE61", "VXSE62"].contains(&e.product.as_str()))
            .filter(|e| !st.persisted.processed_jma_xml_ids.contains_key(&e.id))
            .filter(|e| !st.persisted.pending_jma_xml_entries.contains_key(&e.id))
            .filter(|e| {
                st.failed_jma_xml_ids
                    .get(&e.id)
                    .is_none_or(|t| now - t >= 10 * 60 * 1000)
            })
            .collect()
    };
    entries.sort_by_key(|e| e.updated.clone());
    entries.truncate(3);

    for entry in entries {
        process_jma_xml_entry(ctx, state, &entry).await;
    }
}

// ===== クリーンアップ (TS cleanupState parity) =====

async fn cleanup_state(ctx: &ModuleContext, state: &Arc<Mutex<EqState>>) {
    let now = now_ms();
    let mut st = state.lock().await;
    st.wolfx_tsunami_skip_log_signatures.clear();

    let expired_events: Vec<String> = st
        .persisted
        .active_events
        .iter()
        .filter(|(_, e)| {
            let ttl = if e.is_final || e.is_cancel {
                TERMINAL_EVENT_TTL_MS
            } else {
                ACTIVE_EVENT_TTL_MS
            };
            now - e.last_update > ttl
        })
        .map(|(id, _)| id.clone())
        .collect();
    for id in expired_events {
        st.persisted.active_events.remove(&id);
        st.persisted.last_earthquake_data.remove(&id);
    }

    let info_ids: Vec<String> = st
        .persisted
        .earthquake_info_events
        .keys()
        .cloned()
        .collect();
    for id in info_ids {
        let expired = st
            .persisted
            .earthquake_info_events
            .get(&id)
            .is_some_and(|e| now - e.last_update > EARTHQUAKE_INFO_TTL_MS);
        if expired {
            st.persisted.earthquake_info_events.remove(&id);
        }
    }
    let active_info_ids: HashSet<String> = st
        .persisted
        .earthquake_info_events
        .keys()
        .cloned()
        .collect();
    st.wolfx_info_fallback_generations.retain(|key, _| {
        key.split_once('|')
            .is_some_and(|(id, _)| active_info_ids.contains(id))
    });
    st.wolfx_info_fallback_sequences
        .retain(|id, _| active_info_ids.contains(id));

    // event: プレフィックスの detailPost は対応する info event が残っている間だけ
    let orphan_keys: Vec<String> = st
        .persisted
        .detailed_earthquake_posts
        .keys()
        .filter(|k| {
            k.starts_with("event:") && !st.persisted.earthquake_info_events.contains_key(&k[6..])
        })
        .cloned()
        .collect();
    for key in orphan_keys {
        st.persisted.detailed_earthquake_posts.remove(&key);
    }

    let pe_ids: Vec<String> = st
        .persisted
        .processed_earthquake_ids
        .keys()
        .cloned()
        .collect();
    for id in pe_ids {
        let expired = st
            .persisted
            .processed_earthquake_ids
            .get(&id)
            .is_some_and(|t| now - *t > EARTHQUAKE_INFO_TTL_MS);
        if expired {
            st.persisted.processed_earthquake_ids.remove(&id);
        }
    }
    let sp_ids: Vec<String> = st
        .persisted
        .processed_scaleprompt_ids
        .keys()
        .cloned()
        .collect();
    for id in sp_ids {
        let expired = st
            .persisted
            .processed_scaleprompt_ids
            .get(&id)
            .is_some_and(|t| now - *t > EARTHQUAKE_INFO_TTL_MS);
        if expired {
            st.persisted.processed_scaleprompt_ids.remove(&id);
        }
    }

    let expired_detail_keys: Vec<String> = st
        .persisted
        .detailed_earthquake_keys
        .iter()
        .filter(|(_, t)| now - *t > EARTHQUAKE_INFO_TTL_MS)
        .map(|(k, _)| k.clone())
        .collect();
    for key in expired_detail_keys {
        st.persisted.detailed_earthquake_keys.remove(&key);
        st.persisted.detailed_earthquake_posts.remove(&key);
    }

    let expired_p2p_info_keys: Vec<String> = st
        .persisted
        .p2p_info_posted_keys
        .iter()
        .filter(|(_, t)| now - *t > EARTHQUAKE_INFO_TTL_MS)
        .map(|(k, _)| k.clone())
        .collect();
    for key in expired_p2p_info_keys {
        st.persisted.p2p_info_posted_keys.remove(&key);
    }

    let ts_keys: Vec<String> = st.persisted.wolfx_tsunami_events.keys().cloned().collect();
    for key in ts_keys {
        let expired = st
            .persisted
            .wolfx_tsunami_events
            .get(&key)
            .is_some_and(|e| now - e.last_update > EARTHQUAKE_INFO_TTL_MS);
        if expired {
            st.persisted.wolfx_tsunami_events.remove(&key);
        }
    }

    let pt_ids: Vec<String> = st.persisted.processed_tsunami_ids.keys().cloned().collect();
    for id in pt_ids {
        let expired = st
            .persisted
            .processed_tsunami_ids
            .get(&id)
            .is_some_and(|t| now - *t > 24 * 60 * 60 * 1000);
        if expired {
            st.persisted.processed_tsunami_ids.remove(&id);
        }
    }

    persist_state(ctx, &st).await;
}

// ===== メッセージディスパッチ =====

/// 強震モニタ揺れ検知ループ — 1秒ごとに最新フレームを取得し、
/// 検知エンジンで確定したイベントを home+localOnly で投稿する。
/// 観測値由来なので公開範囲は厳格に絞る (perf リプライと同じ運用)
async fn run_shake_detection_loop(ctx: ModuleContext) {
    use kyoshin_detect::ShakeDetectionEngine;

    let mut engine = ShakeDetectionEngine::new();
    let client = match ai_misskey::bundled_roots_client_builder()
        .timeout(std::time::Duration::from_millis(2500))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "shake-detect: http client init failed");
            return;
        }
    };
    let mut last_frame_key = String::new();
    tracing::info!("shake-detect: loop started (10秒の履歴ウォームアップ後に検知開始)");
    // interval を使う — sleep だと取得・投稿の処理時間だけ周期が延びて
    // フレームが抜け、短い揺れを見逃しうる (レビュー指摘)
    let mut timer = tokio::time::interval(std::time::Duration::from_secs(1));
    loop {
        timer.tick().await;
        let now_jst = chrono::Utc::now() + chrono::Duration::hours(9);
        // 配信遅延 (1-2秒) を考慮して 2 秒前のフレームを狙う
        let t = now_jst - chrono::Duration::seconds(2);
        let frame_key = t.format("%Y%m%d%H%M%S").to_string();
        if frame_key == last_frame_key {
            continue;
        }
        let Some(frame) = kyoshin::fetch_intensity_map_at(&client, t).await else {
            continue;
        };
        last_frame_key = frame_key;
        engine.process_frame(&frame, now_ms());
        let confirmed = engine.take_unnotified_confirmed();
        for evt_idx in confirmed {
            post_shake_detection(&ctx, &engine, evt_idx, &frame).await;
        }
    }
}

/// 検知イベントの投稿 — 地域別最大震度 + 状況マップ画像
async fn post_shake_detection(
    ctx: &ModuleContext,
    engine: &kyoshin_detect::ShakeDetectionEngine,
    evt_idx: usize,
    frame: &[Option<f64>],
) {
    let max_intensity = engine.max_intensity(evt_idx);
    let regions = engine.region_max_intensities(evt_idx);
    if regions.is_empty() {
        return;
    }
    let region_lines: Vec<String> = regions
        .iter()
        .take(5)
        .map(|(r, i)| format!("{r} 震度{i:.1}程度"))
        .collect();
    let text = format!(
        "**【揺れを検知】** (強震モニタ観測値より)

{}

※強震モニタの観測値から揺れを検出したもので、緊急地震速報や気象庁の情報ではありません",
        region_lines.join(
            "
"
        )
    );

    let png = kyoshin_detect::render_detection_map(engine, evt_idx, frame, max_intensity, &regions);
    let file_id = if let Some(png) = png {
        match ctx
            .runtime
            .api
            .upload_drive_file(png, "shake_detection.png", "image/png")
            .await
        {
            Ok(f) => Some(f.id),
            Err(e) => {
                tracing::warn!(error = %e, "shake-detect: image upload failed");
                None
            }
        }
    } else {
        None
    };

    let result = ctx
        .runtime
        .api
        .create_note(ai_misskey::CreateNote {
            text: Some(text),
            visibility: Some("home".to_string()),
            local_only: Some(true),
            file_ids: file_id.map(|f| vec![f]),
            ..Default::default()
        })
        .await;
    match result {
        Ok(_) => tracing::info!(
            max_intensity,
            regions = regions.len(),
            "shake-detect: detection posted"
        ),
        Err(e) => tracing::warn!(error = %e, "shake-detect: post failed"),
    }
}

/// 1つの websocket チャネルの受信ループ。
/// メッセージの type に応じてハンドラへ振り分ける
async fn run_socket_loop(
    ctx: ModuleContext,
    state: Arc<Mutex<EqState>>,
    options: ManagedSocketOptions,
    kind: SocketKind,
) {
    let shutdown = ctx.runtime.shutdown_token();
    let mut rx = spawn_managed_socket(options, shutdown);
    while let Some(event) = rx.recv().await {
        match event {
            SocketEvent::Message(text) => {
                let parsed: serde_json::Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                if is_heartbeat(&parsed)
                    || parsed.get("type").and_then(|t| t.as_str()) == Some("pong")
                {
                    continue;
                }
                let msg_type = parsed.get("type").and_then(|t| t.as_str()).unwrap_or("");
                match kind {
                    SocketKind::Eew => {
                        if msg_type == "jma_eew" {
                            handle_earthquake_data(&ctx, &state, &parsed).await;
                        }
                    }
                    SocketKind::EqList => {
                        if msg_type == "jma_eqlist" {
                            process_earthquake_info_data(&ctx, &state, &parsed).await;
                        }
                    }
                    SocketKind::Tsunami => {
                        if msg_type == "jma_tsunami" {
                            process_wolfx_tsunami_data(&ctx, &state, &parsed).await;
                        }
                    }
                    SocketKind::SpecialEq => {
                        if msg_type == "jma_special_eq" {
                            process_wolfx_special_eq_data(&ctx, &state, &parsed).await;
                        }
                    }
                    SocketKind::P2P => {
                        let code = parsed
                            .get("code")
                            .and_then(serde_json::Value::as_i64)
                            .unwrap_or(0);
                        if code == 552 && should_use_p2p_tsunami_fallback(&ctx, &state).await {
                            handle_tsunami_data(&ctx, &state, &parsed).await;
                        } else if code == 551 {
                            handle_p2p_quake_earthquake_data(&ctx, &state, &parsed).await;
                        }
                    }
                }
            }
            SocketEvent::Connected => {
                tracing::info!(kind = ?kind, "earthquake: websocket connected");
                if kind == SocketKind::Tsunami {
                    state.lock().await.wolfx_tsunami_started_at = now_ms();
                }
            }
            SocketEvent::Disconnected => {
                tracing::info!(kind = ?kind, "earthquake: websocket disconnected");
            }
            SocketEvent::GaveUp => {
                tracing::warn!(kind = ?kind, "earthquake: websocket gave up reconnecting");
                // ソケット側はクールダウン後に再接続を続けるため、
                // イベントループは終了させない (EEW/P2P を永久停止させない)。
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SocketKind {
    Eew,
    EqList,
    Tsunami,
    SpecialEq,
    P2P,
}

#[async_trait]
impl Module for EarthquakeWarningModule {
    fn name(&self) -> &'static str {
        "earthquake_warning"
    }

    async fn install(&self, ctx: &ModuleContext) -> anyhow::Result<InstallOutcome> {
        if ctx
            .runtime
            .config
            .earthquake_warning_section()
            .and_then(|k| k.enabled)
            != Some(true)
        {
            return Ok(InstallOutcome::Disabled);
        }

        restore_state(ctx, &self.state).await;

        // フォントキャッシュを起動時に温める — 初回の画像描画 (速報初報) が
        // ネットワーク取得でブロックされるのを防ぐ
        std::thread::spawn(ai_render::text::warm_font_cache);

        let wolfx_ws_url = ctx
            .runtime
            .config
            .earthquake_warning_section()
            .and_then(|k| k.wolfx_web_socket_url.clone())
            .unwrap_or_else(|| "wss://ws-api.wolfx.jp/jma_eew".to_string());

        // EEW (jma_eew)
        {
            let ctx2 = ctx.clone();
            let state = self.state.clone();
            let opts = socket_options(ctx, wolfx_ws_url, "WolfxEEW");
            ctx.spawn(async move {
                run_socket_loop(ctx2, state, opts, SocketKind::Eew).await;
            });
        }

        // 地震情報 (jma_eqlist)
        if ctx
            .runtime
            .config
            .earthquake_warning_section()
            .and_then(|k| k.earthquake_info_enabled)
            != Some(false)
        {
            let ctx2 = ctx.clone();
            let state = self.state.clone();
            let state2 = self.state.clone();
            ctx.spawn(async move {
                initialize_earthquake_info_baseline(&ctx2, &state2).await;
            });
            let ctx3 = ctx.clone();
            let opts = socket_options(
                ctx,
                ctx.runtime
                    .config
                    .earthquake_warning_section()
                    .and_then(|k| k.wolfx_earthquake_info_web_socket_url.clone())
                    .unwrap_or_else(|| "wss://ws-api.wolfx.jp/jma_eqlist".to_string()),
                "WolfxEqList",
            );
            ctx.spawn(async move {
                run_socket_loop(ctx3, state, opts, SocketKind::EqList).await;
            });
        }

        // Wolfx 津波
        if ctx
            .runtime
            .config
            .earthquake_warning_section()
            .and_then(|k| k.wolfx_tsunami_enabled)
            != Some(false)
        {
            let ctx2 = ctx.clone();
            let state = self.state.clone();
            let opts = socket_options(
                ctx,
                ctx.runtime
                    .config
                    .earthquake_warning_section()
                    .and_then(|k| k.wolfx_tsunami_web_socket_url.clone())
                    .unwrap_or_else(|| "wss://ws-api.wolfx.jp/jma_tsunami".to_string()),
                "WolfxTsunami",
            );
            ctx.spawn(async move {
                run_socket_loop(ctx2, state, opts, SocketKind::Tsunami).await;
            });
        }

        // Wolfx 特別地震情報
        if ctx
            .runtime
            .config
            .earthquake_warning_section()
            .and_then(|k| k.wolfx_special_eq_enabled)
            != Some(false)
        {
            let ctx2 = ctx.clone();
            let state = self.state.clone();
            let state2 = self.state.clone();
            let opts = socket_options(
                ctx,
                ctx.runtime
                    .config
                    .earthquake_warning_section()
                    .and_then(|k| k.wolfx_special_eq_web_socket_url.clone())
                    .unwrap_or_else(|| "wss://ws-api.wolfx.jp/jma_special_eq".to_string()),
                "WolfxSpecialEq",
            );
            ctx.spawn(async move {
                initialize_wolfx_special_eq_baseline(&ctx2, &state2).await;
                run_socket_loop(ctx2, state, opts, SocketKind::SpecialEq).await;
            });
        }

        // P2PQuake
        {
            let ctx2 = ctx.clone();
            let state = self.state.clone();
            let mut opts = socket_options(
                ctx,
                ctx.runtime
                    .config
                    .earthquake_warning_section()
                    .and_then(|k| k.p2p_web_socket_url.clone())
                    .unwrap_or_else(|| "wss://api.p2pquake.net/v2/ws".to_string()),
                "P2PQuake",
            );
            opts.heartbeat = None; // P2P は heartbeat なし (TS parity)
            ctx.spawn(async move {
                run_socket_loop(ctx2, state, opts, SocketKind::P2P).await;
            });
        }

        // JMA XML ポーリング
        if ctx
            .runtime
            .config
            .earthquake_warning_section()
            .and_then(|k| k.jma_xml_enabled)
            != Some(false)
        {
            let ctx2 = ctx.clone();
            let state = self.state.clone();
            let state2 = self.state.clone();
            let interval = ctx
                .runtime
                .config
                .earthquake_warning_section()
                .and_then(|k| k.jma_xml_poll_interval_ms)
                .map_or(60_000, |v| v as u64);
            ctx.spawn(async move {
                initialize_jma_xml_baseline(&ctx2, &state2).await;
                loop {
                    process_jma_xml_feed(&ctx2, &state).await;
                    tokio::time::sleep(std::time::Duration::from_millis(interval)).await;
                }
            });
        }

        // 強震モニタ揺れ検知 (個人利用ゲート) — EEW が出ていなくても
        // 観測値の上昇パターンから揺れを検出して投稿する
        if ctx
            .runtime
            .config
            .earthquake_warning_section()
            .and_then(|k| k.kyoshin_enabled)
            .unwrap_or(false)
        {
            let ctx2 = ctx.clone();
            ctx.spawn(async move {
                run_shake_detection_loop(ctx2).await;
            });
        }

        // クリーンアップ (10 分ごと、初回即時 — TS parity)
        {
            let ctx2 = ctx.clone();
            let state = self.state.clone();
            ctx.spawn(async move {
                loop {
                    cleanup_state(&ctx2, &state).await;
                    tokio::time::sleep(std::time::Duration::from_secs(600)).await;
                }
            });
        }

        Ok(InstallOutcome::Active)
    }

    async fn on_mention(
        &self,
        _ctx: &ModuleContext,
        _msg: &Message,
    ) -> anyhow::Result<MentionResult> {
        // TS parity: このモジュールはメンション応答を持たない
        Ok(MentionResult::Pass)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_quake_fixture(name: &str) -> P2PQuakeEarthquakeData {
        let path = format!("{}/testdata/quakes/{name}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(path).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn parse_p2p_time_works() {
        let ms = parse_p2p_time_ms("2026/12/18 21:55:00").unwrap();
        // JST 21:55 = UTC 12:55 — 1分後との差がちょうど 60秒であること
        let ms2 = parse_p2p_time_ms("2026/12/18 21:56:00").unwrap();
        assert_eq!(ms2 - ms, 60_000);
        assert!(ms > 0);
        assert!(parse_p2p_time_ms("invalid").is_none());
    }

    fn make_scaleprompt_state(entries: Vec<(&str, ScalepromptPost)>) -> EqState {
        let mut st = EqState::default();
        for (k, v) in entries {
            st.persisted
                .scaleprompt_posts
                .insert(k.to_string(), vec![v]);
        }
        st
    }

    fn detail_with_time(time: &str) -> P2PQuakeEarthquakeData {
        serde_json::from_value(serde_json::json!({
            "id": "test",
            "code": 551,
            "earthquake": {
                "time": time,
                "maxScale": 30,
                "hypocenter": {"name": "テスト震源", "depth": 10, "latitude": 35.0, "longitude": 139.0, "magnitude": 4.0}
            },
            "issue": {"type": "DetailScale", "time": time, "source": "気象庁"},
            "points": []
        }))
        .unwrap()
    }

    #[test]
    fn scaleprompt_matching_within_window() {
        let st = make_scaleprompt_state(vec![(
            "202612182155",
            ScalepromptPost {
                post_id: "note1".into(),
                posted_at: 0,
                occurrence_time: "2026/12/18 21:55:00".into(),
                areas: vec![],
            },
        )]);
        // 5分後の DetailScale はマッチする
        let data = detail_with_time("2026/12/18 22:00:00");
        assert_eq!(
            find_matching_scaleprompt_post(&st, &data),
            Some("note1".to_string())
        );
        // 30分後はマッチしない
        let data = detail_with_time("2026/12/18 22:25:01");
        assert_eq!(find_matching_scaleprompt_post(&st, &data), None);
    }

    #[test]
    fn scaleprompt_matching_across_hour_boundary() {
        let st = make_scaleprompt_state(vec![(
            "202612182359",
            ScalepromptPost {
                post_id: "note2".into(),
                posted_at: 0,
                occurrence_time: "2026/12/18 23:59:30".into(),
                areas: vec![],
            },
        )]);
        // 時またぎでも ±10分以内ならマッチする (chrono 実時間比較の効果)
        let data = detail_with_time("2026/12/19 00:05:00");
        assert_eq!(
            find_matching_scaleprompt_post(&st, &data),
            Some("note2".to_string())
        );
    }

    #[test]
    fn earthquake_second_digits_keeps_correction_precision() {
        assert_eq!(
            earthquake_second_digits("2026/12/21 16:59:05"),
            "20261221165905"
        );
        assert_eq!(
            earthquake_minute_digits("2026/12/21 16:59:05"),
            "202612211659"
        );
    }

    #[test]
    fn wolfx_fallback_keys_match_p2p_posted_keys() {
        let detail = load_quake_fixture("detailscale_chiba_20261221.json");
        let eq = detail.earthquake.as_ref().unwrap();
        let hypo = eq.hypocenter.as_ref().unwrap();
        let mut entry = WolfxEarthquakeListEntry {
            title: "震源・震度情報".into(),
            event_id: "20261221155403".into(),
            time: "2026/12/21 15:54".into(),
            time_full: "2026/12/21 15:54:00".into(),
            location: "千葉県東方沖".into(),
            magnitude: "4.3".into(),
            shindo: "3".into(),
            depth: "20km".into(),
            latitude: "35.8".into(),
            longitude: "140.9".into(),
            info: String::new(),
            pref: String::new(),
            addr: String::new(),
            scale: 0,
            is_area: None,
        };
        let detail_key = p2p_detail_posted_key(eq, hypo);
        assert_eq!(wolfx_fallback_p2p_key(&entry), Some(detail_key.clone()));

        let mut st = EqState::default();
        st.persisted
            .p2p_info_posted_keys
            .insert(detail_key.clone(), 1);
        assert!(should_suppress_wolfx_fallback(&st, &entry, &detail_key));
        // 訂正で内容が変われば旧キーとは別キーになり、旧投稿では抑止されない
        entry.magnitude = "4.8".into();
        let corrected_key = wolfx_fallback_p2p_key(&entry).unwrap();
        assert_ne!(corrected_key, detail_key);
        assert!(!should_suppress_wolfx_fallback(&st, &entry, &corrected_key));

        let scale = load_quake_fixture("scaleprompt_chiba_20261221.json");
        let scale_eq = scale.earthquake.as_ref().unwrap();
        entry.title = "震度速報".into();
        entry.magnitude = "4.3".into();
        entry.shindo = "3".into();
        let scale_key = p2p_scaleprompt_posted_key(scale_eq);
        assert_eq!(wolfx_fallback_p2p_key(&entry), Some(scale_key.clone()));
        let mut scale_state = EqState::default();
        scale_state
            .persisted
            .p2p_info_posted_keys
            .insert(scale_key.clone(), 1);
        assert!(should_suppress_wolfx_fallback(
            &scale_state,
            &entry,
            &scale_key
        ));
        entry.shindo = "4".into();
        let corrected_scale_key = wolfx_fallback_p2p_key(&entry).unwrap();
        assert_ne!(corrected_scale_key, scale_key);
        assert!(!should_suppress_wolfx_fallback(
            &scale_state,
            &entry,
            &corrected_scale_key
        ));
        // 詳細投稿済みなら同分の震度速報 fallback は抑止する
        assert!(should_suppress_wolfx_fallback(
            &st,
            &entry,
            &corrected_scale_key
        ));

        entry.title = "震源に関する情報".into();
        assert_eq!(wolfx_fallback_p2p_key(&entry), None);
    }

    #[test]
    fn image_cache_keys_separate_corrections_but_reuse_same_report() {
        let detail = load_quake_fixture("detailscale_chiba_20261221.json");
        let detail_key = detail_image_cache_key(&detail).unwrap();
        assert_eq!(detail_image_cache_key(&detail), Some(detail_key.clone()));
        let mut corrected = detail.clone();
        corrected.issue.as_mut().unwrap().time = "2026/12/21 16:59:04".into();
        let corrected_key = detail_image_cache_key(&corrected).unwrap();
        assert_ne!(detail_key, corrected_key);
        assert!(corrected_key.ends_with("|20261221165904"));

        let scale = load_quake_fixture("scaleprompt_chiba_20261221.json");
        let scale_key = scaleprompt_image_cache_key(&scale).unwrap();
        assert_eq!(scaleprompt_image_cache_key(&scale), Some(scale_key.clone()));
        let mut corrected_scale = scale.clone();
        corrected_scale.issue.as_mut().unwrap().time = "2026/12/21 16:59:04".into();
        assert_ne!(
            scale_key,
            scaleprompt_image_cache_key(&corrected_scale).unwrap()
        );
    }

    #[test]
    fn latest_fallback_sequence_blocks_stale_update() {
        let mut st = EqState::default();
        st.wolfx_info_fallback_sequences.insert("event".into(), 2);
        assert!(!is_latest_fallback_sequence(&st, "event", 1));
        assert!(is_latest_fallback_sequence(&st, "event", 2));
        assert!(is_latest_fallback_sequence(&st, "unknown", 1));
    }

    #[test]
    fn resume_pending_fallback_only_within_window() {
        let mut event = EarthquakeInfoEvent {
            event_id: "event".into(),
            signature: "sig".into(),
            initial_post_id: None,
            last_update: 1_000_000,
            fallback_pending_signature: Some("sig".into()),
            ..Default::default()
        };
        assert!(should_resume_wolfx_fallback(&event, 1_060_000));
        assert!(!should_resume_wolfx_fallback(&event, 2_000_000));
        event.initial_post_id = Some("post".into());
        assert!(should_resume_wolfx_fallback(&event, 1_060_000));
        event.fallback_pending_signature = None;
        assert!(!should_resume_wolfx_fallback(&event, 1_060_000));
    }

    #[test]
    fn baseline_is_idempotent_and_resumes_recent_pending() {
        let entry = WolfxEarthquakeListEntry {
            title: "震源・震度情報".into(),
            event_id: "20261221155403".into(),
            time: "2026/12/21 15:54".into(),
            time_full: "2026/12/21 15:54:00".into(),
            location: "千葉県東方沖".into(),
            magnitude: "4.3".into(),
            shindo: "3".into(),
            depth: "20km".into(),
            latitude: "35.8".into(),
            longitude: "140.9".into(),
            info: String::new(),
            pref: String::new(),
            addr: String::new(),
            scale: 0,
            is_area: None,
        };
        let signature = earthquake_info_signature(&entry);
        let mut st = EqState::default();
        st.persisted.earthquake_info_events.insert(
            entry.event_id.clone(),
            EarthquakeInfoEvent {
                event_id: entry.event_id.clone(),
                signature: signature.clone(),
                initial_post_id: Some("prior-post".into()),
                last_update: 1_000_000,
                fallback_pending_signature: Some(signature.clone()),
                ..Default::default()
            },
        );
        let first =
            apply_earthquake_info_baseline(&mut st, std::slice::from_ref(&entry), 1_060_000)
                .expect("first baseline initializes");
        assert_eq!(first.len(), 1);
        let resumed = &st.persisted.earthquake_info_events[&entry.event_id];
        assert_eq!(resumed.signature, "");
        assert_eq!(resumed.initial_post_id.as_deref(), Some("prior-post"));
        assert!(
            apply_earthquake_info_baseline(&mut st, std::slice::from_ref(&entry), 1_060_000)
                .is_none()
        );

        let mut baselined = EqState::default();
        baselined.persisted.earthquake_info_events.insert(
            entry.event_id.clone(),
            EarthquakeInfoEvent {
                event_id: entry.event_id.clone(),
                signature: signature.clone(),
                initial_post_id: None,
                last_update: 1_000_000,
                ..Default::default()
            },
        );
        let rescheduled = apply_earthquake_info_baseline(&mut baselined, &[entry], 1_060_000)
            .expect("first baseline initializes");
        assert!(rescheduled.is_empty());
    }

    #[test]
    fn baseline_does_not_bind_ambiguous_detail_post() {
        let base = WolfxEarthquakeListEntry {
            title: "震源・震度情報".into(),
            event_id: "event-a".into(),
            time: "2026/12/21 15:54".into(),
            time_full: "2026/12/21 15:54:00".into(),
            location: "千葉県東方沖".into(),
            magnitude: "4.3".into(),
            shindo: "3".into(),
            depth: "20km".into(),
            latitude: "35.8".into(),
            longitude: "140.9".into(),
            info: String::new(),
            pref: String::new(),
            addr: String::new(),
            scale: 0,
            is_area: None,
        };
        let mut other = base.clone();
        other.event_id = "event-b".into();
        let detail_key = earthquake_minute_location_key(&base.time_full, &base.location);
        let mut st = EqState::default();
        st.persisted
            .detailed_earthquake_posts
            .insert(detail_key.clone(), "detail-post".into());

        let rescheduled = apply_earthquake_info_baseline(&mut st, &[base, other], 1_000_000)
            .expect("first baseline initializes");

        assert!(rescheduled.is_empty());
        assert!(!st
            .persisted
            .detailed_earthquake_posts
            .contains_key("event:event-a"));
        assert!(!st
            .persisted
            .detailed_earthquake_posts
            .contains_key("event:event-b"));
        assert_eq!(
            st.persisted.earthquake_info_events["event-a"].initial_post_id,
            None
        );
        assert!(detail_key_collision_exists(&st, &detail_key));
    }

    #[test]
    fn jma_xml_reply_target_ignores_ambiguous_same_minute_detail() {
        let detail_key = earthquake_minute_location_key("2026/12/21 15:54:00", "千葉県東方沖");
        let mut st = EqState::default();
        for (event_id, post_id) in [("event-a", "post-a"), ("event-b", "post-b")] {
            st.persisted.earthquake_info_events.insert(
                event_id.into(),
                EarthquakeInfoEvent {
                    event_id: event_id.into(),
                    initial_post_id: Some(post_id.into()),
                    detail_key: detail_key.clone(),
                    ..Default::default()
                },
            );
            st.persisted
                .detailed_earthquake_posts
                .insert(format!("event:{event_id}"), post_id.into());
        }
        st.persisted
            .detailed_earthquake_posts
            .insert(detail_key, "post-b".into());

        assert_eq!(
            find_jma_xml_reply_target(&st, Some("event-a"), None, None),
            None
        );
        assert_eq!(
            find_jma_xml_reply_target(&st, None, Some("2026/12/21 15:54:00"), Some("千葉県東方沖")),
            None
        );

        st.persisted.earthquake_info_events.remove("event-b");
        assert_eq!(
            find_jma_xml_reply_target(&st, Some("event-a"), None, None),
            Some("post-a".into())
        );
    }

    #[test]
    fn scaleprompt_claim_does_not_block_detail_claim() {
        let mut persisted = PersistedData::default();
        assert!(persisted.claim_scaleprompt("quake-1", 100));
        assert!(!persisted.claim_scaleprompt("quake-1", 200));
        // 震度速報の後に届く DetailScale は同じ ID でも処理できること
        assert!(!persisted.processed_earthquake_ids.contains_key("quake-1"));
        // detail 側の claim は従来どおり独立して機能する
        persisted
            .processed_earthquake_ids
            .insert("quake-1".to_string(), 300);
        assert!(persisted.processed_earthquake_ids.contains_key("quake-1"));
        // 速報の失敗時はロールバックして再送できる
        persisted.release_scaleprompt("quake-1");
        assert!(persisted.claim_scaleprompt("quake-1", 400));
    }
}
