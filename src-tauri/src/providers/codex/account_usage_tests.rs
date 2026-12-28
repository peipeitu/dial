mod peer;
use super::*;
use crate::codex_history::UsageHistory;
use crate::{empty_stats, settings::default_settings, tests::temp_jsonl_path};
use base64::{engine::general_purpose, Engine};

fn local_stats(tokens: u64) -> Stats {
    let mut stats = empty_stats("Codex", "CD", 30, "missing local DB".into(), json!({}));
    stats.totals.total_tokens = tokens;
    stats.featured.period_tokens = tokens;
    stats.daily_series.last_mut().unwrap().tokens = tokens;
    stats
}

fn fake_login(home: &Path, subject: &str) {
    fake_auth(home, "workspace", json!({"sub":subject, "name":subject}));
}

fn fake_auth(home: &Path, account: &str, claims: Value) {
    let payload = general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
    let auth = json!({"tokens":{"account_id":account,"id_token":format!("sample.{payload}.sample"),
        "access_token":"fixture-access", "refresh_token":"fixture-refresh"}});
    fs::write(home.join("auth.json"), auth.to_string()).unwrap();
}

fn sample_usage(
    _: &Path,
    _: &std::sync::atomic::AtomicBool,
) -> Result<codex_account_usage::Snapshot, String> {
    codex_account_usage::parse_snapshot(
        json!({
            "dailyUsageBuckets":[{"startDate":"2026-11-08","tokens":20}]
        }),
        "2026-11-09T00:00:00Z".into(),
    )
}

#[test]
fn refresh_isolates_logins_and_rejects_mid_query_changes() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let cache = ScanCacheStore::default();
    let logins = LoginTracker::default();
    let scan = |read| {
        read_codex_stats(&settings, &cache, false, &path, &logins, read)
            .unwrap()
            .stats
    };
    let offline: AccountReader = |_, _| Err("offline".into());
    fake_login(home, "first");
    assert!(scan(None).account_usage.is_none());
    assert!(!path.exists());
    assert_eq!(scan(Some(sample_usage)).featured.period_tokens, 20);
    let saved = fs::read(&path).unwrap();
    let cached = scan(Some(offline));
    assert_eq!(cached.featured.period_tokens, 20);
    assert!(cached.account_usage.unwrap().cached);

    let changed = scan(Some(|dir, cancelled| {
        fake_login(dir, "second");
        sample_usage(dir, cancelled)
    }));
    assert_eq!(changed.featured.period_tokens, 0);
    assert!(changed
        .account_usage
        .unwrap()
        .error
        .unwrap()
        .contains("changed"));
    let second = scan(Some(offline)).account_usage.unwrap();
    assert!(!second.cached);
    assert!(second.windows.is_empty());
    assert_eq!(fs::read(&path).unwrap(), saved);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_peer_retargeting_settings_during_a_query_prevents_history_publication() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    fake_login(home, "first");
    let result = read_codex_stats(
        &settings,
        &ScanCacheStore::default(),
        false,
        &path,
        &LoginTracker::default(),
        Some(|dir, cancelled| {
            let mut other = default_settings();
            other.codex_home = dir.join("other").to_string_lossy().into();
            fs::write(
                dir.join("settings.json"),
                serde_json::to_vec(&other).unwrap(),
            )
            .unwrap();
            sample_usage(dir, cancelled)
        }),
    );
    let published = path.exists();
    fs::remove_dir_all(home).unwrap();
    assert!(!published && result.is_err());
}

