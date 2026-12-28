//! Measure provider refresh and actual synced JSON lengths, including both
//! checkpoint writes. No real CLI, user settings, or live rollover logs.
use super::*;
use crate::{
    codex_account_usage::Snapshot,
    codex_history::HistoricalSession,
    persistence::JSON_SYNCS,
    providers::codex::{read_codex_stats, AccountReader, LoginTracker},
    scan_cache::ScanCacheStore,
    settings::default_settings,
    tests::temp_jsonl_path,
};
use base64::{engine::general_purpose, Engine};
use chrono::NaiveDate;
use std::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Instant,
};

const DAYS: usize = 1825;
const HOMES: usize = 4;
const RUNS: usize = 9;
static NEXT: AtomicUsize = AtomicUsize::new(0);

fn snapshot(index: usize) -> Snapshot {
    let start = NaiveDate::from_ymd_opt(2020, 1, 1).unwrap();
    let mut daily_tokens = (0..DAYS)
        .map(|i| {
            (
                (start + chrono::Duration::days(i as i64)).to_string(),
                80000,
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    *daily_tokens.last_entry().unwrap().get_mut() += index as u64;
    Snapshot {
        fetched_at: format!("2025-01-01T00:00:{index:02}Z"),
        lifetime_tokens: Some(daily_tokens.values().sum()),
        daily_tokens,
    }
}

fn online(_: &Path, _: &AtomicBool) -> Result<Snapshot, String> {
    Ok(snapshot(NEXT.fetch_add(1, Ordering::Relaxed) + 1))
}

fn seed(home: &Path, homes: usize, sessions_per_day: u64) -> UsageHistory {
    let claims = general_purpose::URL_SAFE_NO_PAD.encode(r#"{"sub":"demo"}"#);
    let auth = serde_json::json!({"tokens":{"account_id":"fixture","id_token":format!("sample.{claims}.sample")}});
    fs::write(home.join("auth.json"), auth.to_string()).unwrap();
    let mut history = UsageHistory::default();
    for i in 0..homes {
        let dir = if i == 0 {
            home.to_owned()
        } else {
            home.join(format!("peer-{i}"))
        };
        let key = dir.to_str().unwrap();
        let local = history.codex.entry(key.into()).or_default();
        let usage = snapshot(0);
        for (day, tokens) in &usage.daily_tokens {
            local.daily_tokens.insert(day.clone(), *tokens);
            for j in 0..sessions_per_day {
                local.sessions.insert(
                    format!("synthetic-session-{day}-{j}"),
                    HistoricalSession {
                        created_date: day.clone(),
                        model: "fixture-model".into(),
                        source: "cli".into(),
                        workspace: format!("project-{j}"),
                        tokens_used: tokens / sessions_per_day,
                    },
                );
            }
        }
        history
            .codex_accounts
            .insert(format!("{key}::fixture::demo"), usage);
    }
    history
}

fn measure(label: &str, runs: usize, syncs: u64, mut run: impl FnMut()) {
    let mut elapsed = Vec::new();
    let mut bytes = 0;
    for _ in 0..runs {
        JSON_SYNCS.set((0, 0));
        let start = Instant::now();
        run();
        elapsed.push(start.elapsed().as_micros());
        let (count, written) = JSON_SYNCS.get();
        assert_eq!(count, syncs, "{label}");
        bytes += written;
    }
    elapsed.sort();
    println!(
        "{label} n={runs} median_us={} max_us={} syncs/run={syncs} json_bytes/run={}",
        elapsed[runs / 2],
        elapsed[runs - 1],
        bytes / runs as u64
    );
}

#[test]
#[ignore = "synthetic long-term history I/O benchmark"]
fn refresh_and_restore() {
    for mode in ["legacy", "v2", "v2-frozen-pretty"] {
        run_case(mode);
    }
}

fn run_case(mode: &str) {
    NEXT.store(0, Ordering::Relaxed);
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_str().unwrap().to_owned();
    let logins = LoginTracker::default();
    let cache = ScanCacheStore::default();
    let mut expected = seed(home, HOMES, 4);
    write_json_file(&path, &expected).unwrap();
    println!(
        "homes={HOMES} days/home={DAYS} sessions={} legacy_pretty_bytes={}",
        HOMES * DAYS * 4,
        fs::metadata(&path).unwrap().len()
    );
    let scan = |reader: AccountReader| {
        let stats = read_codex_stats(&settings, &cache, false, &path, &logins, Some(reader))
            .unwrap()
            .stats;
        let usage = stats.account_usage.unwrap();
        assert!(
            usage.identity_available && !usage.windows.is_empty() && !usage.local_history_hidden
        );
        usage.cached
    };
    if mode == "v2" {
        // This case updates the legacy file once before migrating. The
        // frozen-pretty case migrates the original directly, as on upgrade.
        assert!(!scan(online));
    }
    if mode != "legacy" {
        let revision = preview(&path, home).unwrap().1.revision;
        switch(&path, home, "v2", &revision, || Ok(())).unwrap();
    }
    let frozen = (mode != "legacy").then(|| digest(&fs::read(&path).unwrap()));
    assert!(!scan(online)); // Warm up parsing, publication and filesystem cache.
    let selected = read(&path).unwrap().0.selected_path(&path);
    println!(
        "{mode} body_bytes={}",
        fs::metadata(&selected).unwrap().len()
    );
    measure("online", RUNS, 4, || assert!(!scan(online)));
    measure("offline", RUNS, 0, || {
        assert!(scan(|_, _| Err("offline".into())))
    });
    let key = format!("{}::fixture::demo", settings.codex_home);
    let request = account::Request {
        path: &path,
        home,
        key: &key,
        action: account::Action::Retention,
    };
    measure("retention", RUNS, 0, || {
        let plan = request
            .preview(NaiveDate::from_ymd_opt(2025, 1, 1).unwrap())
            .unwrap();
        assert!(plan.revision.is_empty());
    });
    let primary = state_path(&path);
    let original = fs::read(&primary).unwrap();
    fs::remove_file(&primary).unwrap();
    measure("diagnose", RUNS, 0, || {
        assert!(recovery::diagnose(&path).can_recover)
    });
    let revision = recovery::diagnose(&path).revision;
    measure("recover", 1, 1, || {
        recovery::recover(&path, &revision, || Ok(())).unwrap()
    });
    assert_eq!(fs::read(&primary).unwrap(), original);
    expected
        .codex_accounts
        .insert(key, snapshot(NEXT.load(Ordering::Relaxed)));
    assert!(read(&path).unwrap().1 == expected);
    if let Some(frozen) = frozen {
        assert_eq!(digest(&fs::read(&path).unwrap()), frozen);
    }
    fs::remove_dir_all(home).unwrap();
}

mod incremental;
