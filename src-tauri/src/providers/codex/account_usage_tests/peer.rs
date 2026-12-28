use super::*;
use crate::codex_history::store;

const CHILD: &str = "DIAL_HISTORY_TEST_PEER";
const HISTORY: &str = "usage-history.json";

fn peer_home() -> Option<PathBuf> {
    let home = PathBuf::from(env::var_os(CHILD)?);
    assert!(home.parent() == Some(env::temp_dir().as_path()));
    assert!(home
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("ai-usage-test-"));
    assert!(home.join("peer.fixture").is_file());
    Some(home)
}

fn run_peer(home: &Path, test: &str) {
    let module = module_path!().split_once("::").unwrap().1;
    fs::write(home.join("peer.fixture"), []).unwrap();
    let output = std::process::Command::new(env::current_exe().unwrap())
        .arg("--exact")
        .arg(format!("{module}::{test}"))
        .env(CHILD, home)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

fn scan(
    home: &Path,
    tracker: &LoginTracker,
    reader: Option<AccountReader>,
) -> Result<Stats, String> {
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into_owned();
    read_codex_stats(
        &settings,
        &ScanCacheStore::default(),
        false,
        &home.join(HISTORY),
        tracker,
        reader,
    )
    .map(|result| result.stats)
}

#[test]
fn missing_checkpointed_history_blocks_a_new_login_until_the_body_returns() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "first");
    scan(home, &LoginTracker::default(), Some(sample_usage)).unwrap();
    let body = fs::read(&path).unwrap();
    let checkpoint = path.with_extension("checkpoint.json");
    let before = fs::read(&checkpoint).unwrap();
    fs::remove_file(&path).unwrap();
    fake_login(home, "second");

    let result = scan(home, &LoginTracker::default(), Some(sample_usage));
    assert!(matches!(result, Err(message) if message == "historyReadFailed"));
    assert!(!path.exists());
    assert!(fs::read(&checkpoint).unwrap() == before);
    fs::write(&path, body).unwrap();
    let after = scan(home, &LoginTracker::default(), Some(sample_usage)).unwrap();
    assert!(after.account_usage.unwrap().local_history_hidden);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn peer_migration_and_rollback_reject_inflight_rpc() {
    if let Some(home) = peer_home() {
        let path = home.join(HISTORY);
        for mode in ["v2", "legacy"] {
            let revision = store::preview(&path, &home).unwrap().1.revision;
            store::switch(&path, &home, mode, &revision, || Ok(())).unwrap();
        }
        return;
    }

    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    let tracker = LoginTracker::default();
    fake_login(home, "first");
    scan(home, &tracker, Some(sample_usage)).unwrap();
    let original = fs::read(&path).unwrap();
    let before = store::preview(&path, home).unwrap().1.revision;
    let late = scan(
        home,
        &tracker,
        Some(|dir, cancelled| {
            run_peer(dir, "peer_migration_and_rollback_reject_inflight_rpc");
            let mut response = sample_usage(dir, cancelled)?;
            response.daily_tokens.insert("2026-11-08".into(), 999);
            Ok(response)
        }),
    );
    assert!(matches!(late, Err(message) if message == "historyChanged"));
    assert_ne!(store::preview(&path, home).unwrap().1.revision, before);
    assert!(fs::read(&path).unwrap() == original);
    let restored = scan(home, &tracker, Some(|_, _| Err("offline".into()))).unwrap();
    assert_eq!(restored.featured.period_tokens, 20);
    assert!(restored.account_usage.unwrap().cached);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn peer_tray_switch_survives_restart_without_account_snapshots() {
    if let Some(home) = peer_home() {
        let tracker = LoginTracker::default();
        scan(&home, &tracker, None).unwrap();
        fake_login(&home, "private-second");
        scan(&home, &tracker, None).unwrap();
        fake_login(&home, "private-first");
        return;
    }

    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "private-first");
    let tracker = LoginTracker::default();
    let offline: AccountReader = |_, _| Err("offline".into());
    let first = scan(home, &tracker, Some(offline)).unwrap();
    assert!(!first.account_usage.unwrap().local_history_hidden);
    assert!(!tracker.poll(home, &path));

    run_peer(
        home,
        "peer_tray_switch_survives_restart_without_account_snapshots",
    );
    assert!(tracker.poll(home, &path));
    assert!(!tracker.poll(home, &path));
    let after = scan(home, &LoginTracker::default(), Some(offline)).unwrap();
    let usage = after.account_usage.unwrap();
    assert!(usage.local_history_hidden && !usage.cached);
    assert!(UsageHistory::load(&path).unwrap().codex_accounts.is_empty());
    let state = fs::read_to_string(path.with_extension("state.json")).unwrap();
    for private in [
        "private-first",
        "private-second",
        "workspace",
        "fixture-access",
        "fixture-refresh",
        home.to_str().unwrap(),
    ] {
        assert!(!state.contains(private));
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn removing_a_snapshot_in_a_shared_home_invalidates_the_view_and_keeps_evidence() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    let tracker = LoginTracker::default();
    fake_login(home, "first");
    scan(home, &tracker, Some(sample_usage)).unwrap();
    fake_login(home, "second");
    scan(home, &tracker, Some(sample_usage)).unwrap();
    assert!(!tracker.poll(home, &path));
    // Simulate a different writer removing one account, not the entire file.
    let mut history = UsageHistory::load(&path).unwrap();
    history
        .codex_accounts
        .remove(tracker.observe(home).login.key().unwrap())
        .unwrap();
    crate::persistence::write_json_file(&path, &history).unwrap();
    assert!(tracker.poll(home, &path));
    assert!(!tracker.poll(home, &path));
    fake_login(home, "first");
    let restored = scan(
        home,
        &LoginTracker::default(),
        Some(|_, _| Err("offline".into())),
    )
    .unwrap();
    let usage = restored.account_usage.unwrap();
    assert!(usage.local_history_hidden && usage.cached);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn busy_marker_is_retried_after_switching_back() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "first");
    scan(home, &LoginTracker::default(), Some(sample_usage)).unwrap();
    let tracker = LoginTracker::default();
    let held = crate::persistence::lock_file(&path).unwrap();
    fake_login(home, "second");
    let stats = scan(home, &tracker, Some(|_, _| Err("offline".into()))).unwrap();
    assert!(stats.account_usage.unwrap().local_history_hidden);
    assert_eq!(stats.error.as_deref(), Some("historyWriteFailed"));
    drop(held);
    fake_login(home, "first");
    assert!(tracker.poll(home, &path));
    assert!(store::read(&path).unwrap().0.shared(home));
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn new_peer_write_wins_over_a_late_response_in_both_formats() {
    if let Some(home) = peer_home() {
        scan(
            &home,
            &LoginTracker::default(),
            Some(|dir, cancelled| {
                let mut snapshot = sample_usage(dir, cancelled)?;
                snapshot.daily_tokens.insert("2026-11-08".into(), 77);
                Ok(snapshot)
            }),
        )
        .unwrap();
        return;
    }
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    let tracker = LoginTracker::default();
    fake_login(home, "sample");
    scan(home, &tracker, Some(sample_usage)).unwrap();
    for versioned in [false, true] {
        if versioned {
            let token = store::preview(&path, home).unwrap().1.revision;
            store::switch(&path, home, "v2", &token, || Ok(())).unwrap();
        }
        let late = scan(
            home,
            &tracker,
            Some(|dir, cancelled| {
                run_peer(
                    dir,
                    "new_peer_write_wins_over_a_late_response_in_both_formats",
                );
                sample_usage(dir, cancelled)
            }),
        );
        assert!(matches!(late,Err(message) if message==store::CHANGED));
        let saved = scan(home, &tracker, Some(|_, _| Err("offline".into()))).unwrap();
        assert_eq!(saved.featured.period_tokens, 77);
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn peer_trimming_dates_invalidates_a_previous_dashboard_exactly_once() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "first");
    let tracker = LoginTracker::default();
    scan(
        home,
        &tracker,
        Some(|dir, cancelled| {
            let mut snapshot = sample_usage(dir, cancelled)?;
            snapshot.daily_tokens.insert("2021-01-01".into(), 1000);
            Ok(snapshot)
        }),
    )
    .unwrap();
    let mut history = UsageHistory::load(&path).unwrap();
    let snapshot = history.codex_accounts.values_mut().next().unwrap();
    snapshot.daily_tokens.pop_first();
    crate::persistence::write_json_file(&path, &history).unwrap();
    assert!(tracker.poll(home, &path));
    assert!(!tracker.poll(home, &path));
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn peer_cleanup_blocks_the_old_response_but_not_a_new_query() {
    use store::account::{Action, Request};
    if let Some(home) = peer_home() {
        let path = home.join(HISTORY);
        let key = LoginTracker::default().account_scope(&home).unwrap().0;
        let request = Request {
            path: &path,
            home: &home,
            key: &key,
            action: Action::Delete,
        };
        let token = request
            .preview(chrono::Utc::now().date_naive())
            .unwrap()
            .revision;
        request.apply(&token, None, || Ok(())).unwrap();
        return;
    }
    for versioned in [false, true] {
        let path = temp_jsonl_path(HISTORY);
        let home = path.parent().unwrap();
        let tracker = LoginTracker::default();
        fake_login(home, "sample");
        scan(home, &tracker, Some(sample_usage)).unwrap();
        if versioned {
            let token = store::preview(&path, home).unwrap().1.revision;
            store::switch(&path, home, "v2", &token, || Ok(())).unwrap();
        }
        let late = scan(
            home,
            &tracker,
            Some(|dir, cancelled| {
                run_peer(
                    dir,
                    "peer_cleanup_blocks_the_old_response_but_not_a_new_query",
                );
                sample_usage(dir, cancelled)
            }),
        );
        assert!(matches!(late,Err(message) if message==store::CHANGED));
        assert!(tracker.poll(home, &path));
        let restarted = LoginTracker::default();
        let stats = scan(home, &restarted, Some(|_, _| Err("offline".into()))).unwrap();
        let usage = stats.account_usage.unwrap();
        assert!(usage.local_history_hidden && !usage.cached && usage.windows.is_empty());
        assert!(store::read(&path).unwrap().1.codex_accounts.is_empty());
        let refreshed = scan(home, &restarted, Some(sample_usage)).unwrap();
        assert_eq!(refreshed.featured.period_tokens, 20);
        assert!(refreshed.account_usage.unwrap().local_history_hidden);
        assert_eq!(store::read(&path).unwrap().1.codex_accounts.len(), 1);
        fs::remove_dir_all(home).unwrap();
    }
}

fn manage(home: &Path, action: &str) -> Result<(), String> {
    let path = home.join(HISTORY);
    let key = LoginTracker::default().account_scope(home).unwrap().0;
    let request = store::account::Request {
        path: &path,
        home,
        key: &key,
        action: serde_json::from_value(json!(action)).map_err(|_| "unsupported action")?,
    };
    let impact = request.preview(chrono::Utc::now().date_naive())?;
    request.apply(&impact.revision, None, || Ok(()))
}

fn forbidden(
    _: &Path,
    _: &std::sync::atomic::AtomicBool,
) -> Result<codex_account_usage::Snapshot, String> {
    panic!("paused collection must not invoke an account reader")
}

#[test]
fn deletion_and_pause_block_future_queries_across_restart_without_losing_local_control() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    let tracker = LoginTracker::default();
    fake_login(home, "first");
    scan(home, &tracker, Some(sample_usage)).unwrap();
    manage(home, "deleteAndPause").unwrap();
    assert!(tracker.poll(home, &path));
    assert!(!tracker.poll(home, &path));
    for t in [&tracker, &LoginTracker::default()] {
        let usage = scan(home, t, Some(forbidden))
            .unwrap()
            .account_usage
            .unwrap();
        assert_eq!(usage.error.as_deref(), Some("accountPaused"));
        assert!(usage.windows.is_empty() && !usage.cached && usage.local_history_hidden);
        assert!(!t.poll(home, &path));
    }
    manage(home, "restoreLocal").unwrap();
    assert!(tracker.poll(home, &path));
    assert!(!tracker.poll(home, &path));
    for t in [&tracker, &LoginTracker::default()] {
        let usage = scan(home, t, Some(forbidden))
            .unwrap()
            .account_usage
            .unwrap();
        assert!(!usage.local_history_hidden);
    }
    assert!(UsageHistory::load(&path).unwrap().codex_accounts.is_empty());
    fs::remove_file(home.join("auth.json")).unwrap();
    assert!(
        scan(home, &LoginTracker::default(), Some(forbidden))
            .unwrap()
            .account_usage
            .unwrap()
            .local_history_hidden
    );
    fake_login(home, "second");
    assert!(
        scan(home, &LoginTracker::default(), Some(forbidden))
            .unwrap()
            .account_usage
            .unwrap()
            .local_history_hidden
    );
    fake_login(home, "first");
    assert!(manage(home, "restoreLocal").is_err());
    assert!(
        scan(home, &LoginTracker::default(), Some(forbidden))
            .unwrap()
            .account_usage
            .unwrap()
            .local_history_hidden
    );
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn peer_pause_rejects_inflight_rpc_without_touching_existing_snapshot() {
    if let Some(home) = peer_home() {
        manage(&home, "pause").unwrap();
        return;
    }
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "first");
    let tracker = LoginTracker::default();
    scan(home, &tracker, Some(sample_usage)).unwrap();
    let original = fs::read(&path).unwrap();
    let result = scan(
        home,
        &tracker,
        Some(|dir, cancelled| {
            run_peer(
                dir,
                "peer_pause_rejects_inflight_rpc_without_touching_existing_snapshot",
            );
            sample_usage(dir, cancelled)
        }),
    );
    assert!(matches!(result,Err(e) if e==store::CHANGED));
    assert!(tracker.poll(home, &path));
    assert!(!tracker.poll(home, &path));
    let paused = scan(home, &tracker, Some(forbidden))
        .unwrap()
        .account_usage
        .unwrap();
    assert!(paused.windows.is_empty() && !paused.cached);
    assert_eq!(fs::read(&path).unwrap(), original);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn live_only_neither_uses_nor_updates_saved_account_when_offline_or_online() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "first");
    let tracker = LoginTracker::default();
    scan(home, &tracker, Some(sample_usage)).unwrap();
    let old = UsageHistory::load(&path).unwrap();
    manage(home, "liveOnly").unwrap();
    assert!(tracker.poll(home, &path));
    assert!(!tracker.poll(home, &path));
    let online = scan(
        home,
        &tracker,
        Some(|dir, cancelled| {
            let mut fresh = sample_usage(dir, cancelled)?;
            fresh.daily_tokens.insert("2026-11-08".into(), 42);
            Ok(fresh)
        }),
    )
    .unwrap();
    assert_eq!(online.featured.period_tokens, 42);
    let offline: AccountReader = |_, _| Err("offline".into());
    let live = scan(home, &tracker, Some(offline))
        .unwrap()
        .account_usage
        .unwrap();
    assert!(live.windows.is_empty() && !live.cached);
    assert_eq!(
        UsageHistory::load(&path).unwrap().codex_accounts,
        old.codex_accounts
    );
    manage(home, "resume").unwrap();
    let normal = scan(home, &tracker, Some(offline)).unwrap();
    assert_eq!(normal.featured.period_tokens, 20);
    assert!(normal.account_usage.unwrap().cached);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn corrupt_collection_metadata_must_not_default_to_querying() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "first");
    fs::write(path.with_extension("state.json"), b"{").unwrap();
    assert!(scan(home, &LoginTracker::default(), Some(forbidden)).is_err());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn empty_directory_policy_is_private_persistent_and_scoped_even_without_snapshots() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "private-first");
    manage(home, "pause").unwrap();
    assert!(!path.exists());
    let state = fs::read_to_string(path.with_extension("state.json")).unwrap();
    for private in [
        home.to_str().unwrap(),
        "workspace",
        "private-first",
        "fixture-access",
        "fixture-refresh",
    ] {
        assert!(!state.contains(private));
    }
    assert!(manage(home, "pause").is_err());
    let second = home.join("other");
    fs::create_dir(&second).unwrap();
    fake_login(&second, "private-first");
    let mut settings = default_settings();
    settings.codex_home = second.to_string_lossy().into_owned();
    let result = read_codex_stats(
        &settings,
        &ScanCacheStore::default(),
        false,
        &path,
        &LoginTracker::default(),
        Some(sample_usage),
    )
    .unwrap();
    assert_eq!(result.stats.featured.period_tokens, 20);
    fake_login(home, "second");
    scan(home, &LoginTracker::default(), None).unwrap();
    fake_login(home, "private-first");
    assert!(manage(home, "restoreLocal").is_err());
    manage(home, "resume").unwrap();
    let usage = scan(home, &LoginTracker::default(), Some(sample_usage))
        .unwrap()
        .account_usage
        .unwrap();
    assert!(usage.local_history_hidden);
    assert_eq!(UsageHistory::load(&path).unwrap().codex_accounts.len(), 2);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn policy_persists_through_switches_and_cleaning_both_copies_never_recreates_the_snapshot() {
    for active_v2 in [false, true] {
        let path = temp_jsonl_path(HISTORY);
        let home = path.parent().unwrap();
        fake_login(home, "first");
        scan(home, &LoginTracker::default(), Some(sample_usage)).unwrap();
        manage(home, "pause").unwrap();
        let switch = |mode| {
            let token = store::preview(&path, home).unwrap().1.revision;
            store::switch(&path, home, mode, &token, || Ok(())).unwrap()
        };
        switch("v2");
        if !active_v2 {
            switch("legacy");
        }
        let current = if active_v2 {
            path.with_extension("v2.json")
        } else {
            path.clone()
        };
        let other = if active_v2 {
            path.clone()
        } else {
            path.with_extension("v2.json")
        };
        manage(home, "delete").unwrap();
        let remaining = fs::read(&current).unwrap();
        assert!(fs::read_to_string(&other)
            .unwrap()
            .contains("workspace::first"));
        manage(home, "cleanCopy").unwrap();
        assert_eq!(remaining, fs::read(&current).unwrap());
        assert!(!fs::read_to_string(&other)
            .unwrap()
            .contains("workspace::first"));
        assert!(manage(home, "cleanCopy").is_err());
        manage(home, "restoreLocal").unwrap();
        if !active_v2 {
            switch("v2");
            switch("legacy");
        }
        let usage = scan(home, &LoginTracker::default(), Some(forbidden))
            .unwrap()
            .account_usage
            .unwrap();
        assert!(!usage.local_history_hidden && usage.windows.is_empty());
        assert!(UsageHistory::load(&path).unwrap().codex_accounts.is_empty());
        fs::remove_dir_all(home).unwrap();
    }
}

