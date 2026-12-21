//! 強震モニタのリアルタイム震度から「揺れの検知」を行うエンジン。
//! EEW が出ていなくても、観測点の震度上昇パターンから揺れを検出する。
//!
//! アルゴリズムは KyoshinEewViewerIngen (ingen084) の ShakeDetectionEngine
//! の移植: 観測点ごとの震度履歴 (10フレーム) から上昇量を求め、近傍観測点の
//! 距離重み付きスコアと無反応ペナルティでノイズを抑止し、イベントの統合・
//! 確定・失効を管理する。パラメータも同じデフォルト値を使う。
//!
//! ⚠️ 観測値の公開転載は NIED 利用条件で禁じられているため、個人利用
//! (連合切断) ゲート `kyoshinEnabled` 配下でのみ動作させること。

use super::kyoshin::{self, KyoshinPoint};

// ---- パラメータ (KyoshinEewViewerIngen ShakeDetectionParameters のデフォルト)
const MAX_SEARCH_DISTANCE_KM: f64 = 60.0;
const PEAK_WEIGHT_DISTANCE_KM: f64 = 14.0;
const ISOLATED_THRESHOLD: f64 = 1.0;
const ISOLATED_DETECTION_DIFF: f64 = 1.4;
/// 全近傍欠測 ( degraded ) 時の二段階検知: 単発ノイズを落とすため
/// 通常より高い閾値を N フレーム連続で上回ることを要求する
const DEGRADED_DETECTION_DIFF: f64 = 2.0;
const DEGRADED_REQUIRED_FRAMES: u32 = 4;
const SCORE_THRESHOLD_RATIO: f64 = 0.333333;
const SCORE_INTENSITY_OFFSET: f64 = -0.8;
const MIN_DETECTION_DIFF: f64 = 0.2;
const NO_CHANGE_PENALTY_FACTOR: f64 = 0.25;
const MAX_NEAR_POINTS: usize = 50;
const HISTORY_COUNT: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EventLevel {
    Weaker,
    Weak,
    Medium,
    Strong,
    Stronger,
}

impl EventLevel {
    /// 震度からイベントレベルへ (C# GetLevel と同じ閾値)
    pub fn from_intensity(intensity: f64) -> Self {
        if intensity > 4.5 {
            Self::Stronger
        } else if intensity > 2.5 {
            Self::Strong
        } else if intensity > 0.5 {
            Self::Medium
        } else if intensity > -1.0 {
            Self::Weak
        } else {
            Self::Weaker
        }
    }

    /// 有効時間 (秒)
    pub fn expire_seconds(self) -> i64 {
        match self {
            Self::Stronger => 80,
            Self::Strong => 70,
            Self::Medium => 40,
            Self::Weak => 30,
            Self::Weaker => 20,
        }
    }

    /// イベント統合距離 (km)
    pub fn merge_distance_km(self) -> f64 {
        match self {
            Self::Stronger => 250.0,
            Self::Strong => 250.0,
            Self::Medium => 180.0,
            Self::Weak => 130.0,
            Self::Weaker => 90.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Stronger => "強い揺れ",
            Self::Strong => "やや強い揺れ",
            Self::Medium => "揺れ",
            Self::Weak => "弱い揺れ",
            Self::Weaker => "微弱な揺れ",
        }
    }
}

fn distance_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    // 簡易球面距離 — 検知用途 (数百km 以内) には十分な精度
    let lat = f64::midpoint(lat1, lat2);
    let dx = (lon1 - lon2).to_radians() * lat.to_radians().cos();
    let dy = (lat1 - lat2).to_radians();
    (dx * dx + dy * dy).sqrt() * 6371.0
}

/// 距離に基づく重み — 近すぎる観測点 (生活振動) と遠すぎる観測点 (相関低下)
/// の重みを下げる (C# CalculateDistanceWeight)
fn distance_weight(distance: f64) -> f64 {
    if distance <= PEAK_WEIGHT_DISTANCE_KM {
        distance / PEAK_WEIGHT_DISTANCE_KM
    } else {
        (MAX_SEARCH_DISTANCE_KM - distance) / (MAX_SEARCH_DISTANCE_KM - PEAK_WEIGHT_DISTANCE_KM)
    }
}

#[derive(Debug, Clone)]
struct NearPoint {
    index: usize,
    distance: f64,
    weight: f64,
}

/// 観測点の状態 (RealtimeObservationPoint の移植)
struct PointState {
    lat: f64,
    lon: f64,
    region: String,
    suspended: bool,
    /// 10フレームのリングバッファ。None は欠測 (透明・未取得)
    history: [Option<f64>; HISTORY_COUNT],
    position: usize,
    intensity_diff: f64,
    intensity_average: f64,
    has_valid_history: bool,
    is_tmp_disabled: bool,
    near_points: Vec<NearPoint>,
    /// 全近傍欠測時に高閾値を連続で上回ったフレーム数 (二段階検知)
    degraded_consecutive: u32,
    /// 所属イベント (events 内のインデックス)
    event: Option<usize>,
    evented_at_ms: i64,
    evented_expire_at_ms: i64,
}