// Lifecycle design check only. A deletion policy must preserve shared-home
// evidence across restart and reject responses begun before the deletion.
#[test]
fn removing_only_a_snapshot_loses_isolation_and_allows_late_repopulation() {
    let home = Path::new("fixture");
    let a = "fixture::workspace::a";
    let b = "fixture::workspace::b";
    let snapshot = sample_usage(home, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    let mut original = UsageHistory::default();
    for key in [a, b] {
        original.codex_accounts.insert(key.into(), snapshot.clone());
    }
    let backup = serde_json::to_vec(&original).unwrap();
    let mut draft = original.clone();
    assert!(draft.has_other_login(home, Some(a)));
    draft.codex_accounts.remove(b);
    assert!(!draft.has_other_login(home, Some(a)));
    let (_, cached, _) =
        codex_account_usage::resolve_snapshot(&mut draft.codex_accounts, Some(b), Ok(snapshot));
    assert!(!cached && draft.codex_accounts.contains_key(b));
    assert_eq!(serde_json::to_vec(&original).unwrap(), backup);
}

#[test]
fn observed_round_trip_during_query_discards_the_response() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    static TRACKER: std::sync::OnceLock<LoginTracker> = std::sync::OnceLock::new();
    let tracker = TRACKER.get_or_init(LoginTracker::default);
    fake_login(home, "a");
    let scan = read_codex_stats(
        &settings,
        &ScanCacheStore::default(),
        false,
        &path,
        tracker,
        Some(|dir, cancelled| {
            fake_login(dir, "b");
            TRACKER.get().unwrap().observe(dir);
            fake_login(dir, "a");
            sample_usage(dir, cancelled)
        }),
    )
    .unwrap();
    assert!(scan.stats.account_usage.unwrap().windows.is_empty());
    assert!(!path.exists());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn peer_process_switch_invalidates_a_live_dashboard_even_when_login_switches_back() {
    const CHILD: &str = "DIAL_TEST_LOGIN_PEER";
    if let Ok(folder) = env::var(CHILD) {
        let dir = Path::new(&folder);
        assert!(dir.starts_with(env::temp_dir()));
        let mut settings = default_settings();
        settings.codex_home = folder.clone();
        fake_login(dir, "b");
        let result = read_codex_stats(
            &settings,
            &ScanCacheStore::default(),
            false,
            &dir.join("usage-history.json"),
            &LoginTracker::default(),
            Some(sample_usage),
        )
        .unwrap();
        assert!(result.stats.account_usage.unwrap().local_history_hidden);
        fake_login(dir, "a");
        return;
    }
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let tracker = LoginTracker::default();
    fake_login(home, "a");
    let scan = |read| {
        read_codex_stats(
            &settings,
            &ScanCacheStore::default(),
            false,
            &path,
            &tracker,
            read,
        )
        .unwrap()
        .stats
    };
    assert!(
        !scan(Some(sample_usage))
            .account_usage
            .unwrap()
            .local_history_hidden
    );
    assert!(!tracker.poll(home, &path));
    let status = std::process::Command::new(env::current_exe().unwrap())
        .arg("--exact")
        .arg(
            concat!(
                module_path!(),
                "::peer_process_switch_invalidates_a_live_dashboard_even_when_login_switches_back"
            )
            .split_once("::")
            .unwrap()
            .1,
        )
        .env(CHILD, home)
        .output()
        .unwrap();
    assert!(status.status.success());
    assert!(String::from_utf8_lossy(&status.stdout).contains("1 passed"));
    let saved = fs::read(&path).unwrap();
    assert!(tracker.poll(home, &path));
    assert!(!tracker.poll(home, &path));
    assert_eq!(fs::read(&path).unwrap(), saved);
    let usage = scan(Some(|_, _| Err("offline".into())))
        .account_usage
        .unwrap();
    assert!(usage.cached && usage.local_history_hidden);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn poll_detects_signout_and_a_tray_only_switch_without_service_calls_or_snapshots() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let tracker = LoginTracker::default();
    fake_login(home, "a");
    let scan = || {
        read_codex_stats(
            &settings,
            &ScanCacheStore::default(),
            false,
            &path,
            &tracker,
            None,
        )
        .unwrap()
    };
    scan();
    assert!(!tracker.poll(home, &path));
    fake_login(home, "b");
    scan();
    assert!(tracker.poll(home, &path));
    assert!(!tracker.poll(home, &path));
    fs::remove_file(home.join("auth.json")).unwrap();
    assert!(tracker.poll(home, &path));
    assert!(!tracker.poll(home, &path));
    assert!(!path.exists());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn tray_read_of_new_foreign_snapshot_still_invalidates_a_previous_dashboard() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let tracker = LoginTracker::default();
    let scan = |read| {
        read_codex_stats(
            &settings,
            &ScanCacheStore::default(),
            false,
            &path,
            &tracker,
            read,
        )
        .unwrap()
    };
    fake_login(home, "a");
    scan(Some(sample_usage));
    let mut saved = UsageHistory::load(&path).unwrap();
    saved.codex_accounts.insert(
        format!("{}::workspace::b", settings.codex_home),
        sample_usage(home, &Default::default()).unwrap(),
    );
    crate::persistence::write_json_file(&path, &saved).unwrap();
    scan(None);
    assert!(tracker.poll(home, &path));
    assert!(!tracker.poll(home, &path));
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn same_home_switch_hides_unassigned_history_even_offline_and_after_restart() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let old = json!({"sessions":{"old":{"createdDate":"2026-11-08","model":"old-model",
        "source":"local","workspace":"private-project","tokensUsed":700}}});
    fs::write(
        &path,
        json!({"codex":{&settings.codex_home:old.clone()}}).to_string(),
    )
    .unwrap();
    let cache = ScanCacheStore::default();
    let logins = LoginTracker::default();
    let scan = |read| {
        read_codex_stats(&settings, &cache, false, &path, &logins, read)
            .unwrap()
            .stats
    };
    let offline: AccountReader = |_, _| Err("offline".into());
    fake_login(home, "first");
    let first = scan(Some(sample_usage));
    assert_eq!(first.workspaces[0].value, 700);
    assert_eq!(first.featured.period_tokens, 20);
    let saved = fs::read(&path).unwrap();
    fake_login(home, "second");
    for mode in [Some(offline), None] {
        let stats = scan(mode);
        assert!(stats.workspaces.is_empty());
        assert!(stats.models.is_empty());
        assert_eq!(stats.totals.threads, 0);
        assert!(!serde_json::to_string(&stats)
            .unwrap()
            .contains("private-project"));
    }
    assert_eq!(fs::read(&path).unwrap(), saved);
    let second = scan(Some(|dir, cancelled| {
        let mut result = sample_usage(dir, cancelled)?;
        result.daily_tokens.insert("2026-11-08".into(), 42);
        Ok(result)
    }));
    assert_eq!(second.featured.period_tokens, 42);
    assert!(second.workspaces.is_empty());
    fake_login(home, "first");
    let restored = read_codex_stats(
        &settings,
        &ScanCacheStore::default(),
        false,
        &path,
        &Default::default(),
        Some(offline),
    )
    .unwrap()
    .stats;
    assert_eq!(restored.featured.period_tokens, 20);
    assert!(restored.account_usage.unwrap().cached);
    assert!(restored.workspaces.is_empty());
    let disk: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(disk["codexAccounts"].as_object().unwrap().len(), 2);
    assert_eq!(
        disk["codex"][&settings.codex_home]["sessions"],
        old["sessions"]
    );
    fs::remove_file(home.join("auth.json")).unwrap();
    let logged_out = scan(Some(offline));
    assert!(logged_out.workspaces.is_empty());
    assert!(!logged_out.account_usage.unwrap().cached);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn tray_only_switch_in_a_warm_directory_cannot_resurface_another_users_live_quota() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let rollout = home.join("rollout.jsonl");
    let event = json!({"timestamp":crate::iso_now(),"type":"event_msg","payload":{
        "type":"token_count","info":{"total_token_usage":{"total_tokens":77}},
        "rate_limits":{"limit_id":"codex","plan_type":"pro","primary":{"window_minutes":300,"used_percent":62}}
    }});
    fs::write(&rollout, event.to_string()).unwrap();
    let db = Connection::open(home.join("state_5.sqlite")).unwrap();
    db.execute(
        "CREATE TABLE threads (id, title, source, model, cwd, archived, tokens_used,
        rollout_path, created_at, updated_at)",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO threads VALUES ('session','private-title','cli','model','/private-folder',
        0,77,?1,?2,?2)",
        rusqlite::params![rollout.to_str().unwrap(), Local::now().timestamp()],
    )
    .unwrap();
    let cache = ScanCacheStore::default();
    let logins = LoginTracker::default();
    let scan = || read_codex_stats(&settings, &cache, false, &path, &logins, None).unwrap();
    fake_login(home, "first");
    let first = scan();
    assert_eq!(
        first.stats.rate_limits.unwrap().windows[0].remaining_percent,
        38.0
    );
    assert_eq!(first.stats.account.plan_type.as_deref(), Some("pro"));
    assert_eq!(first.stats.latest_threads[0].title, "private-title");
    assert_eq!(scan().diagnostics.cache_hits, 1);
    let saved = fs::read(&path).unwrap();
    db.execute("UPDATE threads SET tokens_used=999, cwd='/new-folder'", [])
        .unwrap();
    // No RPC, so even a failed first account query cannot leave a cross-login gap.
    for subject in ["second", "first"] {
        fake_login(home, subject);
        let next = scan().stats;
        assert!(next.latest_threads.is_empty() && next.workspaces.is_empty());
        assert!(next.rate_limits.is_none() && next.rate_limit_history.is_empty());
        assert!(next.account.plan_type.is_none() && next.account_usage.is_none());
        assert_eq!(fs::read(&path).unwrap(), saved);
    }
    drop(db);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_failed_tray_read_during_a_switch_still_invalidates_the_old_scope() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let logins = LoginTracker::default();
    let scan = |read| {
        read_codex_stats(
            &settings,
            &ScanCacheStore::default(),
            false,
            &path,
            &logins,
            read,
        )
    };
    fake_login(home, "a");
    scan(Some(sample_usage as AccountReader)).unwrap();
    let db = home.join("state_5.sqlite");
    fake_login(home, "b");
    fs::write(&db, b"broken").unwrap();
    assert!(scan(None).is_err());
    assert!(store::read(&path).unwrap().0.shared(home));
    fs::remove_file(db).unwrap();
    fake_login(home, "a");
    let usage = scan(Some(|_, _| Err("offline".into())))
        .unwrap()
        .stats
        .account_usage
        .unwrap();
    assert!(usage.cached && usage.local_history_hidden);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn account_fallback_requires_the_same_home_organization_and_subject() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let other = home.join("other");
    fs::create_dir(&other).unwrap();
    let logins = LoginTracker::default();
    let scan = |dir: &Path, read| {
        let mut settings = default_settings();
        settings.codex_home = dir.to_string_lossy().into();
        read_codex_stats(
            &settings,
            &ScanCacheStore::default(),
            false,
            &path,
            &logins,
            Some(read),
        )
        .unwrap()
        .stats
    };
    let offline: AccountReader = |_, _| Err("offline".into());
    let claims = json!({"sub":"subject-1","name":"Same label"});
    fake_auth(home, "org-1", claims.clone());
    let first = scan(home, sample_usage as AccountReader);
    let ipc = serde_json::to_string(&first).unwrap();
    let disk = fs::read_to_string(&path).unwrap();
    assert!(disk.contains("::org-1::subject-1"));
    for private in ["fixture-access", "fixture-refresh", "sample.", "Same label"] {
        assert!(!disk.contains(private));
    }
    for private in [
        "org-1",
        "subject-1",
        "fixture-access",
        "fixture-refresh",
        "sample.",
    ] {
        assert!(!ipc.contains(private));
    }
    fake_auth(&other, "org-1", claims.clone());
    let other_stats = scan(&other, offline).account_usage.unwrap();
    assert!(!other_stats.cached && !other_stats.local_history_hidden);
    fake_auth(home, "org-2", claims);
    let switched = scan(home, offline).account_usage.unwrap();
    assert!(!switched.cached && switched.local_history_hidden);
    fake_auth(home, "org-1", json!({"sub":"subject-1","name":"New label"}));
    let restored = scan(home, offline);
    assert!(restored.account_usage.unwrap().cached);
    assert_eq!(restored.account.display_name, "New label");
    assert_eq!(fs::read_to_string(&path).unwrap(), disk);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn external_login_is_transient_and_conflicting_or_incomplete_claims_are_rejected() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let scan = || {
        read_codex_stats(
            &settings,
            &ScanCacheStore::default(),
            false,
            &path,
            &Default::default(),
            Some(sample_usage),
        )
        .unwrap()
        .stats
    };
    let transient = scan();
    assert_eq!(transient.featured.period_tokens, 20);
    assert!(!transient.account_usage.unwrap().identity_available);
    for (account, claims) in [
        (
            "work",
            json!({"sub":"user","https://api.openai.com/auth":{"chatgpt_account_id":"other"}}),
        ),
        ("work", json!({"name":"Someone"})),
        ("work", json!({"sub":"  "})),
        ("work:", json!({"sub":"user"})),
        ("work", json!({"sub":":user"})),
        ("  ", json!({"sub":"user"})),
    ] {
        fake_auth(home, account, claims);
        let stats = scan();
        let usage = stats.account_usage.unwrap();
        assert_eq!(stats.account.display_name, "Codex");
        assert!(!usage.cached && usage.local_history_hidden && usage.windows.is_empty());
        assert!(usage.error.is_some());
    }
    assert!(!path.exists());
    fs::remove_dir_all(home).unwrap();
}