#[test]
fn second_login_during_delete_protection_permanently_vetoes_restore_even_after_switchback() {
    for operation in ["tray", "policy", "poll"] {
        let path = temp_jsonl_path(HISTORY);
        let home = path.parent().unwrap();
        fake_login(home, "first");
        scan(home, &LoginTracker::default(), Some(sample_usage)).unwrap();
        manage(home, "deleteAndPause").unwrap();
        let tracker = LoginTracker::default();
        scan(home, &tracker, Some(forbidden)).unwrap();
        fake_login(home, "second");
        assert!(manage(home, "restoreLocal").is_err());
        match operation {
            "tray" => {
                scan(home, &LoginTracker::default(), None).unwrap();
            }
            "policy" => manage(home, "liveOnly").unwrap(),
            _ => assert!(tracker.poll(home, &path)),
        }
        fake_login(home, "first");
        assert!(manage(home, "restoreLocal").is_err());
        assert!(store::read(&path).unwrap().0.shared(home));
        fs::remove_dir_all(home).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn alternate_spelling_of_a_managed_folder_cannot_restart_queries() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "first");
    manage(home, "pause").unwrap();
    let alias = home.join("alias");
    std::os::unix::fs::symlink(home, &alias).unwrap();
    for folder in [alias, home.join(".")] {
        let result = scan(&folder, &LoginTracker::default(), Some(forbidden)).unwrap();
        assert!(result.account_usage.unwrap().local_history_hidden);
        assert!(manage(&folder, "resume").is_err());
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_previously_scanned_path_alias_loses_old_dashboard_when_owner_pauses() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "first");
    let alias = home.join(".");
    let tracker = LoginTracker::default();
    let usage = scan(&alias, &tracker, Some(|_, _| Err("offline".into())))
        .unwrap()
        .account_usage
        .unwrap();
    assert!(!usage.local_history_hidden);
    manage(home, "pause").unwrap();
    assert!(tracker.poll(&alias, &path));
    assert!(!tracker.poll(&alias, &path));
    assert!(
        scan(&alias, &tracker, Some(forbidden))
            .unwrap()
            .account_usage
            .unwrap()
            .local_history_hidden
    );
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn legacy_isolation_and_pending_tracker_evidence_cannot_be_unlocked() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "first");
    let tracker = LoginTracker::default();
    scan(home, &tracker, Some(sample_usage)).unwrap();
    let key = tracker.account_scope(home).unwrap().0;
    store::remember_shared(&path, home).unwrap();
    manage(home, "deleteAndPause").unwrap();
    assert!(manage(home, "restoreLocal").is_err());
    let guard = crate::persistence::lock_file(&path).unwrap();
    fake_login(home, "second");
    tracker.observe(home);
    fake_login(home, "first");
    tracker.observe(home);
    assert!(!tracker.can_restore(home, &key));
    drop(guard);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn policy_changes_are_bound_to_the_reviewed_state_and_duplicate_rules_fail_closed() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "first");
    let key = LoginTracker::default().account_scope(home).unwrap().0;
    let req = store::account::Request {
        path: &path,
        home,
        key: &key,
        action: store::account::Action::LiveOnly,
    };
    let preview = req.preview(chrono::Utc::now().date_naive()).unwrap();
    manage(home, "pause").unwrap();
    assert!(req.apply(&preview.revision, None, || Ok(())).is_err());
    let manifest = path.with_extension("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    let rules = state["rules"].take().to_string();
    let entries = &rules[1..rules.len() - 1];
    let repeated = state.to_string().replace(
        "\"rules\":null",
        &format!("\"rules\":{{{entries},{entries}}}"),
    );
    fs::write(&manifest, &repeated).unwrap();
    assert!(scan(home, &LoginTracker::default(), Some(forbidden)).is_err());
    assert_eq!(fs::read_to_string(&manifest).unwrap(), repeated);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn interrupted_combined_delete_reserves_pause_and_protection_before_touching_data() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "first");
    let tracker = LoginTracker::default();
    scan(home, &tracker, Some(sample_usage)).unwrap();
    let original = fs::read(&path).unwrap();
    let key = tracker.account_scope(home).unwrap().0;
    let request = store::account::Request {
        path: &path,
        home,
        key: &key,
        action: store::account::Action::DeleteAndPause,
    };
    let preview = request.preview(chrono::Utc::now().date_naive()).unwrap();
    let ticket = store::Ticket::new(&path);
    assert!(request
        .apply(&preview.revision, None, || ticket.check(&path))
        .is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    let guarded = scan(home, &LoginTracker::default(), Some(forbidden)).unwrap();
    assert!(guarded.account_usage.unwrap().local_history_hidden);
    manage(home, "deleteAndPause").unwrap();
    assert!(UsageHistory::load(&path).unwrap().codex_accounts.is_empty());
    manage(home, "restoreLocal").unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn missing_primary_cannot_silently_resume_queries_or_forget_a_mixed_folder() {
    let path = temp_jsonl_path(HISTORY);
    let home = path.parent().unwrap();
    fake_login(home, "first");
    let tracker = LoginTracker::default();
    scan(home, &tracker, Some(sample_usage)).unwrap();
    manage(home, "pause").unwrap();
    fake_login(home, "second");
    scan(home, &tracker, None).unwrap();
    let primary = path.with_extension("state.json");
    let previous = fs::read(&primary).unwrap();
    fs::remove_file(&primary).unwrap();
    assert!(scan(home, &LoginTracker::default(), Some(forbidden)).is_err());
    assert!(!primary.exists());
    let report = store::recovery::diagnose(&path);
    assert!(report.can_recover);
    store::recovery::recover(&path, &report.revision, || Ok(())).unwrap();
    assert_eq!(fs::read(&primary).unwrap(), previous);
    let result = scan(home, &LoginTracker::default(), Some(forbidden))
        .unwrap()
        .account_usage
        .unwrap();
    assert!(result.local_history_hidden && result.windows.is_empty());
    assert_eq!(result.error.as_deref(), Some("accountPaused"));
    fs::remove_dir_all(home).unwrap();
}
