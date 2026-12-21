//! wander-scheduler.ts の移植。mugi-misskey ADR 0002 準拠のランダム時刻
//! TL 巡回スケジューラ。重み付き抽選・ disjoint スロット選択・進捗解決まで TS parity。

const TICK_MINUTES: i64 = 5;
const MAX_RUNS_PER_HOUR: i64 = 60 / TICK_MINUTES;
const DEFAULT_MAX_RUNS_PER_HOUR: i64 = 3;
const HOUR_WEIGHTS: [(i64, i64); 4] = [(0, 20), (1, 40), (2, 30), (3, 10)];

#[derive(Debug, Clone, Default)]
pub struct WanderScheduleState {
    pub hour: Option<String>,
    pub slots: Option<Vec<i64>>,
    pub executed_slots: Option<Vec<i64>>,
    pub bounds_key: Option<String>,
    pub last_run_at: Option<i64>,
}

pub struct WanderSchedulerOptions {
    pub active_hours_start: Option<i64>,
    pub active_hours_end: Option<i64>,
    pub min_gap_minutes: Option<i64>,
    pub min_runs_per_hour: Option<i64>,
    pub max_runs_per_hour: Option<i64>,
}

pub struct WanderScheduleDecision {
    pub run: bool,
    pub reason: &'static str, // 'outside_active_hours' | 'slot' | 'not_slot' | 'min_gap'
    pub state: WanderScheduleState,
}

pub fn is_within_active_hours(hour: i64, start: i64, end: i64) -> bool {
    if start <= end {
        hour >= start && hour <= end
    } else {
        hour >= start || hour <= end
    }
}

fn pick_weighted_count(rng: &mut dyn FnMut() -> f64) -> i64 {
    let total: i64 = HOUR_WEIGHTS.iter().map(|(_, w)| w).sum();
    let mut r = rng() * total as f64;
    for (count, weight) in HOUR_WEIGHTS {
        r -= weight as f64;
        if r < 0.0 {
            return count;
        }
    }
    1
}

struct ResolvedRunsBounds {
    min: i64,
    max: i64,
    key: String,
}

fn resolve_runs_bounds(min_runs: Option<i64>, max_runs: Option<i64>) -> Option<ResolvedRunsBounds> {
    if min_runs.is_none() && max_runs.is_none() {
        return None;
    }
    let min = min_runs.unwrap_or(0).clamp(0, MAX_RUNS_PER_HOUR);
    let max = max_runs
        .unwrap_or(DEFAULT_MAX_RUNS_PER_HOUR.max(min))
        .clamp(min, MAX_RUNS_PER_HOUR);
    Some(ResolvedRunsBounds {
        min,
        max,
        key: format!("{min}..{max}"),
    })
}

fn pick_slot_count(
    rng: &mut dyn FnMut() -> f64,
    min_runs: Option<i64>,
    max_runs: Option<i64>,
) -> i64 {
    let Some(bounds) = resolve_runs_bounds(min_runs, max_runs) else {
        return pick_weighted_count(rng);
    };
    if bounds.min == bounds.max {
        return bounds.min;
    }
    (bounds.min + (rng() * (bounds.max - bounds.min + 1) as f64).floor() as i64).min(bounds.max)
}

fn shuffle(items: &mut [i64], rng: &mut dyn FnMut() -> f64) {
    for i in (1..items.len()).rev() {
        let j = (rng() * (i + 1) as f64).floor() as usize;
        items.swap(i, j);
    }
}

fn max_disjoint_slots(sorted_candidates: &[i64], min_gap_minutes: i64) -> i64 {
    let mut count = 0;
    let mut last = i64::MIN / 2;
    for &m in sorted_candidates {
        if m - last >= min_gap_minutes {
            count += 1;
            last = m;
        }
    }
    count
}

/// 最短間隔を保証するスロット選択 (TS selectDisjointSlots parity — 貪欲+lookahead)
fn select_disjoint_slots(
    sorted_candidates: &[i64],
    requested_count: i64,
    min_gap_minutes: i64,
    rng: &mut dyn FnMut() -> f64,
) -> Vec<i64> {
    if requested_count <= 0 || sorted_candidates.is_empty() {
        return Vec::new();
    }
    let target_count = requested_count.min(max_disjoint_slots(sorted_candidates, min_gap_minutes));
    if target_count <= 0 {
        return Vec::new();
    }

    let mut shuffled = sorted_candidates.to_vec();
    shuffle(&mut shuffled, rng);
    let mut slots: Vec<i64> = Vec::new();
    for i in 0..shuffled.len() {
        if slots.len() as i64 >= target_count {
            break;
        }
        let m = shuffled[i];
        if !slots.iter().all(|s| (m - s).abs() >= min_gap_minutes) {
            continue;
        }
        let mut remaining_compatible: Vec<i64> = shuffled[i + 1..]
            .iter()
            .copied()
            .filter(|x| {
                (x - m).abs() >= min_gap_minutes
                    && slots.iter().all(|s| (x - s).abs() >= min_gap_minutes)
            })
            .collect();
        remaining_compatible.sort_unstable();

        if slots.len() as i64 + 1 + max_disjoint_slots(&remaining_compatible, min_gap_minutes)
            >= target_count
        {
            slots.push(m);
        }
    }
    slots.sort_unstable();
    slots
}

