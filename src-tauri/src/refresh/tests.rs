use super::*;
use crate::{
    empty_stats,
    settings::default_settings,
    tests::{test_rate_limits, test_tray_display},
};

fn fixture() -> RefreshState {
    RefreshState::new(default_settings(), test_tray_display())
}

fn sample(remaining: f64, forced: bool) -> Result<StatsScanResult, String> {
    let mut stats = empty_stats("Codex", "CD", 30, "fixture".into(), serde_json::json!({}));
    stats.error = None;
    stats.rate_limits = Some(test_rate_limits(Some("codex"), remaining));
    Ok(StatsScanResult {
        stats,
        diagnostics: ScanDiagnostics::empty("codex", forced),
    })
}

fn request(state: &mut RefreshState, mode: Mode) -> (Option<Job>, oneshot::Receiver<Reply>) {
    let (sender, receiver) = oneshot::channel();
    (state.enqueue(None, mode, Some(sender)).unwrap(), receiver)
}

#[test]
fn pending_codex_account_scan_does_not_lock_other_providers() {
    let mut state = fixture();
    let (job, _) = request(&mut state, Mode::Dashboard);
    assert_eq!(job.unwrap().provider, "codex");
    for provider in ["claude", "cursor", "copilot", "chatgpt"] {
        let job = state
            .enqueue(Some(provider.into()), Mode::Tray, None)
            .unwrap()
            .unwrap();
        assert_eq!(job.provider, provider);
    }
    assert_eq!(state.workers.len(), 5);
    assert!(state
        .enqueue(Some("unknown".into()), Mode::Dashboard, None)
        .is_err());
    let mut next = state.settings.clone();
    next.enabled_providers
        .retain(|provider| provider != "claude");
    state.configure(&next);
    assert!(state
        .enqueue(Some("claude".into()), Mode::Dashboard, None)
        .is_err());
}

#[test]
fn repeated_tray_requests_cannot_starve_the_current_result() {
    let mut state = fixture();
    let job = state.enqueue(None, Mode::Tray, None).unwrap().unwrap();
    for _ in 0..20 {
        assert!(state.enqueue(None, Mode::Tray, None).unwrap().is_none());
    }
    assert!(state.complete(job.provider, sample(39.0, false)).is_none());
    assert!(!state.display.is_refreshing);
    assert_eq!(state.display.remaining_percent, Some(39));
    assert!(state.workers.is_empty());
}

#[test]
fn concurrent_dashboard_requests_share_one_result_and_settle_on_failure() {
    let mut state = fixture();
    let (start, mut first) = request(&mut state, Mode::Dashboard);
    let (second, mut other) = request(&mut state, Mode::Dashboard);
    assert!(second.is_none());
    assert!(state.enqueue(None, Mode::Tray, None).unwrap().is_none());
    assert!(state
        .complete(start.unwrap().provider, sample(65.0, false))
        .is_none());
    assert!(Arc::ptr_eq(
        &first.try_recv().unwrap().unwrap(),
        &other.try_recv().unwrap().unwrap()
    ));
    let (again, mut reply) = request(&mut state, Mode::Dashboard);
    assert!(state
        .complete(again.unwrap().provider, Err("interrupted".into()))
        .is_none());
    assert_eq!(reply.try_recv().unwrap().unwrap_err(), "interrupted");
    assert!(!state.display.is_refreshing);
    assert!(state.display.refresh_failed);
    assert_eq!(state.display.remaining_percent, None);
    assert!(state.display.windows.is_empty());
    assert!(state.diagnostics().is_empty());
    assert!(request(&mut state, Mode::Dashboard).0.is_some());
}