impl PointState {
    fn new(p: &KyoshinPoint) -> Self {
        Self {
            lat: f64::from(p.lat),
            lon: f64::from(p.lon),
            region: p.region.clone(),
            suspended: p.suspended,
            history: [None; HISTORY_COUNT],
            position: 0,
            intensity_diff: 0.0,
            intensity_average: 0.0,
            has_valid_history: false,
            is_tmp_disabled: false,
            near_points: Vec::new(),
            degraded_consecutive: 0,
            event: None,
            evented_at_ms: 0,
            evented_expire_at_ms: i64::MIN,
        }
    }

    fn latest(&self) -> Option<f64> {
        self.history[self.position]
    }

    /// 履歴窓 (10フレーム) 内に1つでも受信データがあるか。
    /// 重み計算にはこれを使う — 直近1フレームだけだと一時欠測で離島扱いに
    /// 切り替わり単独ノイズが確定しうるが、永続的な欠測は除外したい
    /// (レビュー指摘の折衷)
    fn has_recent_data(&self) -> bool {
        self.history.iter().any(std::option::Option::is_some)
    }

    /// C# の LatestIntensity setter 相当: リングに格納し、上昇量と平均を更新。
    /// diff は履歴中で隣接する値の差の総和 (= 最新 - 最古のテレスコープ)、
    /// 平均は有効値の合計 / 履歴数 (欠測を 0 扱いにするクセもそのまま移植)
    fn update(&mut self, intensity: Option<f64>) {
        self.position = (self.position + 1) % HISTORY_COUNT;
        self.history[self.position] = intensity;

        let mut before: Option<f64> = None;
        let mut diff = 0.0;
        let mut total = 0.0;
        // 現在位置から古い方向へ (巻き返し込み) 辿る
        for step in 0..HISTORY_COUNT {
            let i = (self.position + HISTORY_COUNT - step) % HISTORY_COUNT;
            if let Some(v) = self.history[i] {
                if let Some(b) = before {
                    diff += b - v;
                }
                before = Some(v);
                total += v;
            }
        }
        self.intensity_diff = diff;
        self.intensity_average = total / HISTORY_COUNT as f64;
        if intensity.is_some() {
            self.has_valid_history = true;
        }
    }
}

/// 検出イベント (KyoshinEvent の移植)
#[derive(Debug, Clone)]
pub struct DetectedEvent {
    /// マージでインデックスがずれるため、処理中の同一性は id で追う
    pub id: u64,
    pub level: EventLevel,
    pub created_at_ms: i64,
    points: Vec<usize>,
    pub confirmed: bool,
    /// 最高レベルを検出した地域
    pub peak_regions: Vec<String>,
    top_left: (f64, f64),
    bottom_right: (f64, f64),
    /// 通知済みか (1イベント1投稿)
    pub notified: bool,
}

impl DetectedEvent {
    pub fn point_count(&self) -> usize {
        self.points.len()
    }

    pub fn center(&self) -> (f64, f64) {
        (
            f64::midpoint(self.top_left.0, self.bottom_right.0),
            f64::midpoint(self.top_left.1, self.bottom_right.1),
        )
    }

    pub fn bbox(&self) -> ((f64, f64), (f64, f64)) {
        (self.top_left, self.bottom_right)
    }
}

/// 検出エンジン本体
pub struct ShakeDetectionEngine {
    points: Vec<PointState>,
    pub events: Vec<DetectedEvent>,
    next_event_id: u64,
}

impl Default for ShakeDetectionEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ShakeDetectionEngine {
    /// 観測点マスタから初期化し近傍観測点を前計算する
    pub fn new() -> Self {
        let master = kyoshin::observation_points();
        let mut points: Vec<PointState> = master.iter().map(PointState::new).collect();
        // 近傍観測点の前計算: 60km 以内を距離順で最大50点、重み付き
        let coords: Vec<(f64, f64, bool)> =
            points.iter().map(|p| (p.lat, p.lon, p.suspended)).collect();
        for (i, point) in points.iter_mut().enumerate() {
            let mut near: Vec<NearPoint> = coords
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .filter_map(|(j, (lat, lon, _))| {
                    let d = distance_km(point.lat, point.lon, *lat, *lon);
                    (d < MAX_SEARCH_DISTANCE_KM).then(|| NearPoint {
                        index: j,
                        distance: d,
                        weight: distance_weight(d),
                    })
                })
                .collect();
            near.sort_by(|a, b| a.distance.partial_cmp(&b.distance).unwrap());
            near.truncate(MAX_NEAR_POINTS);
            point.near_points = near;
        }
        Self {
            points,
            events: Vec::new(),
            next_event_id: 1,
        }
    }

    fn event_index(&self, id: u64) -> Option<usize> {
        self.events.iter().position(|e| e.id == id)
    }

