//! Local usage aggregation shared by all providers. Account activity has its own time windows.
use crate::{
    format_plan_type, iso_from_ms, iso_now, plan_monthly_usd, providers, Account, ChartSettings,
    DailyPoint, Featured, LatestThread, Pricing, RankItem, Stats, Thread, Totals, UsageEvent,
};
use chrono::{DateTime, Datelike, Duration, Local, TimeZone};
use serde_json::Value;
use std::{collections::HashMap, path::Path};

fn build_empty_daily_series(days: u32, now: DateTime<Local>) -> Vec<DailyPoint> {
    // Calendar dates stay consecutive across 23- and 25-hour local days.
    let today = now.date_naive();

    (0..days)
        .map(|index| {
            let date = today - Duration::days((days - index - 1) as i64);
            DailyPoint {
                date: date.format("%Y-%m-%d").to_string(),
                label: format!("{}/{}", date.month(), date.day()),
                threads: 0,
                tokens: 0,
                cost: 0.0,
            }
        })
        .collect()
}

pub(super) fn rank_by_tokens(
    items: impl IntoIterator<Item = (String, u64)>,
    limit: usize,
) -> Vec<RankItem> {
    let mut totals: HashMap<String, u64> = HashMap::new();
    for (name, value) in items {
        let total = totals.entry(name).or_default();
        *total = total.saturating_add(value);
    }

    let mut items: Vec<_> = totals
        .into_iter()
        .map(|(name, value)| RankItem { name, value })
        .collect();
    items.sort_unstable_by(|a, b| b.value.cmp(&a.value).then_with(|| a.name.cmp(&b.name)));
    items.truncate(limit);
    items
}

pub(super) fn rank_by_tokens_with_other(
    items: impl IntoIterator<Item = (String, u64)>,
    visible_limit: usize,
    other_name: &str,
) -> Vec<RankItem> {
    let mut ranked = rank_by_tokens(items, usize::MAX);
    if ranked.len() <= visible_limit {
        return ranked;
    }

    let other_value = ranked
        .iter()
        .skip(visible_limit)
        .map(|item| item.value)
        .fold(0u64, u64::saturating_add);
    ranked.truncate(visible_limit);
    ranked.push(RankItem {
        name: other_name.to_string(),
        value: other_value,
    });
    ranked
}

pub(super) fn workspace_name(cwd: &str) -> String {
    Path::new(cwd)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(cwd)
        .to_string()
}

struct ThreadUsage {
    tokens: u64,
    from_summary: bool,
}

// A future token sample suppresses fallback too: the summary may already include it.
// Zero-token observations can update quota and plan data without hiding a summary.
fn visit_usage<'a>(
    thread: &'a Thread,
    now_ms: i64,
    mut observe: impl FnMut(&'a UsageEvent),
) -> ThreadUsage {
    let mut tokens = 0u64;
    let mut from_summary = true;
    for event in &thread.usage_events {
        if event.total_tokens > 0 {
            from_summary = false;
        }
        if event.timestamp_ms <= now_ms {
            tokens = tokens.saturating_add(event.total_tokens);
            observe(event);
        }
    }
    if from_summary && thread.created_at_ms <= now_ms && thread.updated_at_ms <= now_ms {
        tokens = thread.tokens_used;
    }
    ThreadUsage {
        tokens,
        from_summary,
    }
}

pub(super) fn thread_usage_total(thread: &Thread, now_ms: i64) -> u64 {
    visit_usage(thread, now_ms, |_| {}).tokens
}

#[derive(Default)]
pub(crate) struct RollingUsage {
    pub minutes: u64,
    pub count: u64,
    pub tokens: u64,
    pub earliest_ms: Option<i64>,
}