#[test]
fn dashboard_behind_tray_upgrades_to_one_rebuild_and_all_callers_settle() {
    let mut state = fixture();
    let tray = state.enqueue(None, Mode::Tray, None).unwrap().unwrap();
    let (_, mut dashboard) = request(&mut state, Mode::Dashboard);
    let (_, mut forced) = request(&mut state, Mode::Rebuild);
    let (_, mut later) = request(&mut state, Mode::Dashboard);
    let job = state.complete(tray.provider, sample(80.0, false)).unwrap();
    assert_eq!(job.mode, Mode::Rebuild);
    assert!(dashboard.try_recv().is_err());
    assert!(state.display.is_refreshing);
    assert_eq!(state.display.remaining_percent, None);
    assert!(state.complete(job.provider, sample(32.0, true)).is_none());
    for caller in [&mut dashboard, &mut forced, &mut later] {
        assert_eq!(
            caller
                .try_recv()
                .unwrap()
                .unwrap()
                .rate_limits
                .as_ref()
                .unwrap()
                .windows[0]
                .remaining_percent,
            32.0
        );
    }
    assert!(state.diagnostics()[0].forced);
    assert_eq!(state.display.remaining_percent, Some(32));
    assert!(!state.display.is_refreshing);
}

#[test]
fn directory_roundtrip_invalidates_both_running_and_queued_work() {
    let mut state = fixture();
    let original = state.settings.clone();
    state.enqueue(None, Mode::Tray, None).unwrap();
    state.complete("codex".into(), sample(62.0, false));
    let (job, mut old) = request(&mut state, Mode::Dashboard);
    let (_, mut pending) = request(&mut state, Mode::Rebuild);
    let mut other = original.clone();
    other.codex_home = "other".into();
    assert!(state.configure(&other));
    assert!(job.as_ref().unwrap().cancelled.load(Ordering::Relaxed));
    assert!(state.display.windows.is_empty());
    assert!(state.diagnostics().is_empty());
    assert!(old.try_recv().unwrap_err() == oneshot::error::TryRecvError::Closed);
    assert!(pending.try_recv().unwrap_err() == oneshot::error::TryRecvError::Closed);
    state.configure(&original);
    let (queued, mut current) = request(&mut state, Mode::Dashboard);
    assert!(queued.is_none());
    let next = state
        .complete(job.unwrap().provider, sample(87.0, false))
        .unwrap();
    assert_eq!(next.settings, original);
    assert_eq!(next.mode, Mode::Dashboard);
    assert_eq!(state.display.remaining_percent, None);
    assert!(state.diagnostics().is_empty());
    state.complete(next.provider, sample(23.0, false));
    assert_eq!(state.display.remaining_percent, Some(23));
    assert!(current.try_recv().unwrap().is_ok());
}

#[test]
fn appearance_does_not_cancel_scans_but_chart_changes_and_switches_do() {
    let mut state = fixture();
    let (_, mut first) = request(&mut state, Mode::Dashboard);
    let mut saved = state.settings.clone();
    saved.theme = "dark".into();
    assert!(!state.configure(&saved));
    state.complete("codex".into(), sample(54.0, false));
    assert!(first.try_recv().unwrap().is_ok());
    let (_, mut second) = request(&mut state, Mode::Dashboard);
    saved.chart_days = 60;
    state.configure(&saved);
    assert!(second.try_recv().is_err());
    let (_, mut pending) = request(&mut state, Mode::Dashboard);
    saved.active_provider = "cursor".into();
    state.configure(&saved);
    assert!(pending.try_recv().is_err());
    assert!(state
        .complete("codex".into(), sample(67.0, false))
        .is_none());
    assert_eq!(state.display.active_provider, "cursor");
    assert!(state.display.remaining_percent.is_none());
    assert!(!state.display.is_refreshing);
}

#[test]
fn abandoned_rebuild_does_not_leave_a_phantom_worker() {
    let mut state = fixture();
    state.enqueue(None, Mode::Tray, None).unwrap();
    drop(request(&mut state, Mode::Rebuild));
    assert!(state
        .complete("codex".into(), sample(19.0, false))
        .is_none());
    assert!(state.workers.is_empty());
    assert!(!state.display.is_refreshing);
}

