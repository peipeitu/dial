//! Select the primary Codex quota and keep live and persisted samples consistent.
use crate::{iso_from_ms, RateLimitHistoryPoint, RateLimitHistorySeries, RateLimits, UsageEvent};
use chrono::DateTime;
use std::collections::{BTreeMap, HashMap};

const CODEX_MAIN_RATE_LIMIT_ID: &str = "codex";
const MAX_POINTS: usize = 512;
type WindowSamples = BTreeMap<i64, (f64, f64)>;
type RateLimitHistoryGroups = HashMap<(String, u64), (String, WindowSamples)>;
#[derive(Clone, Copy)]
enum CodexRateLimitSelection {
    ExplicitMain,
    LegacyUnidentified,
}

fn select_codex_rate_limit_source(usage_events: &[&UsageEvent]) -> Option<CodexRateLimitSelection> {
    if usage_events.iter().any(|event| {
        event
            .rate_limits
            .as_ref()
            .and_then(|rate_limits| rate_limits.limit_id.as_deref())
            == Some(CODEX_MAIN_RATE_LIMIT_ID)
    }) {
        return Some(CodexRateLimitSelection::ExplicitMain);
    }

    usage_events
        .iter()
        .any(|event| {
            event
                .rate_limits
                .as_ref()
                .is_some_and(|rate_limits| rate_limits.limit_id.is_none())
        })
        .then_some(CodexRateLimitSelection::LegacyUnidentified)
}

fn matches_codex_rate_limit_source(
    rate_limits: &RateLimits,
    selection: CodexRateLimitSelection,
) -> bool {
    match selection {
        CodexRateLimitSelection::ExplicitMain => {
            rate_limits.limit_id.as_deref() == Some(CODEX_MAIN_RATE_LIMIT_ID)
        }
        CodexRateLimitSelection::LegacyUnidentified => rate_limits.limit_id.is_none(),
    }
}

pub(crate) fn summarize(
    usage_events: &[&UsageEvent],
    now_ms: i64,
) -> (Option<RateLimits>, Vec<RateLimitHistorySeries>) {
    let Some(selection) = select_codex_rate_limit_source(usage_events) else {
        return (None, Vec::new());
    };
    let mut latest = None;
    let mut grouped = RateLimitHistoryGroups::new();
    for event in usage_events {
        let Some(limits) = &event.rate_limits else {
            continue;
        };
        if !matches_codex_rate_limit_source(limits, selection) {
            continue;
        }
        // The last observation wins timestamp ties for both the card and history.
        if latest.is_none_or(|(timestamp, _)| event.timestamp_ms >= timestamp) {
            latest = Some((event.timestamp_ms, limits));
        }
        for window in &limits.windows {
            if let Some(cutoff) = window_start(now_ms, window.window_minutes) {
                if (cutoff..=now_ms).contains(&event.timestamp_ms) {
                    let (_, points) = grouped
                        .entry((window.id.clone(), window.window_minutes))
                        .or_insert_with(|| (window.label.clone(), WindowSamples::new()));
                    insert_sample(
                        points,
                        event.timestamp_ms,
                        window.used_percent,
                        window.remaining_percent,
                    );
                }
            }
        }
    }
    let live = latest.and_then(|(observed_ms, limits)| {
        let mut limits = limits.clone();
        // Retain historical observations even after a window resets.
        limits.windows.retain_mut(|window| {
            if let Some(reset) = window
                .resets_at
                .as_deref()
                .and_then(|reset| DateTime::parse_from_rfc3339(reset).ok())
            {
                return reset.timestamp_millis() > now_ms;
            }
            // Bound the lifetime of a local sample without claiming a reset time.
            window.resets_at = None;
            window_start(now_ms, window.window_minutes).is_some_and(|start| observed_ms > start)
        });
        (!limits.windows.is_empty()).then_some(limits)
    });
    (live, series_from_samples(grouped))
}