fn build_remaining_tick_candidates(
    now_ms: i64,
    current_tick_minute: i64,
    start_tick_minute: i64,
    last_run_at: Option<i64>,
    min_gap_minutes: i64,
) -> Vec<i64> {
    let mut candidates = Vec::new();
    let mut m = start_tick_minute;
    while m < 60 {
        candidates.push(m);
        m += TICK_MINUTES;
    }
    if let Some(last_run) = last_run_at {
        let min_gap_ms = min_gap_minutes * 60_000;
        return candidates
            .into_iter()
            .filter(|m| now_ms + (m - current_tick_minute) * 60_000 - last_run >= min_gap_ms)
            .collect();
    }
    candidates
}

struct HourProgress {
    tracked_executed_slots: Option<Vec<i64>>,
    accounted_slots: Vec<i64>,
}

/// 同一時間帯の進捗解決 (TS resolveHourProgress parity)
fn resolve_hour_progress(
    state: &WanderScheduleState,
    hour_start_ms: i64,
    now_ms: i64,
    tick_minute: i64,
) -> HourProgress {
    if let Some(executed) = &state.executed_slots {
        let mut unique: Vec<i64> = executed
            .iter()
            .copied()
            .filter(|s| *s >= 0 && *s <= tick_minute)
            .collect();
        unique.sort_unstable();
        unique.dedup();
        return HourProgress {
            tracked_executed_slots: Some(unique.clone()),
            accounted_slots: unique,
        };
    }
    if state.last_run_at.is_none() || state.last_run_at < Some(hour_start_ms) {
        return HourProgress {
            tracked_executed_slots: Some(Vec::new()),
            accounted_slots: Vec::new(),
        };
    }
    if let Some(last_run) = state.last_run_at {
        if last_run <= now_ms {
            let last_run_slot =
                ((last_run - hour_start_ms) / (TICK_MINUTES * 60_000)) * TICK_MINUTES;
            let mut possible = Vec::new();
            if last_run_slot >= 0 && last_run_slot <= tick_minute {
                possible.push(last_run_slot);
            }
            if let Some(slots) = &state.slots {
                for s in slots {
                    if *s >= 0 && *s <= tick_minute && hour_start_ms + s * 60_000 <= last_run {
                        possible.push(*s);
                    }
                }
            }
            possible.sort_unstable();
            possible.dedup();
            return HourProgress {
                tracked_executed_slots: None,
                accounted_slots: possible,
            };
        }
    }
    HourProgress {
        tracked_executed_slots: None,
        accounted_slots: Vec::new(),
    }
}

pub fn draw_hourly_slots(
    now_ms: i64,
    current_minute: i64,
    last_run_at: Option<i64>,
    min_gap_minutes: i64,
    rng: &mut dyn FnMut() -> f64,
    min_runs_per_hour: Option<i64>,
    max_runs_per_hour: Option<i64>,
) -> Vec<i64> {
    let k = pick_slot_count(rng, min_runs_per_hour, max_runs_per_hour);
    if k <= 0 {
        return Vec::new();
    }
    let tick_minute = (current_minute / TICK_MINUTES) * TICK_MINUTES;
    let candidates = build_remaining_tick_candidates(
        now_ms,
        tick_minute,
        tick_minute,
        last_run_at,
        min_gap_minutes,
    );
    select_disjoint_slots(&candidates, k, min_gap_minutes, rng)
}

fn pad2(n: i64) -> String {
    format!("{n:02}")
}