#[test]
fn native_timer_defers_to_dashboard_and_rechecks_interval_before_dispatch() {
    let mut state = fixture();
    assert!(state.next_deadline().is_none());
    let mut next = state.settings.clone();
    next.auto_refresh_enabled = true;
    next.auto_refresh_minutes = 1;
    state.configure(&next);
    let due = state.next_deadline().unwrap();
    assert!(state.due_tray_job(due - Duration::from_secs(1)).is_none());
    let (_, _receiver) = request(&mut state, Mode::Dashboard);
    assert!(state.next_deadline().is_none());
    assert!(state.due_tray_job(due).is_none());
    state.complete("codex".into(), sample(45.0, false));
    let before_change = state.next_deadline().unwrap();
    next.auto_refresh_minutes = 7;
    state.configure(&next);
    assert!(state.due_tray_job(before_change).is_none());
    let later = state.next_deadline().unwrap();
    assert_eq!(state.due_tray_job(later).unwrap().mode, Mode::Tray);
    assert!(state.due_tray_job(later).is_none());
    state.complete("codex".into(), sample(41.0, false));
    next.auto_refresh_enabled = false;
    state.configure(&next);
    assert!(state.due_tray_job(later).is_none());
}

#[test]
fn partial_scan_warns_dashboard_and_clears_previous_tray_quota() {
    let mut state = fixture();
    let (_, mut response) = request(&mut state, Mode::Dashboard);
    let mut scan = sample(90.0, false).unwrap();
    scan.stats.rate_limits = None;
    scan.diagnostics.failed_files = 1;
    let scan = crate::finish_scan("codex", Instant::now(), scan.stats, scan.diagnostics);
    state.complete("codex".into(), Ok(scan));
    assert_eq!(
        response.try_recv().unwrap().unwrap().error.as_deref(),
        Some("localScanIncomplete")
    );
    assert_eq!(state.diagnostics()[0].failed_files, 1);
    assert!(state.display.refresh_failed);
    assert_eq!(state.display.remaining_percent, None);
}

#[test]
fn tray_does_not_show_a_previous_logins_quota_while_waiting_or_on_failure() {
    for provider in ["codex", "claude"] {
        let mut state = fixture();
        let mut settings = state.settings.clone();
        settings.active_provider = provider.into();
        state.configure(&settings);
        state
            .display
            .update_usage(provider, Some(&test_rate_limits(None, 67.0)));
        assert!(!state.display.windows.is_empty());
        let (job, _reply) = request(&mut state, Mode::Dashboard);
        assert!(state.display.windows.is_empty());
        assert!(state.display.remaining_percent.is_none());
        let mut result = sample(75.0, false).unwrap();
        if provider == "codex" {
            result.stats.error = Some("codexLocalUnavailable".into());
        } else {
            result.diagnostics.failed_files = 1;
        }
        state.complete(job.unwrap().provider, Ok(result));
        assert!(state.display.refresh_failed);
        assert!(state.display.windows.is_empty());
        assert!(state.display.remaining_percent.is_none());
    }
}

#[test]
fn tray_auto_refresh_delay_follows_settings() {
    let mut settings = default_settings();
    assert_eq!(tray_auto_refresh_delay(&settings), None);

    settings.auto_refresh_enabled = true;
    settings.auto_refresh_minutes = 12;
    assert_eq!(
        tray_auto_refresh_delay(&settings),
        Some(std::time::Duration::from_secs(12 * 60))
    );
}

#[test]
fn changed_history_rejects_preexisting_queued_rebuild_instead_of_recollecting() {
    let mut state = fixture();
    let (job, mut running) = request(&mut state, Mode::Dashboard);
    let (_, mut pending) = request(&mut state, Mode::Rebuild);
    let changed = crate::codex_history::store::CHANGED;
    assert!(state
        .complete(job.unwrap().provider, Err(changed.into()))
        .is_none());
    for waiter in [&mut running, &mut pending] {
        assert!(matches!(waiter.try_recv(),Ok(Err(message)) if message==changed));
    }
    assert!(!state.display.is_refreshing);
    assert!(request(&mut state, Mode::Dashboard).0.is_some());
}