fn three_year_document(directory: &str) -> Value {
    let end = chrono::NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();
    let mut daily = serde_json::Map::new();
    let mut sessions = serde_json::Map::new();
    for day in 0..1095 {
        let date = (end - Duration::days(day)).to_string();
        daily.insert(date.clone(), json!(1000));
        for n in 0..4 {
            sessions.insert(format!("session-{day}-{n}"),json!({
                "createdDate":date,"model":"old-model","source":"local","workspace":"private","tokensUsed":250
            }));
        }
    }
    let key = |n| format!("{}::workspace::user-{n}", directory);
    let accounts = (1..=4).map(|n| (key(n),json!({
        "dailyTokens":daily,"lifetimeTokens":2_000_000+n,"fetchedAt":"2026-01-01T00:00:00Z"
    }))).collect::<serde_json::Map<_,_>>();
    json!({"codex":{(directory):{
        "dailyTokens":daily,"sessions":sessions,"rateLimitHistory":[]
    }},"codexAccounts":accounts})
}

#[test]
fn single_account_projection_and_reversible_staging_on_three_year_fixture() {
    let source = temp_jsonl_path("usage-history.json");
    let home = source.parent().unwrap();
    let mut original = three_year_document(home.to_str().unwrap());
    let expected_key = format!("{}::workspace::user-2", home.display());
    original["codexAccounts"][&expected_key]["dailyTokens"]["2025-12-31"] = json!(37);
    let bytes = serde_json::to_vec(&original).unwrap();
    fs::write(&source, &bytes).unwrap();
    fake_login(home, "user-2");
    let identity = LoginTracker::default().observe(home);
    let history = UsageHistory::load(&source).unwrap();
    let selected = &history.codex_accounts[identity.login.key().unwrap()];
    let daily = &original["codexAccounts"][&expected_key]["dailyTokens"];
    assert_eq!(
        serde_json::to_value(selected).unwrap(),
        json!({
            "fetchedAt":"2026-01-01T00:00:00Z", "dailyTokens":daily, "lifetimeTokens":2_000_002
        })
    );
    let select = |mode| {
        let revision = store::preview(&source, home).unwrap().1.revision;
        store::switch(&source, home, mode, &revision, || Ok(()))
    };
    for target in ["v2", "legacy", "v2"] {
        select(target).unwrap();
        assert!(store::read(&source).unwrap().0.shared(home));
        assert_eq!(UsageHistory::load(&source).unwrap(), history);
        assert_eq!(fs::read(&source).unwrap(), bytes);
    }
    // File selection, inventory and normal scans must agree after a restart.
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let scan = |read| {
        read_codex_stats(
            &settings,
            &ScanCacheStore::default(),
            false,
            &source,
            &LoginTracker::default(),
            Some(read),
        )
        .unwrap()
        .stats
    };
    let offline: AccountReader = |_, _| Err("offline".into());
    let active = scan(offline);
    assert_eq!(
        active.paths["usageHistoryPath"],
        source.with_extension("v2.json").to_string_lossy().as_ref()
    );
    assert_eq!(active.totals.total_tokens, 2_000_002);
    assert_eq!(scan(sample_usage).totals.total_tokens, 20);
    assert_eq!(scan(offline).totals.total_tokens, 20);
    let (updated, info) = store::preview(&source, home).unwrap();
    assert!(select("legacy").is_err());
    let data = serde_json::to_value(updated).unwrap();
    assert_eq!(data["codex"], original["codex"]);
    for n in [1, 3, 4] {
        let key = format!("{}::workspace::user-{n}", home.display());
        assert_eq!(data["codexAccounts"][&key], original["codexAccounts"][&key]);
    }
    let info = serde_json::to_value(info).unwrap();
    assert_eq!(info["mode"], "v2");
    assert_eq!(info["canRollback"], false);
    assert_eq!(info["shared"], true);
    assert_eq!(fs::read(&source).unwrap(), bytes);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn only_confirmed_conflicts_survive_restarts_including_focus_only_switches() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let tracker = LoginTracker::default();
    fake_login(home, "a");
    tracker.observe(home);
    tracker.poll(home, &path);
    for claims in [
        json!({"name":"renamed","sub":"a"}),
        json!({"name":"unknown"}),
    ] {
        fake_auth(home, "workspace", claims);
        tracker.poll(home, &path);
    }
    fs::remove_file(home.join("auth.json")).unwrap();
    tracker.poll(home, &path);
    assert!(!store::read(&path).unwrap().0.shared(home));
    fake_login(home, "b");
    assert!(tracker.poll(home, &path));
    assert!(store::read(&path).unwrap().0.shared(home));
    assert!(!store::read(&path).unwrap().0.shared(&home.join("other")));
    assert!(!path.exists());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn three_year_history_corrects_only_the_selected_snapshot_and_preserves_unassigned_sessions() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let original = three_year_document(&settings.codex_home);
    let key = |n| format!("{}::workspace::user-{n}", settings.codex_home);
    fs::write(&path, original.to_string()).unwrap();
    fake_login(home, "user-2");
    let scan = |read| {
        read_codex_stats(
            &settings,
            &ScanCacheStore::default(),
            false,
            &path,
            &Default::default(),
            Some(read),
        )
        .unwrap()
        .stats
    };
    let offline: AccountReader = |_, _| Err("offline".into());
    let cached = scan(offline);
    assert_eq!(cached.totals.total_tokens, 2_000_002);
    assert_eq!(cached.account_usage.unwrap().windows[2].tokens, 30_000);
    assert!(cached.workspaces.is_empty());
    let corrected = scan(sample_usage);
    assert_eq!(corrected.totals.total_tokens, 20);
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["codex"], original["codex"]);
    assert_eq!(saved["codexAccounts"].as_object().unwrap().len(), 4);
    for n in [1, 3, 4] {
        assert_eq!(
            saved["codexAccounts"][key(n)],
            original["codexAccounts"][key(n)]
        );
    }
    assert_eq!(scan(offline).totals.total_tokens, 20);
    fake_login(home, "user-3");
    assert_eq!(scan(offline).totals.total_tokens, 2_000_003);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn ambiguous_account_keys_cannot_read_another_logins_snapshot() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let key = format!("{}::workspace::team::member", settings.codex_home);
    let snapshot = sample_usage(home, &Default::default()).unwrap();
    let old = json!({"codexAccounts": { key: snapshot }}).to_string();
    fs::write(&path, &old).unwrap();
    fake_login(home, "team::member");
    let stats = read_codex_stats(
        &settings,
        &ScanCacheStore::default(),
        false,
        &path,
        &Default::default(),
        Some(|_, _| Err("offline".into())),
    )
    .unwrap()
    .stats;
    assert!(!stats.account_usage.unwrap().cached);
    assert_eq!(fs::read_to_string(&path).unwrap(), old);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn busy_history_keeps_fresh_results_without_overwriting_another_writer() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    fake_login(home, "sample");
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let cache = ScanCacheStore::default();
    let logins = LoginTracker::default();
    let scan = || {
        read_codex_stats(&settings, &cache, false, &path, &logins, Some(sample_usage))
            .unwrap()
            .stats
    };
    let held = File::create(path.with_extension("json.lock")).unwrap();
    held.lock().unwrap();
    let stats = scan();
    assert_eq!(stats.featured.period_tokens, 20);
    assert_eq!(stats.error.as_deref(), Some("historyWriteFailed"));
    assert!(!path.exists());
    fs::write(
        &path,
        r#"{"codex":{"/other":{"dailyTokens":{"2026-10-08":500}}}}"#,
    )
    .unwrap();
    drop(held);
    let stats = scan();
    assert_eq!(stats.error, None);
    assert_eq!(
        stats.paths["usageHistoryPath"],
        path.to_string_lossy().as_ref()
    );
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["codex"]["/other"]["dailyTokens"]["2026-10-08"], 500);
    assert_eq!(saved["codexAccounts"].as_object().unwrap().len(), 1);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn fresh_account_usage_survives_damaged_history_without_overwriting_it() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    fake_login(home, "fixture");
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let cache = ScanCacheStore::default();
    let logins = LoginTracker::default();
    for invalid in [
        "{",
        r#"{"codex":{"saved":{"sessions":[]}}}"#,
        r#"{"version":99,"futureData":[1]}"#,
        r#"{"codex":{"saved":{"futureField":1}}}"#,
        r#"{"codexAccounts":{"other":{"dailyTokens":{},"fetchedAt":"x","futureField":1}}}"#,
    ] {
        fs::write(&path, invalid).unwrap();
        let stats = read_codex_stats(&settings, &cache, false, &path, &logins, Some(sample_usage))
            .unwrap()
            .stats;
        assert_eq!(stats.featured.period_tokens, 20);
        assert!(stats.error.is_some());
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    }
    fs::write(home.join("state_5.sqlite"), b"damaged").unwrap();
    fs::write(
        &path,
        r#"{"codex":{"/legacy":{"dailyTokens":{"2026-10-08":999}}}}"#,
    )
    .unwrap();
    let stats = read_codex_stats(&settings, &cache, false, &path, &logins, Some(sample_usage))
        .unwrap()
        .stats;
    assert_eq!(stats.featured.period_tokens, 20);
    assert!(stats.error.is_some());
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["codex"]["/legacy"]["dailyTokens"]["2026-10-08"], 999);
    assert_eq!(saved["codexAccounts"].as_object().unwrap().len(), 1);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn account_tokens_survive_removal_of_all_local_sessions() {
    let snapshot = codex_account_usage::parse_snapshot(json!({
        "summary": {"lifetimeTokens": 1000},
        "dailyUsageBuckets": [{"startDate":"2026-11-02","tokens":200},{"startDate":"2026-11-08","tokens":50}]
    }), "2026-11-09T00:00:00Z".into()).unwrap();
    let mut before = local_stats(999999);
    let mut after = local_stats(0);
    apply_codex_account_snapshot(&mut before, Some(&snapshot), false, None);
    apply_codex_account_snapshot(&mut after, Some(&snapshot), false, None);
    for stats in [&before, &after] {
        assert_eq!(stats.totals.total_tokens, 1000);
        assert_eq!(stats.featured.period_tokens, 250);
        assert_eq!(stats.daily_series.last().unwrap().date, "2026-11-08");
        let usage = stats.account_usage.as_ref().unwrap();
        assert_eq!(usage.data_through.as_deref(), Some("2026-11-08"));
        assert_eq!(usage.windows[0].tokens, 50);
        assert_eq!(usage.windows[1].tokens, 250);
        assert_eq!(usage.windows[2].tokens, 250);
        assert_eq!(usage.windows[1].available_days, 2);
        assert!(usage.missing_dates.contains(&"2026-11-07".to_string()));
        assert!(!stats.featured.cost_available);
    }
    assert_eq!(before.account_usage.unwrap().local_total_tokens, 999999);
    assert_eq!(after.account_usage.unwrap().local_total_tokens, 0);
}