pub(crate) fn merge_rate_limit_history(
    stored: &[RateLimitHistorySeries],
    current: &[RateLimitHistorySeries],
    now_ms: i64,
) -> Vec<RateLimitHistorySeries> {
    let mut grouped = RateLimitHistoryGroups::new();
    for series in stored.iter().chain(current) {
        let Some(cutoff) = window_start(now_ms, series.window_minutes) else {
            continue;
        };
        let (label, points) = grouped
            .entry((series.id.clone(), series.window_minutes))
            .or_default();
        label.clone_from(&series.label);
        for point in &series.points {
            let Ok(timestamp) = DateTime::parse_from_rfc3339(&point.timestamp) else {
                continue;
            };
            let ms = timestamp.timestamp_millis();
            if (cutoff..=now_ms).contains(&ms) {
                insert_sample(points, ms, point.used_percent, point.remaining_percent);
            }
        }
    }
    series_from_samples(grouped)
}

fn window_start(now_ms: i64, minutes: u64) -> Option<i64> {
    let duration = i64::try_from(minutes).ok()?.checked_mul(60_000)?;
    (duration > 0).then(|| now_ms.saturating_sub(duration))
}

fn insert_sample(points: &mut WindowSamples, ms: i64, used: f64, remaining: f64) {
    points.insert(ms, (used, remaining));
    if points.len() > MAX_POINTS {
        points.pop_first();
    }
}

fn series_from_samples(grouped: RateLimitHistoryGroups) -> Vec<RateLimitHistorySeries> {
    let mut series = grouped
        .into_iter()
        .map(
            |((id, window_minutes), (label, points))| RateLimitHistorySeries {
                id,
                label,
                window_minutes,
                points: points
                    .into_iter()
                    .filter_map(|(timestamp_ms, (used_percent, remaining_percent))| {
                        Some(RateLimitHistoryPoint {
                            timestamp: iso_from_ms(timestamp_ms)?,
                            used_percent,
                            remaining_percent,
                        })
                    })
                    .collect(),
            },
        )
        .collect::<Vec<_>>();

    series.retain(|item| !item.points.is_empty());
    series.sort_by(|a, b| (a.window_minutes, &a.id).cmp(&(b.window_minutes, &b.id)));
    series
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::test_rate_limits;

    fn sample(limits: RateLimits) -> UsageEvent {
        UsageEvent {
            thread_id: "sample".into(),
            timestamp_ms: 1_000,
            model: "sample".into(),
            total_tokens: 0,
            plan_type: None,
            rate_limits: Some(limits),
        }
    }

    #[test]
    fn missing_or_invalid_reset_expires_at_one_window_without_inventing_a_reset() {
        for reset in [None, Some("bad date".into())] {
            let mut limits = test_rate_limits(Some("codex"), 42.0);
            limits.windows[0].resets_at = reset;
            let event = sample(limits);
            let expiry = event.timestamp_ms + 300 * 60_000;
            let live = summarize(&[&event], expiry - 1).0.unwrap();
            assert_eq!(live.windows[0].resets_at, None);
            let (live, history) = summarize(&[&event], expiry);
            assert!(live.is_none());
            assert_eq!(history[0].points.len(), 1);
            let (live, history) = summarize(&[&event], expiry + 1);
            assert!(live.is_none() && history.is_empty());
        }
    }

    #[test]
    fn explicit_reset_overrides_age_only_for_its_own_window() {
        let mut limits = test_rate_limits(Some("codex"), 42.0);
        let expiry = 1_000 + 300 * 60_000;
        let mut other = limits.windows[0].clone();
        other.id = "secondary".into();
        other.resets_at = iso_from_ms(expiry + 1);
        limits.windows.push(other);
        let event = sample(limits);
        let live = summarize(&[&event], expiry).0.unwrap();
        assert_eq!(live.windows.len(), 1);
        assert_eq!(live.windows[0].id, "secondary");
        assert!(summarize(&[&event], expiry + 1).0.is_none());
    }
}