// A dated observation outside both windows still establishes known inactivity.
// No dated observations at all cannot establish a remaining balance.
pub(crate) fn rolling_usage(
    samples: impl Iterator<Item = (i64, u64)>,
    now_ms: i64,
    recent_minutes: u64,
) -> Option<[RollingUsage; 2]> {
    const WEEK_MINUTES: u64 = 7 * 24 * 60;
    let mut windows = [recent_minutes, WEEK_MINUTES].map(|minutes| RollingUsage {
        minutes,
        ..Default::default()
    });
    let mut observed = false;
    for (ms, tokens) in samples {
        if !(1..=now_ms).contains(&ms) {
            continue;
        }
        observed = true;
        let age = (now_ms - ms) as u64;
        if age > WEEK_MINUTES * 60_000 {
            continue;
        }
        for window in &mut windows {
            if age <= window.minutes * 60_000 {
                window.count += 1;
                window.tokens = window.tokens.saturating_add(tokens);
                window.earliest_ms = Some(window.earliest_ms.map_or(ms, |first| first.min(ms)));
            }
        }
    }
    observed.then_some(windows)
}

struct ChartWindow {
    today: chrono::NaiveDate,
    days: usize,
    earliest_ms: i64,
    now_ms: i64,
}

impl ChartWindow {
    fn new(now: DateTime<Local>, days: u32) -> Self {
        let today = now.date_naive();
        // Even the largest UTC offset is less than a day. Skip time zone conversion
        // for older history, keeping exact local dates for the boundary and DST.
        let lower_bound = today - Duration::days(i64::from(days));
        Self {
            today,
            days: days as usize,
            earliest_ms: lower_bound
                .and_time(chrono::NaiveTime::MIN)
                .and_utc()
                .timestamp_millis(),
            now_ms: now.timestamp_millis(),
        }
    }

    fn index(&self, ms: i64) -> Option<usize> {
        if ms <= 0 || !(self.earliest_ms..=self.now_ms).contains(&ms) {
            return None;
        }
        let date = Local.timestamp_millis_opt(ms).single()?.date_naive();
        let offset = usize::try_from((self.today - date).num_days()).ok()?;
        self.days.checked_sub(offset + 1)
    }
}

// Consume each accepted event once. Rankings include undated tokens, while the
// timeline, quota observations and most recent plan require a known timestamp.
#[derive(Default)]
struct UsageBreakdown<'a> {
    daily_series: Vec<DailyPoint>,
    models: HashMap<&'a str, u64>,
    quota_events: Vec<&'a UsageEvent>,
    latest_plan: Option<&'a UsageEvent>,
    latest_usage: (i64, u64),
    has_usage_events: bool,
}

impl<'a> UsageBreakdown<'a> {
    fn record_model(&mut self, model: &'a str, tokens: u64) {
        let value = self.models.entry(model).or_default();
        *value = value.saturating_add(tokens);
    }

    fn record_day(&mut self, index: usize, tokens: u64) {
        let day = &mut self.daily_series[index];
        day.tokens = day.tokens.saturating_add(tokens);
    }

    fn record_thread(
        &mut self,
        thread: &'a Thread,
        window: &ChartWindow,
        rate_limits_enabled: bool,
    ) -> u64 {
        let created = window.index(thread.created_at_ms);
        if let Some(index) = created {
            self.daily_series[index].threads += 1;
        }
        let usage = visit_usage(thread, window.now_ms, |event| {
            if event.total_tokens > 0 {
                let model = if event.model.is_empty() {
                    &thread.model
                } else {
                    &event.model
                };
                self.record_model(model, event.total_tokens);
            }
            if event.timestamp_ms <= 0 {
                return;
            }
            if rate_limits_enabled && event.rate_limits.is_some() {
                self.quota_events.push(event);
            }
            if event.plan_type.is_some()
                && self
                    .latest_plan
                    .is_none_or(|last| last.timestamp_ms <= event.timestamp_ms)
            {
                self.latest_plan = Some(event);
            }
            if event.total_tokens > 0 {
                self.has_usage_events = true;
                if event.timestamp_ms >= self.latest_usage.0 {
                    self.latest_usage = (event.timestamp_ms, event.total_tokens);
                }
                if let Some(index) = window.index(event.timestamp_ms) {
                    self.record_day(index, event.total_tokens);
                }
            }
        });
        if usage.from_summary && usage.tokens > 0 {
            self.record_model(&thread.model, usage.tokens);
            // A cumulative thread summary can only be attributed to a single known day.
            if let Some(index) = created {
                if thread.created_at_ms <= thread.updated_at_ms
                    && window.index(thread.updated_at_ms) == Some(index)
                {
                    self.record_day(index, usage.tokens);
                }
            }
            if thread.updated_at_ms > self.latest_usage.0 {
                self.latest_usage = (thread.updated_at_ms, usage.tokens);
            }
        }
        usage.tokens
    }
}