#[test]
#[ignore = "requires an installed, signed-in Codex CLI and network access"]
fn live_account_usage_read() {
    let home = codex_home(&default_settings());
    let snapshot = codex_account_usage::read_account_usage(&home, &Default::default()).unwrap();
    let mut stats = local_stats(0);
    stats.error = None;
    apply_codex_account_snapshot(&mut stats, Some(&snapshot), false, None);
    assert!(stats.account_usage.as_ref().unwrap().data_through.is_some());
    if let Ok(path) = env::var("DIAL_USAGE_TEST_OUTPUT") {
        fs::write(path, serde_json::to_vec_pretty(&stats).unwrap()).unwrap();
    }
}

#[test]
fn unavailable_account_data_never_falls_back_to_local_tokens() {
    let mut stats = local_stats(999999);
    apply_codex_account_snapshot(&mut stats, None, false, Some("offline".into()));
    assert_eq!(stats.totals.total_tokens, 0);
    assert_eq!(stats.featured.period_tokens, 0);
    assert!(stats.daily_series.is_empty());
    let usage = stats.account_usage.unwrap();
    assert!(usage.windows.is_empty());
    assert!(usage.data_through.is_none());
    assert_eq!(usage.local_total_tokens, 999999);
    assert_eq!(usage.error.as_deref(), Some("offline"));
}