    /// 1フレームを処理する。intensities は観測点マスタと同じ順序の
    /// Vec&lt;Option&lt;f64&gt;&gt; (None = 欠測)。now_ms はエポックミリ秒
    pub fn process_frame(&mut self, intensities: &[Option<f64>], now_ms: i64) {
        // 震度を各観測点に反映
        for (i, point) in self.points.iter_mut().enumerate() {
            let v = intensities.get(i).copied().flatten();
            point.update(v);
        }

        // ---- イベントチェック・異常値除外
        // (C# と同じくポイント単位のループだが、借用の都合でインデックス操作)
        let point_count = self.points.len();
        for i in 0..point_count {
            self.detect_outlier(i);
            if self.points[i].is_tmp_disabled {
                continue;
            }

            if self.points[i].intensity_diff < MIN_DETECTION_DIFF {
                // 上昇が止まれば degraded 連続カウントもリセット
                // (リセットしないと途切れた観測が跨いで確定する)
                self.points[i].degraded_consecutive = 0;
                // 失効したイベントからの離脱
                if let Some(evt_idx) = self.points[i].event {
                    let (evented_at, expire) = (
                        self.points[i].evented_at_ms,
                        self.points[i].evented_expire_at_ms,
                    );
                    if evented_at > now_ms || expire < now_ms {
                        self.remove_point_from_event(i, evt_idx);
                    }
                }
                continue;
            }
            if self.points[i].latest().is_none() {
                // 点自身が欠測したフレームは連続観測とみなさない
                self.points[i].degraded_consecutive = 0;
                continue;
            }

            // 有効な近傍観測点の重み合計
            // 重みは履歴窓内に受信実績がある点だけ数える — 永久に有効扱いだと
            // 長期欠測点が離島判定を妨げ、逆に直近1フレームだけだと一時欠測で
            // 離島扱いに切り替わり単独ノイズが確定しうる (レビュー指摘2件の折衷)
            //
            // 近傍点がすべて現在フレームで欠測している場合は裏付けの有無を
            // 判断できない ( degraded )。この状態で「重み 0 = 離島」扱いにすると
            // 全点欠測後の 1 点ノイズが確定イベントとして誤投稿され、かといって
            // 判定をスキップすると離島の実揺れを逃す (レビュー指摘のトレードオフ)。
            // 二段階方式: degraded 時は通常より高い閾値を N フレーム連続で
            // 上回った場合にだけ単独検知を許可する。単発ノイズは落ち、
            // 実揺れ (継続する) は拾える。真の離島 (near_points が空) は
            // もともと単独検知しか手段がないので従来どおり。
            let has_any_fresh_near = self.points[i]
                .near_points
                .iter()
                .any(|n| self.points[n.index].latest().is_some());
            let degraded = !self.points[i].near_points.is_empty() && !has_any_fresh_near;
            if degraded {
                if self.points[i].intensity_diff >= DEGRADED_DETECTION_DIFF {
                    self.points[i].degraded_consecutive += 1;
                } else {
                    self.points[i].degraded_consecutive = 0;
                }
                if self.points[i].degraded_consecutive < DEGRADED_REQUIRED_FRAMES {
                    continue;
                }
            } else {
                self.points[i].degraded_consecutive = 0;
            }
            let available_total_weight: f64 = self.points[i]
                .near_points
                .iter()
                .filter(|n| self.points[n.index].has_recent_data())
                .map(|n| n.weight)
                .sum();

            // 離島 (単独検知)。
            // degraded (全近傍が現在欠測) 時は近傍の古い履歴の重みで阻まない —
            // 裏付けに使えるデータが存在しない以上、単独検知が唯一の手段なので
            // 二段階ゲートを通った点はそのまま離島扱いにする
            let effectively_isolated = degraded || available_total_weight < ISOLATED_THRESHOLD;
            if effectively_isolated {
                let detection_diff = if degraded {
                    DEGRADED_DETECTION_DIFF
                } else {
                    ISOLATED_DETECTION_DIFF
                };
                if self.points[i].intensity_diff >= detection_diff {
                    if self.points[i].event.is_none() {
                        let level =
                            EventLevel::from_intensity(self.points[i].latest().unwrap_or(-3.0));
                        let evt_idx = self.create_event(now_ms, i, level);
                        self.events[evt_idx].confirmed = level > EventLevel::Weak;
                        tracing::debug!(
                            point = i,
                            diff = self.points[i].intensity_diff,
                            "shake: detected (isolated)"
                        );
                    } else if let Some(evt_idx) = self.points[i].event {
                        // 既存イベントも再評価する — 弱く始まった揺れが強まっても
                        // 通知されない upstream の欠陥を修正 (レビュー指摘)。
                        // 単独イベントは他点の裏付けが原理的にありえないので
                        // レベルと確定を直接更新する
                        let level =
                            EventLevel::from_intensity(self.points[i].latest().unwrap_or(-3.0));
                        if self.events[evt_idx].level < level {
                            self.events[evt_idx].level = level;
                        }
                        if level > EventLevel::Weak {
                            self.events[evt_idx].confirmed = true;
                        }
                        self.points[i].evented_at_ms = now_ms;
                        let expire = now_ms + level.expire_seconds() * 1000;
                        if self.points[i].evented_expire_at_ms < expire {
                            self.points[i].evented_expire_at_ms = expire;
                        }
                    }
                }
                continue;
            }

            // 距離・震度上昇度の重み付きスコア + 無反応ペナルティ。
            // スコア側は「最新フレームで受信できている点」のみ使う —
            // 欠測点の古い上昇が現在の揺れの裏付けになったり、逆に欠測点が
            // 無反応扱いで減点・閾値を押し上げて見逃しになるのを防ぐ
            // (レビュー指摘2件)。モード判定 (離島) の重みは安定性のため
            // 履歴窓ベースを維持し、閾値は新鮮な重みで計算する
            let mut score = 0.0;
            let mut penalty = 0.0;
            let mut fresh_weight = 0.0;
            let mut contributing = 0usize;
            let mut related_events: Vec<usize> = Vec::new();
            if let Some(e) = self.points[i].event {
                related_events.push(e);
            }
            let near: Vec<NearPoint> = self.points[i].near_points.clone();
            for n in &near {
                let np = &self.points[n.index];
                if np.is_tmp_disabled || np.latest().is_none() {
                    continue;
                }
                fresh_weight += n.weight;
                if np.intensity_diff >= MIN_DETECTION_DIFF {
                    score += n.weight * (np.intensity_diff - SCORE_INTENSITY_OFFSET);
                    contributing += 1;
                    if let Some(e) = np.event {
                        related_events.push(e);
                    }
                } else {
                    penalty += n.weight * NO_CHANGE_PENALTY_FACTOR;
                }
            }
            let final_score = score - penalty;
            let threshold = fresh_weight * SCORE_THRESHOLD_RATIO;

            // 寄与が1点のみなら単独ノイズの可能性があるのでスキップ
            if contributing <= 1 || final_score < threshold {
                continue;
            }

            // 検知扱い
            self.points[i].evented_at_ms = now_ms;
            related_events.sort_unstable();
            related_events.dedup();

            if related_events.len() > 1 {
                // 複数イベントを最古にマージ。マージでインデックスがずれるので
                // id 経由で解決し直す (一度にインデックスで回すとずれて壊れる)
                let ids: Vec<u64> = related_events
                    .iter()
                    .filter_map(|&e| self.events.get(e).map(|ev| ev.id))
                    .collect();
                let first_id = ids
                    .iter()
                    .copied()
                    .min_by_key(|&id| {
                        self.event_index(id)
                            .map_or(i64::MAX, |e| self.events[e].created_at_ms)
                    })
                    .unwrap();
                for &id in &ids {
                    if id == first_id {
                        continue;
                    }
                    if let (Some(t), Some(o)) = (self.event_index(first_id), self.event_index(id)) {
                        self.merge_events(t, o);
                    }
                }
                let Some(first) = self.event_index(first_id) else {
                    continue;
                };
                if self.points[i].event == Some(first) {
                    continue;
                }
                self.add_point_to_event(first, i, now_ms);
                continue;
            }
            if let Some(&only) = related_events.first() {
                self.add_point_to_event(only, i, now_ms);
                continue;
            }
            if self.points[i].event.is_none() {
                let level = EventLevel::from_intensity(self.points[i].latest().unwrap_or(-3.0));
                let evt_idx = self.create_event(now_ms, i, level);
                self.update_confirmation(evt_idx);
                tracing::debug!(
                    point = i,
                    score = final_score,
                    threshold,
                    "shake: detected (new event)"
                );
            }
        }

        // ---- 距離によるイベント統合
        // 1件マージするたびにインデックスがずれるので、都度スキャンし直す。
        // マージのたびにイベント数が1減るので必ず終了する
        loop {
            let mut pair = None;
            'scan: for i in 0..self.events.len() {
                for j in 0..self.events.len() {
                    if i == j || self.events[i].created_at_ms > self.events[j].created_at_ms {
                        continue;
                    }
                    let higher = self.events[i].level.max(self.events[j].level);
                    if self.check_nearby(i, j, higher.merge_distance_km()) {
                        pair = Some((i, j));
                        break 'scan;
                    }
                }
            }
            match pair {
                Some((target, other)) => self.merge_events(target, other),
                None => break,
            }
        }
    }

    /// 異常値の排除 (C# の IsTmpDisabled 判定)。急激に震度3以上 (離島は5以上)
    /// になったが上昇量・平均が伴わず近傍も無反応 = 観測点ノイズ
    fn detect_outlier(&mut self, i: usize) {
        let p = &self.points[i];
        let latest = match p.latest() {
            Some(v) => v,
            None => return,
        };
        let has_near = !p.near_points.is_empty();
        let threshold_intensity = if has_near { 3.0 } else { 5.0 };
        let all_near_much_lower = p
            .near_points
            .iter()
            .all(|n| (latest - self.points[n.index].latest().unwrap_or(-3.0)) >= 3.0);
        if p.intensity_diff < 1.0
            && p.event.is_none()
            && latest >= threshold_intensity
            && (p.intensity_average - latest).abs() <= 1.0
            && (p.is_tmp_disabled || all_near_much_lower)
        {
            if !p.is_tmp_disabled {
                tracing::info!(point = i, latest, "shake: outlier point disabled");
                self.points[i].is_tmp_disabled = true;
            }
        } else if p.is_tmp_disabled {
            tracing::info!(point = i, "shake: outlier point re-enabled");
            self.points[i].is_tmp_disabled = false;
        }
    }

    fn create_event(&mut self, now_ms: i64, point_idx: usize, level: EventLevel) -> usize {
        let (plat, plon, pregion) = {
            let p = &self.points[point_idx];
            (p.lat, p.lon, p.region.clone())
        };
        let expire_ms = now_ms + level.expire_seconds() * 1000;
        self.points[point_idx].evented_at_ms = now_ms;
        if self.points[point_idx].evented_expire_at_ms < expire_ms {
            self.points[point_idx].evented_expire_at_ms = expire_ms;
        }
        let evt = DetectedEvent {
            id: self.next_event_id,
            level,
            created_at_ms: now_ms,
            points: vec![point_idx],
            confirmed: false,
            peak_regions: vec![pregion],
            top_left: (plat, plon),
            bottom_right: (plat, plon),
            notified: false,
        };
        self.next_event_id += 1;
        self.events.push(evt);
        let idx = self.events.len() - 1;
        self.points[point_idx].event = Some(idx);
        idx
    }

    fn add_point_to_event(&mut self, evt_idx: usize, point_idx: usize, now_ms: i64) {
        // イベント削除でインデックスがずれている可能性のガード
        if evt_idx >= self.events.len() {
            return;
        }
        let latest = self.points[point_idx].latest().unwrap_or(-3.0);
        let level = EventLevel::from_intensity(latest);
        let expire_ms = now_ms + level.expire_seconds() * 1000;
        self.points[point_idx].evented_at_ms = now_ms;
        if self.points[point_idx].evented_expire_at_ms < expire_ms {
            self.points[point_idx].evented_expire_at_ms = expire_ms;
        }

        // レベルアップは同レベル以上の点が既にある場合のみ (1点ノイズ防止)
        let current_level = self.events[evt_idx].level;
        // 観測点自身は裏付けに数えない — 再追加のたびに自己裏付けで
        // レベルアップしてしまい1点のみで確定しうる (レビュー指摘)
        let has_same_level = self.events[evt_idx].points.iter().any(|&pi| {
            pi != point_idx
                && EventLevel::from_intensity(self.points[pi].latest().unwrap_or(-3.0)) >= level
        });
        if current_level < level && has_same_level {
            self.events[evt_idx].level = level;
            self.events[evt_idx].peak_regions.clear();
        }
        if level == self.events[evt_idx].level {
            let region = self.points[point_idx].region.clone();
            if !self.events[evt_idx].peak_regions.contains(&region) {
                self.events[evt_idx].peak_regions.push(region);
            }
        }

        if self.events[evt_idx].points.contains(&point_idx) {
            self.points[point_idx].event = Some(evt_idx);
            self.update_confirmation(evt_idx);
            return;
        }
        let (lat, lon) = (self.points[point_idx].lat, self.points[point_idx].lon);
        let evt = &mut self.events[evt_idx];
        if evt.top_left.0 > lat {
            evt.top_left.0 = lat;
        }
        if evt.top_left.1 > lon {
            evt.top_left.1 = lon;
        }
        if evt.bottom_right.0 < lat {
            evt.bottom_right.0 = lat;
        }
        if evt.bottom_right.1 < lon {
            evt.bottom_right.1 = lon;
        }
        evt.points.push(point_idx);
        self.points[point_idx].event = Some(evt_idx);
        self.update_confirmation(evt_idx);
    }

    fn remove_point_from_event(&mut self, point_idx: usize, evt_idx: usize) {
        if evt_idx >= self.events.len() {
            self.points[point_idx].event = None;
            return;
        }
        self.events[evt_idx].points.retain(|&p| p != point_idx);
        self.points[point_idx].event = None;
        self.points[point_idx].evented_expire_at_ms = i64::MIN;
        if self.events[evt_idx].points.is_empty() {
            self.events.remove(evt_idx);
            // インデックスがずれるので全点の参照を張り直す
            self.reindex_events();
        }
    }

    /// 2つのイベントが近接しているか (いずれかの点ペアが distance 以内)
    fn check_nearby(&self, a: usize, b: usize, distance: f64) -> bool {
        self.events[a].points.iter().any(|&p1| {
            self.events[b].points.iter().any(|&p2| {
                distance_km(
                    self.points[p1].lat,
                    self.points[p1].lon,
                    self.points[p2].lat,
                    self.points[p2].lon,
                ) <= distance
            })
        })
    }

    /// other を target に統合し other を削除する
    fn merge_events(&mut self, target: usize, other: usize) {
        if target == other || target >= self.events.len() || other >= self.events.len() {
            return;
        }
        let other_evt = self.events[other].clone();
        // レベルと地域の統合
        if self.events[target].level < other_evt.level {
            self.events[target].level = other_evt.level;
            self.events[target].peak_regions = other_evt.peak_regions.clone();
        } else if self.events[target].level == other_evt.level {
            for r in &other_evt.peak_regions {
                if !self.events[target].peak_regions.contains(r) {
                    self.events[target].peak_regions.push(r.clone());
                }
            }
        }
        if self.events[target].top_left.0 > other_evt.top_left.0 {
            self.events[target].top_left.0 = other_evt.top_left.0;
        }
        if self.events[target].top_left.1 > other_evt.top_left.1 {
            self.events[target].top_left.1 = other_evt.top_left.1;
        }
        if self.events[target].bottom_right.0 < other_evt.bottom_right.0 {
            self.events[target].bottom_right.0 = other_evt.bottom_right.0;
        }
        if self.events[target].bottom_right.1 < other_evt.bottom_right.1 {
            self.events[target].bottom_right.1 = other_evt.bottom_right.1;
        }
        for p in other_evt.points {
            if !self.events[target].points.contains(&p) {
                self.events[target].points.push(p);
            }
        }
        let confirmed = self.events[target].confirmed || other_evt.confirmed;
        self.events[target].confirmed = confirmed;
        let notified = self.events[target].notified || other_evt.notified;
        self.events[target].notified = notified;

        let target_id = self.events[target].id;
        self.events.remove(other);
        self.reindex_events();
        // other < target だと remove で target のインデックスがずれるので id で引き直す
        if let Some(idx) = self.event_index(target_id) {
            self.update_confirmation(idx);
        }
    }

    /// events の並び替え・削除後に全観測点のイベント参照を張り直す
    fn reindex_events(&mut self) {
        for point in &mut self.points {
            point.event = None;
        }
        for (idx, evt) in self.events.iter().enumerate() {
            for &p in &evt.points {
                self.points[p].event = Some(idx);
            }
        }
    }

    /// 確定状態の更新: Weaker は5点以上・Weak は4点以上・それ以上は即確定
    fn update_confirmation(&mut self, evt_idx: usize) {
        if evt_idx >= self.events.len() {
            return;
        }
        let evt = &mut self.events[evt_idx];
        if evt.confirmed {
            return;
        }
        if (evt.level <= EventLevel::Weaker && evt.point_count() > 4)
            || (evt.level == EventLevel::Weak && evt.point_count() > 3)
            || evt.level > EventLevel::Weak
        {
            evt.confirmed = true;
        }
    }

    /// 確定済みだが未通知のイベントを取り出す (通知済みフラグを立てる)
    pub fn take_unnotified_confirmed(&mut self) -> Vec<usize> {
        let mut out = Vec::new();
        for (i, evt) in self.events.iter_mut().enumerate() {
            if evt.confirmed && !evt.notified {
                evt.notified = true;
                out.push(i);
            }
        }
        out
    }

    /// イベントに所属する観測点の地域別最大震度
    pub fn region_max_intensities(&self, evt_idx: usize) -> Vec<(String, f64)> {
        if evt_idx >= self.events.len() {
            return Vec::new();
        }
        let mut map: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
        for &pi in &self.events[evt_idx].points {
            if let Some(v) = self.points[pi].latest() {
                let e = map.entry(self.points[pi].region.clone()).or_insert(v);
                if v > *e {
                    *e = v;
                }
            }
        }
        let mut v: Vec<_> = map.into_iter().collect();
        v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
        v
    }

    /// イベントの最大震度
    pub fn max_intensity(&self, evt_idx: usize) -> f64 {
        if evt_idx >= self.events.len() {
            return -3.0;
        }
        self.events[evt_idx]
            .points
            .iter()
            .filter_map(|&pi| self.points[pi].latest())
            .fold(-3.0, f64::max)
    }

    /// イベントに所属する観測点の座標リスト (描画用)
    pub fn event_points(&self, evt_idx: usize) -> Vec<(f32, f32)> {
        if evt_idx >= self.events.len() {
            return Vec::new();
        }
        self.events[evt_idx]
            .points
            .iter()
            .map(|&pi| (self.points[pi].lat as f32, self.points[pi].lon as f32))
            .collect()
    }

    /// イベントの bbox ((min_lat,min_lon),(max_lat,max_lon))
    pub fn bbox_of(&self, evt_idx: usize) -> Option<((f64, f64), (f64, f64))> {
        self.events
            .get(evt_idx)
            .map(|e| (e.top_left, e.bottom_right))
    }

    #[cfg(test)]
    fn point_state(&self, i: usize) -> (f64, f64, bool) {
        (
            self.points[i].intensity_diff,
            self.points[i].intensity_average,
            self.points[i].has_valid_history,
        )
    }
}