fn latest_threads(mut totals: Vec<(&Thread, u64)>, now_ms: i64) -> Vec<LatestThread> {
    totals.retain(|(thread, _)| (1..=now_ms).contains(&thread.updated_at_ms));
    let by_recent = |a: &(&Thread, u64), b: &(&Thread, u64)| {
        b.0.updated_at_ms
            .cmp(&a.0.updated_at_ms)
            .then_with(|| a.0.id.cmp(&b.0.id))
    };
    if totals.len() > 8 {
        totals.select_nth_unstable_by(8, by_recent);
        totals.truncate(8);
    }
    totals.sort_by(by_recent);
    totals
        .into_iter()
        .map(|(thread, tokens_used)| LatestThread {
            id: thread.id.clone(),
            title: thread.title.clone(),
            model: thread.model.clone(),
            source: thread.source.clone(),
            tokens_used,
            updated_at: iso_from_ms(thread.updated_at_ms),
            cwd: thread.cwd.clone(),
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_stats_from_threads(
    threads: Vec<Thread>,
    now: DateTime<Local>,
    chart_days: u32,
    account: Account,
    pricing: Option<Pricing>,
    usd_per_million_tokens: Option<f64>,
    rate_limits_enabled: bool,
    paths: Value,
) -> Stats {
    let window = ChartWindow::new(now, chart_days);
    let now_ms = window.now_ms;
    let mut usage = UsageBreakdown {
        daily_series: build_empty_daily_series(chart_days, now),
        ..Default::default()
    };
    let mut total_tokens = 0u64;
    let mut totals = Vec::with_capacity(threads.len());
    for thread in &threads {
        let tokens = usage.record_thread(thread, &window, rate_limits_enabled);
        total_tokens = total_tokens.saturating_add(tokens);
        totals.push((thread, tokens));
    }
    let UsageBreakdown {
        mut daily_series,
        models,
        quota_events,
        latest_plan,
        latest_usage,
        has_usage_events,
    } = usage;
    let latest_plan_type = latest_plan.and_then(|event| event.plan_type.clone());
    let (latest_rate_limits, rate_limit_history) =
        providers::codex::quota::summarize(&quota_events, now_ms);
    let workspaces = rank_by_tokens(
        totals
            .iter()
            .filter(|(thread, _)| !thread.cwd.is_empty())
            .map(|(thread, tokens)| (workspace_name(&thread.cwd), *tokens)),
        6,
    );
    let latest_threads = latest_threads(totals, now_ms);

    let recent_threshold = now_ms - 7 * 24 * 60 * 60 * 1000;
    let active_threads = threads.iter().filter(|thread| !thread.archived).count();
    let updated_this_week = threads
        .iter()
        .filter(|thread| (recent_threshold..=now_ms).contains(&thread.updated_at_ms))
        .count();

    let rate = usd_per_million_tokens.filter(|cost| cost.is_finite() && *cost > 0.0);
    let estimate_provider_cost = |tokens: u64| (tokens as f64 / 1_000_000.0) * rate.unwrap_or(0.0);
    for day in &mut daily_series {
        day.cost = estimate_provider_cost(day.tokens);
    }
    let today_tokens = daily_series.last().map_or(0, |day| day.tokens);
    let period_tokens = daily_series
        .iter()
        .map(|day| day.tokens)
        .fold(0, u64::saturating_add);
    let period_cost = estimate_provider_cost(period_tokens);
    let latest_token_usage = if today_tokens > 0 {
        today_tokens
    } else {
        latest_usage.1
    };

    let account = if latest_plan_type.is_some() && account.plan_type.is_none() {
        Account {
            plan_type: latest_plan_type.clone(),
            plan_label: format_plan_type(latest_plan_type.as_deref()),
            plan_monthly_usd: plan_monthly_usd(latest_plan_type.as_deref()),
            ..account
        }
    } else {
        account
    };

    Stats {
        generated_at: iso_now(),
        error: None,
        account,
        account_usage: None,
        settings: ChartSettings { chart_days },
        pricing,
        featured: Featured {
            today_tokens,
            today_cost: estimate_provider_cost(today_tokens),
            period_cost,
            period_tokens,
            latest_token_usage,
            cost_available: rate.is_some(),
            cost_estimated_from_token_events: has_usage_events,
        },
        rate_limits: latest_rate_limits,
        rate_limit_history,
        activity: None,
        totals: Totals {
            threads: threads.len(),
            active_threads,
            archived_threads: threads.len() - active_threads,
            total_tokens,
            updated_this_week,
        },
        daily_series,
        models: rank_by_tokens_with_other(
            models
                .into_iter()
                .map(|(model, tokens)| (model.to_owned(), tokens)),
            4,
            "其他",
        ),
        sources: rank_by_tokens(threads.iter().map(|thread| (thread.source.clone(), 1)), 6),
        workspaces,
        latest_threads,
        paths,
    }
}

pub(super) fn empty_stats(
    provider_name: &str,
    initials: &str,
    chart_days: u32,
    error: String,
    paths: Value,
) -> Stats {
    Stats {
        generated_at: iso_now(),
        error: Some(error),
        account: Account {
            display_name: provider_name.to_string(),
            initials: initials.to_string(),
            plan_type: None,
            plan_label: provider_name.to_string(),
            plan_monthly_usd: None,
        },
        account_usage: None,
        settings: ChartSettings { chart_days },
        pricing: None,
        featured: Featured {
            today_tokens: 0,
            today_cost: 0.0,
            period_cost: 0.0,
            period_tokens: 0,
            latest_token_usage: 0,
            cost_available: false,
            cost_estimated_from_token_events: true,
        },
        rate_limits: None,
        rate_limit_history: Vec::new(),
        activity: None,
        totals: Totals {
            threads: 0,
            active_threads: 0,
            archived_threads: 0,
            total_tokens: 0,
            updated_this_week: 0,
        },
        daily_series: build_empty_daily_series(chart_days, Local::now()),
        models: Vec::new(),
        sources: Vec::new(),
        workspaces: Vec::new(),
        latest_threads: Vec::new(),
        paths,
    }
}

#[cfg(test)]
mod tests {
    use super::{build_empty_daily_series, rank_by_tokens_with_other};
    use crate::{build_stats_from_threads, tests::test_account, Stats, Thread, UsageEvent};
    use chrono::{DateTime, Duration, Local, TimeZone};
    use serde_json::json;

    fn now() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 3, 9, 12, 0, 0).unwrap()
    }

    fn thread(id: &str, tokens: u64, samples: &[(i64, &str, u64)]) -> Thread {
        Thread {
            id: id.into(),
            title: String::new(),
            source: "fixture".into(),
            model: "a".into(),
            cwd: "/work/fixture".into(),
            archived: false,
            tokens_used: tokens,
            created_at_ms: now().timestamp_millis(),
            updated_at_ms: now().timestamp_millis(),
            rollout_path: String::new(),
            usage_events: samples
                .iter()
                .map(|&(timestamp_ms, model, total_tokens)| UsageEvent {
                    thread_id: id.into(),
                    timestamp_ms,
                    model: model.into(),
                    total_tokens,
                    plan_type: None,
                    rate_limits: None,
                })
                .collect(),
        }
    }

    fn aggregate(threads: Vec<Thread>) -> Stats {
        build_stats_from_threads(
            threads,
            now(),
            7,
            test_account(),
            None,
            Some(1.0),
            true,
            json!({}),
        )
    }

    #[test]
    fn rolling_windows_reject_future_data_and_preserve_provider_units() {
        use crate::providers::{
            chatgpt::build_chatgpt_activity_summary, claude::build_claude_estimated_rate_limits,
        };
        let ms = now().timestamp_millis();
        let future = thread("future", 40, &[(ms + 1, "a", 40)]);
        let only_future = std::slice::from_ref(&future);
        assert!(build_chatgpt_activity_summary(only_future, now()).is_none());
        assert!(build_claude_estimated_rate_limits(only_future, now()).is_none());

        let samples = thread(
            "events",
            0,
            &[
                (ms - 7 * 86_400_000 - 1, "a", 90),
                (ms - 7 * 86_400_000, "a", 70),
                (ms - 3 * 3_600_000, "a", u64::MAX),
                (ms, "a", 20),
            ],
        );
        let threads = [samples, future, thread("summary", 1, &[])];
        let counts = build_chatgpt_activity_summary(&threads, now()).unwrap();
        assert_eq!(counts.windows[0].count, 3);
        assert_eq!(counts.windows[1].count, 4);
        let limits = build_claude_estimated_rate_limits(&threads, now()).unwrap();
        assert_eq!(limits.windows[0].remaining_percent, 0.0);
        assert_eq!(limits.windows[1].remaining_percent, 0.0);
        assert_eq!(
            limits.windows[0].resets_at,
            crate::iso_from_ms(ms + 2 * 3_600_000)
        );
    }

    #[test]
    fn summary_fallback_is_per_thread_and_requires_one_known_day() {
        let ms = now().timestamp_millis();
        let mut spanning = thread("spanning", 30, &[]);
        spanning.created_at_ms = (now() - Duration::days(1)).timestamp_millis();
        let stats = aggregate(vec![
            thread("events", 99, &[(ms, "a", 10)]),
            thread("summary", 20, &[(ms, "a", 0)]),
            spanning.clone(),
        ]);
        assert_eq!(stats.featured.today_tokens, 30);
        assert_eq!(stats.featured.period_tokens, 30);
        assert_eq!(stats.featured.period_cost, 0.00003);
        assert_eq!(stats.totals.total_tokens, 60);
        assert_eq!(stats.sources[0].value, 3);
        assert_eq!(stats.workspaces[0].value, 60);
        assert_eq!(aggregate(vec![spanning]).featured.period_tokens, 0);
    }

    #[test]
    fn future_tokens_do_not_leak_through_thread_summaries_or_ranks() {
        let ms = now().timestamp_millis();
        let mut future = thread("future", 90, &[(ms + 1, "b", 90)]);
        future.updated_at_ms = ms + 1;
        let stats = aggregate(vec![
            thread("partial", 30, &[(ms, "a", 10), (ms + 1, "b", 20)]),
            future,
        ]);
        assert_eq!(stats.featured.today_tokens, 10);
        assert_eq!(stats.totals.total_tokens, 10);
        assert_eq!(stats.models.len(), 1);
        assert_eq!(stats.models[0].value, 10);
        assert_eq!(stats.workspaces[0].value, 10);
        assert_eq!(stats.latest_threads[0].id, "partial");
        assert_eq!(stats.latest_threads[0].tokens_used, 10);
    }

    #[test]
    fn undated_events_contribute_only_to_all_time_usage() {
        let stats = aggregate(vec![thread("unknown", 44, &[(0, "a", 44)])]);
        assert_eq!(stats.totals.total_tokens, 44);
        assert_eq!(stats.featured.period_tokens, 0);
        assert_eq!(stats.featured.latest_token_usage, 0);
        let ms = now().timestamp_millis();
        let previous = (now() - Duration::days(1)).timestamp_millis();
        let stats = aggregate(vec![thread(
            "quota",
            10,
            &[(previous, "a", 10), (ms, "a", 0)],
        )]);
        assert_eq!(stats.featured.latest_token_usage, 10);
    }

    #[test]
    fn event_models_share_thread_tokens_and_rank_ties_by_name() {
        let ms = now().timestamp_millis();
        let stats = aggregate(vec![thread(
            "mixed",
            11,
            &[(ms, "c", 4), (ms, "b", 4), (ms, "", 3)],
        )]);
        let ranks: Vec<_> = stats
            .models
            .iter()
            .map(|item| (item.name.as_str(), item.value))
            .collect();
        assert_eq!(ranks, [("b", 4), ("c", 4), ("a", 3)]);
        assert_eq!(stats.workspaces[0].value, 11);
        assert_eq!(stats.sources[0].value, 1);
    }
    #[test]
    fn window_starts_at_local_midnight_and_ends_at_the_scan_timestamp() {
        let start = Local
            .with_ymd_and_hms(2026, 3, 3, 0, 0, 0)
            .unwrap()
            .timestamp_millis();
        let end = now().timestamp_millis();
        let stats = aggregate(vec![thread(
            "edges",
            15,
            &[
                (start - 1, "a", 1),
                (start, "a", 2),
                (end, "a", 4),
                (end + 1, "a", 8),
            ],
        )]);
        assert_eq!(stats.daily_series[0].tokens, 2);
        assert_eq!(stats.featured.today_tokens, 4);
        assert_eq!(stats.featured.period_tokens, 6);
        assert_eq!(stats.totals.total_tokens, 7);
    }

    #[test]
    fn codex_history_preserves_known_dates_when_creation_time_is_unavailable() {
        use crate::codex_history::{capture_codex_session_history, UsageHistory};
        let ms = now().timestamp_millis();
        let home = std::path::Path::new("fixture");
        let mut history = UsageHistory::default();
        let mut known = thread("known", 10, &[]);
        known.created_at_ms = ms;
        capture_codex_session_history(&mut history, home, &[known.clone()], ms);
        for invalid in [0, ms + 1] {
            known.created_at_ms = invalid;
            let mut unknown = thread("unknown", 5, &[]);
            unknown.created_at_ms = invalid;
            capture_codex_session_history(&mut history, home, &[known.clone(), unknown], ms);
            let value = serde_json::to_value(&history).unwrap();
            let sessions = &value["codex"]["fixture"]["sessions"];
            assert_eq!(
                sessions["known"]["createdDate"],
                now().format("%Y-%m-%d").to_string()
            );
            assert_eq!(sessions["unknown"]["createdDate"], "");
        }
    }

    #[test]
    fn codex_history_uses_the_same_cutoff_and_is_idempotent() {
        use crate::codex_history::{
            apply_codex_usage_history, capture_codex_session_history, UsageHistory,
        };

        let ms = now().timestamp_millis();
        let home = std::path::Path::new("fixture");
        let threads = vec![
            thread("partial", 100, &[(ms, "a", 10), (ms + 1, "a", 90)]),
            thread("summary", 20, &[]),
        ];
        let mut history = UsageHistory::default();
        for first in [true, false] {
            assert_eq!(
                capture_codex_session_history(&mut history, home, &threads, ms),
                first
            );
            let mut stats = aggregate(threads.clone());
            assert_eq!(
                apply_codex_usage_history(&mut history, home, &mut stats, 1.0, ms),
                first
            );
            assert_eq!(stats.featured.period_tokens, 30);
            assert_eq!(stats.totals.total_tokens, 30);
            assert_eq!(stats.models[0].value, 30);
            assert_eq!(stats.workspaces[0].value, 30);
        }
        let mut retained = aggregate(Vec::new());
        assert!(!apply_codex_usage_history(
            &mut history,
            home,
            &mut retained,
            1.0,
            ms
        ));
        assert_eq!(retained.totals.total_tokens, 30);
        assert_eq!(retained.featured.today_tokens, 30);
    }

    #[test]
    fn rank_by_tokens_with_other_groups_items_after_top_four() {
        let ranked = rank_by_tokens_with_other(
            [
                ("model-a".to_string(), 100),
                ("model-b".to_string(), 90),
                ("model-c".to_string(), 80),
                ("model-d".to_string(), 70),
                ("model-e".to_string(), 60),
                ("model-f".to_string(), 50),
            ],
            4,
            "其他",
        );

        assert_eq!(ranked.len(), 5);
        assert_eq!(ranked[0].name, "model-a");
        assert_eq!(ranked[3].name, "model-d");
        assert_eq!(ranked[4].name, "其他");
        assert_eq!(ranked[4].value, 110);
    }

    #[test]
    fn calendar_days_survive_dst_transitions() {
        for (month, day) in [(3, 9), (11, 2)] {
            let now = Local.with_ymd_and_hms(2026, month, day, 12, 0, 0).unwrap();
            let series = build_empty_daily_series(7, now);
            for (offset, point) in series.iter().rev().enumerate() {
                assert_eq!(
                    point.date,
                    (now.date_naive() - Duration::days(offset as i64)).to_string()
                );
            }
        }
    }

    #[test]
    fn period_matches_daily_buckets_and_excludes_future_events() {
        let now = Local.with_ymd_and_hms(2026, 3, 9, 12, 0, 0).unwrap();
        let events = [now, now + Duration::days(1)].map(|time| UsageEvent {
            thread_id: "fixture".into(),
            timestamp_ms: time.timestamp_millis(),
            model: "fixture".into(),
            total_tokens: 10,
            plan_type: None,
            rate_limits: None,
        });
        let thread = Thread {
            id: "fixture".into(),
            title: String::new(),
            source: String::new(),
            model: "fixture".into(),
            cwd: String::new(),
            archived: false,
            tokens_used: 20,
            created_at_ms: now.timestamp_millis(),
            updated_at_ms: now.timestamp_millis(),
            rollout_path: String::new(),
            usage_events: events.into(),
        };
        let stats = build_stats_from_threads(
            vec![thread],
            now,
            7,
            test_account(),
            None,
            None,
            false,
            json!({}),
        );
        assert_eq!(stats.featured.today_tokens, 10);
        assert_eq!(
            stats.featured.period_tokens,
            stats.daily_series.iter().map(|day| day.tokens).sum::<u64>()
        );
    }

    #[test]
    fn build_stats_without_pricing_reports_tokens_without_costs() {
        let now = DateTime::parse_from_rfc3339("2026-06-30T12:00:00.000Z")
            .unwrap()
            .with_timezone(&Local);
        let timestamp_ms = DateTime::parse_from_rfc3339("2026-06-30T12:00:00.000Z")
            .unwrap()
            .timestamp_millis();
        let thread = Thread {
            id: "local-one".to_string(),
            title: "Local estimate".to_string(),
            source: "Local".to_string(),
            model: "local-model".to_string(),
            cwd: String::new(),
            archived: false,
            tokens_used: 1200,
            created_at_ms: timestamp_ms,
            updated_at_ms: timestamp_ms,
            rollout_path: String::new(),
            usage_events: vec![UsageEvent {
                thread_id: "local-one".to_string(),
                timestamp_ms,
                model: "local-model".to_string(),
                total_tokens: 1200,
                plan_type: None,
                rate_limits: None,
            }],
        };

        let stats = build_stats_from_threads(
            vec![thread],
            now,
            30,
            test_account(),
            None,
            None,
            false,
            json!({ "test": true }),
        );

        assert_eq!(stats.featured.today_tokens, 1200);
        assert_eq!(stats.featured.period_tokens, 1200);
        assert!(!stats.featured.cost_available);
        assert_eq!(stats.featured.today_cost, 0.0);
        assert_eq!(stats.featured.period_cost, 0.0);
        assert_eq!(stats.daily_series[29].cost, 0.0);
    }
}