/// ティック判定 (TS decideWanderTick parity)
pub fn decide_wander_tick(
    now_ms: i64,
    state: &WanderScheduleState,
    options: &WanderSchedulerOptions,
    rng: &mut dyn FnMut() -> f64,
) -> WanderScheduleDecision {
    let start_hour = options.active_hours_start.unwrap_or(9);
    let end_hour = options.active_hours_end.unwrap_or(23);
    let min_gap_minutes = options.min_gap_minutes.unwrap_or(10);

    let dt = chrono::DateTime::from_timestamp_millis(now_ms)
        .unwrap_or_default()
        .with_timezone(&chrono_tz::Asia::Tokyo);
    let hour = dt.format("%H").to_string().parse::<i64>().unwrap_or(0);
    let minute = dt.format("%M").to_string().parse::<i64>().unwrap_or(0);
    let second = dt.format("%S").to_string().parse::<i64>().unwrap_or(0);
    let millis = i64::from(dt.timestamp_subsec_millis());

    if !is_within_active_hours(hour, start_hour, end_hour) {
        return WanderScheduleDecision {
            run: false,
            reason: "outside_active_hours",
            state: state.clone(),
        };
    }

    let tick_minute = (minute / TICK_MINUTES) * TICK_MINUTES;
    let hour_key = format!(
        "{}-{}-{}T{}",
        dt.format("%Y"),
        pad2(dt.format("%m").to_string().parse().unwrap_or(0)),
        pad2(dt.format("%d").to_string().parse().unwrap_or(0)),
        pad2(hour)
    );
    let ms_within_hour = minute * 60_000 + second * 1000 + millis;
    let hour_start_ms = now_ms - ms_within_hour;
    let last_run_at = state.last_run_at;
    let resolved_bounds = resolve_runs_bounds(options.min_runs_per_hour, options.max_runs_per_hour);
    let current_bounds_key = resolved_bounds.as_ref().map(|b| b.key.clone());

    let mut completed_this_tick = false;
    let next_state: WanderScheduleState;

    if state.hour.as_deref() != Some(hour_key.as_str()) || state.slots.is_none() {
        next_state = WanderScheduleState {
            hour: Some(hour_key.clone()),
            slots: Some(draw_hourly_slots(
                now_ms,
                minute,
                last_run_at,
                min_gap_minutes,
                rng,
                options.min_runs_per_hour,
                options.max_runs_per_hour,
            )),
            executed_slots: Some(Vec::new()),
            bounds_key: current_bounds_key.clone(),
            last_run_at,
        };
    } else if state.bounds_key != current_bounds_key {
        let progress = resolve_hour_progress(state, hour_start_ms, now_ms, tick_minute);
        completed_this_tick = progress.accounted_slots.contains(&tick_minute);

        let total_target =
            pick_slot_count(rng, options.min_runs_per_hour, options.max_runs_per_hour);
        let remaining_target = (total_target - progress.accounted_slots.len() as i64).max(0);
        let mut future_slots: Vec<i64> = Vec::new();
        if remaining_target > 0 {
            let start_tick = if completed_this_tick {
                tick_minute + TICK_MINUTES
            } else {
                tick_minute
            };
            let future_candidates = build_remaining_tick_candidates(
                now_ms,
                tick_minute,
                start_tick,
                last_run_at,
                min_gap_minutes,
            );
            future_slots =
                select_disjoint_slots(&future_candidates, remaining_target, min_gap_minutes, rng);
        }

        let mut merged_slots = progress.accounted_slots.clone();
        merged_slots.extend(future_slots);
        merged_slots.sort_unstable();
        next_state = WanderScheduleState {
            hour: Some(hour_key.clone()),
            slots: Some(merged_slots),
            executed_slots: progress.tracked_executed_slots,
            bounds_key: current_bounds_key.clone(),
            last_run_at,
        };
    } else {
        let progress = resolve_hour_progress(state, hour_start_ms, now_ms, tick_minute);
        completed_this_tick = progress.accounted_slots.contains(&tick_minute);
        next_state = WanderScheduleState {
            hour: state.hour.clone(),
            slots: state.slots.clone(),
            executed_slots: progress.tracked_executed_slots,
            bounds_key: current_bounds_key.clone(),
            last_run_at,
        };
    }

    let mut final_state = next_state;
    if !completed_this_tick
        && final_state
            .slots
            .as_ref()
            .is_some_and(|s| s.contains(&tick_minute))
    {
        if let Some(last_run) = last_run_at {
            if now_ms - last_run < min_gap_minutes * 60_000 {
                return WanderScheduleDecision {
                    run: false,
                    reason: "min_gap",
                    state: final_state,
                };
            }
        }
        final_state.last_run_at = Some(now_ms);
        if let Some(executed) = &mut final_state.executed_slots {
            executed.push(tick_minute);
            executed.sort_unstable();
            executed.dedup();
        }
        return WanderScheduleDecision {
            run: true,
            reason: "slot",
            state: final_state,
        };
    }
    WanderScheduleDecision {
        run: false,
        reason: "not_slot",
        state: final_state,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_hours() {
        assert!(is_within_active_hours(10, 9, 23));
        assert!(!is_within_active_hours(3, 9, 23));
        assert!(is_within_active_hours(2, 22, 6)); // 跨ぎ
    }

    #[test]
    fn disjoint_selection() {
        let mut rng_calls = 0;
        let mut rng = move || {
            rng_calls += 1;
            f64::from(rng_calls % 7) / 7.0
        };
        let slots = select_disjoint_slots(
            &[0, 5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55],
            2,
            10,
            &mut rng,
        );
        for a in &slots {
            for b in &slots {
                if a != b {
                    assert!((a - b).abs() >= 10);
                }
            }
        }
    }
}