// ===== 検知マップ描画 =====

use ai_render::canvas::Canvas;
use ai_render::japan_map::{draw_base_map_at, MapStyle, Projection, Viewport};

const IMAGE_WIDTH: u32 = 1200;
const IMAGE_HEIGHT: u32 = 675;

/// 揺れ検知の状況マップを描画する。
/// イベント周辺にズームし、全観測点を震度色ドット・検知点を白縁強調で示す
pub fn render_detection_map(
    engine: &ShakeDetectionEngine,
    evt_idx: usize,
    frame: &[Option<f64>],
    max_intensity: f64,
    regions: &[(String, f64)],
) -> Option<Vec<u8>> {
    let event_points = engine.event_points(evt_idx);
    if event_points.is_empty() {
        return None;
    }
    let style = MapStyle::default();
    let mut canvas = Canvas::with_background(IMAGE_WIDTH, IMAGE_HEIGHT, "#1B1E28");

    let header_h = 56.0f32;
    let footer_h = 40.0f32;
    let map_w = IMAGE_WIDTH as f32 * 0.65;
    let map_h = IMAGE_HEIGHT as f32 - header_h - footer_h;
    let side_x = map_w + 16.0;
    let side_w = IMAGE_WIDTH as f32 - side_x - 16.0;

    // ---- ヘッダ
    canvas.draw_text_ex("揺れを検知", 16.0, 38.0, 26.0, "#FFFFFF", true);
    let title_w = Canvas::measure_text_ex("揺れを検知", 26.0, true);
    canvas.draw_text(
        "強震モニタ観測値より",
        56.0 + title_w,
        38.0,
        18.0,
        "#FFB020",
    );
    canvas.fill_rect(IMAGE_WIDTH as f32 - 160.0, 12.0, 144.0, 32.0, "#8040C0");
    canvas.draw_centered_text(
        "観測・非公式",
        IMAGE_WIDTH as f32 - 160.0,
        12.0,
        144.0,
        32.0,
        17.0,
        "#FFFFFF",
        true,
    );

    // ---- 地図: イベントの bbox + 余白にズーム
    let ((min_lat, min_lon), (max_lat, max_lon)) = engine.bbox_of(evt_idx)?;
    let pad = 1.2;
    let interest: Vec<(f32, f32)> = vec![
        ((min_lat - pad) as f32, (min_lon - pad) as f32),
        ((max_lat + pad) as f32, (max_lon + pad) as f32),
    ];
    let vp = Viewport::auto_zoom(&interest);
    let proj = Projection::new(vp, map_w, map_h);
    let mut map_canvas = Canvas::with_background(map_w as u32, map_h as u32, style.sea);
    draw_base_map_at(&mut map_canvas, &proj, &style, 0.0, 0.0);

    // 全観測点を震度色で (静穏は小さく) — イベント点は後で強調する
    for (i, p) in kyoshin::observation_points().iter().enumerate() {
        let Some(intensity) = frame.get(i).copied().flatten() else {
            continue;
        };
        let (x, y) = proj.project(p.lat, p.lon);
        if x < 0.0 || x > map_w || y < 0.0 || y > map_h {
            continue;
        }
        let color = kyoshin::intensity_color(intensity);
        if intensity >= 0.5 {
            map_canvas.fill_circle(x, y, 3.0, &color);
        } else {
            map_canvas.fill_circle(x, y, 1.6, &color);
        }
    }
    // イベント検知点を白縁で強調
    for (lat, lon) in &event_points {
        let (x, y) = proj.project(*lat, *lon);
        if x < 0.0 || x > map_w || y < 0.0 || y > map_h {
            continue;
        }
        map_canvas.fill_circle(x, y, 5.0, "#FFFFFF");
        map_canvas.fill_circle(x, y, 3.8, "#FF3020");
    }

    canvas.blit(&map_canvas, 0, header_h as i32);

    // ---- サイドパネル
    let mut sy = header_h + 16.0;
    canvas.fill_rect(side_x, sy, side_w, 64.0, "#B40068");
    canvas.draw_centered_text(
        &format!("最大 震度{max_intensity:.1}程度"),
        side_x,
        sy,
        side_w,
        64.0,
        22.0,
        "#FFFFFF",
        true,
    );
    sy += 84.0;
    canvas.draw_text_ex("検知した地域", side_x, sy + 8.0, 16.0, "#C8CCD8", true);
    sy += 30.0;
    for (region, intensity) in regions.iter().take(8) {
        canvas.draw_text(
            &format!("{region}  震度{intensity:.1}程度"),
            side_x,
            sy,
            15.0,
            "#E8EAF0",
        );
        sy += 24.0;
    }
    sy += 12.0;
    canvas.draw_text_ex("凡例", side_x, sy + 8.0, 16.0, "#C8CCD8", true);
    sy += 26.0;
    canvas.fill_circle(side_x + 8.0, sy - 5.0, 5.0, "#FFFFFF");
    canvas.fill_circle(side_x + 8.0, sy - 5.0, 3.8, "#FF3020");
    canvas.draw_text("揺れを検知した観測点", side_x + 24.0, sy, 14.0, "#E8EAF0");
    sy += 24.0;
    canvas.fill_circle(side_x + 8.0, sy - 5.0, 3.0, "#40C040");
    canvas.draw_text("観測点 (震度色)", side_x + 24.0, sy, 14.0, "#E8EAF0");
    sy += 36.0;
    for line in [
        "強震モニタの観測値から揺れを",
        "検出したもので、緊急地震速報や",
        "気象庁の情報ではありません",
    ] {
        canvas.draw_text(line, side_x, sy, 13.0, "#9AA0B0");
        sy += 20.0;
    }

    // ---- フッタ
    canvas.draw_text(
        "出典: 防災科研 強震モニタ (個人利用) / 地図: 地球地図日本",
        16.0,
        IMAGE_HEIGHT as f32 - 12.0,
        12.0,
        "#7A8090",
    );

    Some(canvas.to_png())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 能登付近の観測点インデックスを探す
    fn find_point(_engine: &ShakeDetectionEngine, lat: f64, lon: f64, radius: f64) -> Vec<usize> {
        kyoshin::observation_points()
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                distance_km(f64::from(p.lat), f64::from(p.lon), lat, lon) < radius && !p.suspended
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn frame_with_shaking(shaking: &[(usize, f64)]) -> Vec<Option<f64>> {
        let mut v = vec![Some(0.0); kyoshin::observation_points().len()];
        for &(i, inten) in shaking {
            v[i] = Some(inten);
        }
        v
    }

    #[test]
    fn quiet_frames_detect_nothing() {
        let mut engine = ShakeDetectionEngine::new();
        let frame = vec![Some(0.0); kyoshin::observation_points().len()];
        for f in 0..15 {
            engine.process_frame(&frame, f * 1000);
        }
        assert!(
            engine.events.is_empty(),
            "events: {:?}",
            engine.events.len()
        );
    }

    #[test]
    fn diff_is_latest_minus_oldest() {
        let mut engine = ShakeDetectionEngine::new();
        let idx = find_point(&engine, 37.5, 137.2, 30.0)[0];
        // 10 フレームかけて 0.0 → 1.0 へじわじわ上げると diff は正
        for step in 0..10 {
            let intensity = step as f64 * 0.1;
            let frame = frame_with_shaking(&[(idx, intensity)]);
            engine.process_frame(&frame, step * 1000);
        }
        let (diff, _avg, valid) = engine.point_state(idx);
        assert!(valid);
        assert!(diff > 0.5, "diff={diff}");
    }

    #[test]
    fn widespread_shaking_creates_confirmed_event() {
        let mut engine = ShakeDetectionEngine::new();
        let points = find_point(&engine, 37.5, 137.2, 40.0);
        assert!(points.len() >= 4, "points={}", points.len());
        // 10 フレーム静穏で履歴を作る
        let quiet = vec![Some(0.0); kyoshin::observation_points().len()];
        for f in 0..10 {
            engine.process_frame(&quiet, f * 1000);
        }
        // 広範囲が一斉に震度3へ — 本物の地震パターン
        let shaking: Vec<(usize, f64)> = points.iter().map(|&i| (i, 3.0)).collect();
        let frame = frame_with_shaking(&shaking);
        engine.process_frame(&frame, 10_000);
        // さらに数フレーム継続 (イベントは持続)
        for f in 11..13 {
            engine.process_frame(&frame, f * 1000);
        }
        assert!(!engine.events.is_empty(), "no events detected");
        let confirmed = engine.events.iter().any(|e| e.confirmed);
        assert!(confirmed, "no confirmed event: {:?}", engine.events.len());
    }

    #[test]
    fn renders_detection_map() {
        let mut engine = ShakeDetectionEngine::new();
        let points = find_point(&engine, 37.5, 137.2, 40.0);
        let quiet = vec![Some(0.0); kyoshin::observation_points().len()];
        for f in 0..10 {
            engine.process_frame(&quiet, f * 1000);
        }
        let shaking: Vec<(usize, f64)> = points.iter().map(|&i| (i, 3.0)).collect();
        let frame = frame_with_shaking(&shaking);
        let mut evt_idx = None;
        for f in 10..14 {
            engine.process_frame(&frame, f * 1000);
            if evt_idx.is_none() {
                evt_idx = engine.events.iter().position(|e| e.confirmed);
            }
        }
        let evt_idx = evt_idx.expect("confirmed event");
        let maxi = engine.max_intensity(evt_idx);
        let regions = engine.region_max_intensities(evt_idx);
        let png = render_detection_map(&engine, evt_idx, &frame, maxi, &regions).expect("renders");
        assert_eq!(&png[1..4], b"PNG");
        std::fs::write("/tmp/shake_detection_demo.png", &png).unwrap();
    }

    #[test]
    fn isolated_strengthening_shake_becomes_confirmed() {
        // レビュー指摘の回帰テスト: 離島で弱く始まった揺れが強まった場合、
        // 既存イベントが再評価されて確定しなければならない。
        // 久米島 (26.35, 126.75) は 60km 圏に近傍がない完全な離島
        let mut engine = ShakeDetectionEngine::new();
        let idx = find_point(&engine, 26.35, 126.75, 20.0)[0];
        // ベースラインがやや負のノイズ環境
        let quiet = frame_with_shaking(&[]);
        let mut base = quiet.clone();
        base[idx] = Some(-1.5);
        for f in 0..10 {
            engine.process_frame(&base, f * 1000);
        }
        // 弱い揺れ: -1.5 → 0.3 で diff は 1.8 (単独検知閾値超え) だが震度は Weak
        let mut weak = quiet.clone();
        weak[idx] = Some(0.3);
        engine.process_frame(&weak, 10_000);
        assert!(
            engine.events.iter().any(|e| !e.confirmed),
            "weak isolated event should exist unconfirmed: {:?}",
            engine.events.len()
        );
        // 強まる: 0.3 → 3.0 — 再評価で確定するはず
        let mut strong = quiet.clone();
        strong[idx] = Some(3.0);
        engine.process_frame(&strong, 11_000);
        assert!(
            engine.events.iter().any(|e| e.confirmed),
            "strengthened isolated shake should confirm"
        );
    }

    #[test]
    fn single_point_spike_is_not_confirmed() {
        let mut engine = ShakeDetectionEngine::new();
        let idx = find_point(&engine, 37.5, 137.2, 30.0)[0];
        let quiet = vec![Some(0.0); kyoshin::observation_points().len()];
        for f in 0..10 {
            engine.process_frame(&quiet, f * 1000);
        }
        // 1点だけ震度4 — ノイズパターン (近傍は静穏ペナルティが効く)
        let frame = frame_with_shaking(&[(idx, 4.0)]);
        for f in 10..13 {
            engine.process_frame(&frame, f * 1000);
        }
        let confirmed = engine.events.iter().any(|e| e.confirmed);
        assert!(!confirmed, "single spike should not confirm");
    }

    #[test]
    fn degraded_isolated_detection_requires_four_frames() {
        let mut engine = ShakeDetectionEngine::new();
        let idx = find_point(&engine, 37.5, 137.2, 40.0)
            .into_iter()
            .find(|&i| !engine.points[i].near_points.is_empty())
            .expect("near point");
        let n = kyoshin::observation_points().len();
        let quiet = vec![Some(0.0); n];
        for f in 0..10 {
            engine.process_frame(&quiet, f * 1000);
        }

        // 近傍点はすべて欠測、対象点だけが 4.0 に上昇する degraded 状態。
        // 単発ノイズとして 1〜3 フレームでは確定させない。
        let mut degraded = vec![None; n];
        degraded[idx] = Some(4.0);
        for f in 0..3 {
            engine.process_frame(&degraded, (10 + f) * 1000);
            assert!(
                engine.events.is_empty(),
                "degraded spike confirmed too early at frame {}",
                f + 1
            );
        }

        // 4 フレーム連続で高閾値を超えたら離島として確定する。
        engine.process_frame(&degraded, 13_000);
        assert!(
            engine.events.iter().any(|e| e.confirmed),
            "sustained degraded shake should confirm"
        );
    }
}