#[test]
fn ambiguous_identity_fields_cannot_select_an_account_for_management() {
    let auth = temp_jsonl_path("auth.json");
    let home = auth.parent().unwrap();
    let tracker = LoginTracker::default();
    let token = |json: &str| {
        format!(
            "test.{}.test",
            general_purpose::URL_SAFE_NO_PAD.encode(json)
        )
    };
    let normal = token(r#"{"sub":"second"}"#);
    fake_login(home, "second");
    assert!(tracker.account_scope(home).is_some());
    for invalid in [
        format!(r#"{{"tokens":{{"account_id":"other","account_id":"workspace","id_token":"{normal}"}}}}"#),
        format!(r#"{{"tokens":null,"tokens":{{"account_id":"workspace","id_token":"{normal}"}}}}"#),
        json!({"tokens":{"account_id":"workspace","id_token":token(r#"{"sub":"first","sub":"second"}"#)}}).to_string(),
        json!({"tokens":{"account_id":"workspace","id_token":token(r#"{"sub":"second","https://api.openai.com/auth":{"chatgpt_account_id":"other","chatgpt_account_id":"workspace"}}"#)}}).to_string(),
        json!({"tokens":{"account_id":"workspace","id_token":format!("{normal}.extra")}}).to_string()
    ] {
        fs::write(&auth,invalid).unwrap();
        assert!(tracker.account_scope(home).is_none());
    }
    fs::remove_dir_all(home).unwrap();
}
