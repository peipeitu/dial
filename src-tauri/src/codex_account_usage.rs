//! Account token activity from the official Codex app-server, independent of session files.
#[cfg(any(test, not(feature = "desktop-e2e")))]
use std::env;
#[cfg(not(feature = "desktop-e2e"))]
use std::path::PathBuf;
use std::{
    collections::{BTreeMap, HashMap},
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    pub fetched_at: String,
    pub lifetime_tokens: Option<u64>,
    #[serde(deserialize_with = "crate::codex_history::account_days")]
    pub daily_tokens: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    pub days: u32,
    pub start_date: String,
    pub end_date: String,
    pub tokens: u64,
    pub available_days: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountUsage {
    pub data_through: Option<String>,
    pub fetched_at: Option<String>,
    pub cached: bool,
    pub error: Option<String>,
    pub windows: Vec<UsageWindow>,
    pub missing_dates: Vec<String>,
    // Model/workspace details still describe local sessions, not the account total.
    pub local_total_tokens: u64,
    pub local_history_hidden: bool,
    pub identity_available: bool,
    pub live_only: bool,
}

pub fn window(snapshot: &Snapshot, days: u32) -> Option<UsageWindow> {
    let end =
        NaiveDate::parse_from_str(snapshot.daily_tokens.last_key_value()?.0, "%Y-%m-%d").ok()?;
    let start = end.checked_sub_signed(chrono::Duration::days(i64::from(days.checked_sub(1)?)))?;
    let start_date = start.to_string();
    let end_date = end.to_string();
    let rows = snapshot
        .daily_tokens
        .range(start_date.clone()..=end_date.clone());
    let (tokens, available_days) = rows.fold((0_u64, 0), |(total, count), (_, tokens)| {
        (total.saturating_add(*tokens), count + 1)
    });
    Some(UsageWindow {
        days,
        start_date,
        end_date,
        tokens,
        available_days,
    })
}

// Apply the same date and arithmetic invariants to disk and service data.
pub(crate) fn valid_days(days: &BTreeMap<String, u64>) -> bool {
    !days.is_empty()
        && days
            .iter()
            .try_fold(0_u64, |sum, (key, tokens)| {
                let date = NaiveDate::parse_from_str(key, "%Y-%m-%d").ok()?;
                if key.len() != 10 || date.to_string() != *key || key.starts_with("0000") {
                    return None;
                }
                sum.checked_add(*tokens)
            })
            .is_some()
}

pub fn parse_snapshot(value: Value, fetched_at: String) -> Result<Snapshot, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Bucket {
        start_date: String,
        tokens: u64,
    }
    let buckets: Vec<Bucket> = serde_json::from_value(
        value
            .get("dailyUsageBuckets")
            .cloned()
            .unwrap_or(Value::Null),
    )
    .map_err(|_| "Codex did not return valid daily token activity.".to_string())?;
    if buckets.is_empty() {
        return Err("Codex has not returned daily token activity yet.".to_string());
    }
    let mut daily_tokens = BTreeMap::new();
    for bucket in buckets {
        if daily_tokens
            .insert(bucket.start_date, bucket.tokens)
            .is_some()
        {
            return Err("Codex returned duplicate activity dates.".to_string());
        }
    }
    if !valid_days(&daily_tokens) {
        return Err("Codex returned invalid daily token activity.".to_string());
    }
    Ok(Snapshot {
        fetched_at,
        lifetime_tokens: value
            .pointer("/summary/lifetimeTokens")
            .and_then(Value::as_u64),
        daily_tokens,
    })
}

#[cfg(not(feature = "desktop-e2e"))]
fn cli_candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(target_os = "macos")]
    for root in [
        PathBuf::from("/Applications"),
        crate::home_dir().join("Applications"),
    ] {
        paths.push(
            root.join("ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex"),
        );
        paths.push(root.join("ChatGPT.app/Contents/Resources/codex-cli/bin/codex"));
        paths.push(root.join("Codex.app/Contents/Resources/codex"));
    }
    let name = if cfg!(windows) { "codex.exe" } else { "codex" };
    if let Some(path) = env::var_os("PATH") {
        paths.extend(env::split_paths(&path).map(|dir| dir.join(name)));
    }
    for dir in [
        crate::home_dir().join(".local/bin"),
        crate::home_dir().join(".cargo/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ] {
        paths.push(dir.join(name));
    }
    paths
}

pub fn read_account_usage(home: &Path, cancelled: &AtomicBool) -> Result<Snapshot, String> {
    #[cfg(feature = "desktop-e2e")]
    let cli = crate::desktop_e2e::mock_cli(home)?;
    #[cfg(not(feature = "desktop-e2e"))]
    let cli = cli_candidates().into_iter().find(|path| path.is_file())
        .ok_or_else(|| "Codex CLI not found. Install a version supporting account/usage/read and sign in with ChatGPT.".to_string())?;
    read_from_cli(&cli, home, REQUEST_TIMEOUT, cancelled)
}

fn read_from_cli(
    cli: &Path,
    home: &Path,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<Snapshot, String> {
    let check_cancelled = || {
        if cancelled.load(Ordering::Relaxed) {
            return Err("Codex usage query cancelled.".to_owned());
        }
        Ok(())
    };
    check_cancelled()?;
    let mut command = Command::new(cli);
    command
        .arg("app-server")
        .env("CODEX_HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .spawn()
        .map_err(|_| "Could not start Codex app-server.".to_string())?;
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::sync_channel(8);
    // A helper may inherit the pipe and outlive app-server. Never block the scan
    // waiting for EOF. Dropping rx also releases a reader blocked in send.
    std::thread::spawn(move || {
        // Bound both malformed lines and total output. Never log protocol payloads or credentials.
        for line in BufReader::new(stdout.take(MAX_RESPONSE_BYTES)).lines() {
            let message = line
                .map_err(|_| ())
                .and_then(|line| serde_json::from_str::<Value>(&line).map_err(|_| ()));
            if tx.send(message).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + timeout;
    let result = (|| {
        let stdin = child.stdin.as_mut().expect("piped stdin");
        let mut send = |message: Value| -> Result<(), String> {
            check_cancelled()?;
            writeln!(stdin, "{message}")
                .and_then(|_| stdin.flush())
                .map_err(|_| "Codex app-server connection closed.".to_string())
        };
        let receive = |id: u64| -> Result<Value, String> {
            loop {
                check_cancelled()?;
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err("Codex usage query timed out.".to_string());
                }
                let message = match rx.recv_timeout(remaining.min(Duration::from_millis(100))) {
                    Ok(message) => message
                        .map_err(|_| "Codex returned an invalid usage response.".to_string())?,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err("Codex app-server connection closed.".into())
                    }
                };
                if message.get("id").and_then(Value::as_u64) != Some(id) {
                    continue;
                }
                if message.get("error").is_some() {
                    return Err("Codex account/usage/read failed. Check your ChatGPT sign-in and Codex CLI version.".to_string());
                }
                return message
                    .get("result")
                    .cloned()
                    .ok_or_else(|| "Codex returned an invalid usage response.".to_string());
            }
        };
        send(
            json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "dial", "version": env!("CARGO_PKG_VERSION")}}}),
        )?;
        receive(1)?;
        send(json!({"method": "initialized", "params": {}}))?;
        send(json!({"id": 2, "method": "account/usage/read", "params": {}}))?;
        parse_snapshot(receive(2)?, crate::iso_now())
    })();
    drop(child.stdin.take());
    // EOF lets app-server release its own helpers before a forced shutdown is needed.
    let shutdown_deadline = Instant::now() + Duration::from_millis(500);
    while !cancelled.load(Ordering::Relaxed)
        && matches!(child.try_wait(), Ok(None))
        && Instant::now() < shutdown_deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
    drop(rx);
    result
}

/// Replace a successful snapshot wholesale so downward service corrections are respected.
/// Cache keys are account-specific; local token history is never merged into this cache.
pub fn resolve_snapshot(
    cache: &mut HashMap<String, Snapshot>,
    key: Option<&str>,
    result: Result<Snapshot, String>,
) -> (Option<Snapshot>, bool, Option<String>) {
    let previous = key.and_then(|key| cache.get(key)).and_then(|snapshot| {
        let fetched = chrono::DateTime::parse_from_rfc3339(&snapshot.fetched_at).ok()?;
        valid_days(&snapshot.daily_tokens).then_some((snapshot, fetched))
    });
    match result {
        Ok(snapshot) => {
            // An earlier response can finish scanning later in a different instance.
            // A clock skewed into the future must not prevent recovery.
            if let (Some((saved, time)), Ok(received)) = (
                previous,
                chrono::DateTime::parse_from_rfc3339(&snapshot.fetched_at),
            ) {
                if time > received && time <= chrono::Utc::now() {
                    return (Some(saved.clone()), true, None);
                }
            }
            if let Some(key) = key {
                cache.insert(key.to_string(), snapshot.clone());
            }
            (Some(snapshot), false, None)
        }
        Err(error) => (
            previous.map(|(snapshot, _)| snapshot.clone()),
            previous.is_some(),
            Some(error),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(values: &[(&str, u64)]) -> Snapshot {
        Snapshot {
            fetched_at: "2026-11-09T00:00:00Z".into(),
            lifetime_tokens: None,
            daily_tokens: values
                .iter()
                .map(|(date, tokens)| (date.to_string(), *tokens))
                .collect(),
        }
    }

    #[test]
    fn windows_use_calendar_dates_ending_at_latest_server_day() {
        let data = snapshot(&[
            ("2026-10-09", 1000),
            ("2026-10-10", 100),
            ("2026-11-01", 10),
            ("2026-11-02", 20),
            ("2026-11-08", 5),
        ]);
        assert_eq!(window(&data, 1).unwrap().tokens, 5);
        let week = window(&data, 7).unwrap();
        assert_eq!(week.start_date, "2026-11-02");
        assert_eq!(week.tokens, 25);
        assert_eq!(week.available_days, 2);
        let month = window(&data, 30).unwrap();
        assert_eq!(month.start_date, "2026-10-10");
        assert_eq!(month.tokens, 135);
        assert_eq!(window(&data, 0).map(|w| w.tokens), None);
    }

    #[test]
    fn missing_null_and_duplicate_buckets_are_not_zero_usage() {
        for value in [
            json!({}),
            json!({"dailyUsageBuckets": null}),
            json!({"dailyUsageBuckets": []}),
            json!({"dailyUsageBuckets": [{"startDate":"2026-02-30","tokens":1}]}),
            json!({"dailyUsageBuckets": [{"startDate":"2026-11-01","tokens":-1}]}),
            json!({"dailyUsageBuckets": [{"startDate":"2026-11-01","tokens":1},{"startDate":"2026-11-01","tokens":2}]}),
        ] {
            assert!(parse_snapshot(value, "now".into()).is_err());
        }
        let zero = parse_snapshot(
            json!({"dailyUsageBuckets":[{"startDate":"2026-11-08","tokens":0}]}),
            "now".into(),
        )
        .unwrap();
        assert_eq!(window(&zero, 1).unwrap().available_days, 1);
        assert_eq!(window(&zero, 1).unwrap().tokens, 0);
    }

    #[test]
    fn malformed_offline_snapshots_are_not_presented_as_cached_usage() {
        for rows in [
            vec![],
            vec![("2026-02-30", 10), ("2026-03-01", 1)],
            vec![("2026-11-01", u64::MAX), ("2026-11-02", 1)],
        ] {
            let mut cache = HashMap::from([("a".into(), snapshot(&rows))]);
            let (data, cached, _) = resolve_snapshot(&mut cache, Some("a"), Err("offline".into()));
            assert!(data.is_none());
            assert!(!cached);
        }
    }

    #[test]
    fn delayed_scan_does_not_replace_a_newer_account_correction() {
        let mut newer = snapshot(&[("2026-11-08", 60)]);
        newer.fetched_at = "2024-01-01T10:00:01Z".into();
        let mut older = snapshot(&[("2026-11-08", 100)]);
        older.fetched_at = "2024-01-01T10:00:00Z".into();
        let mut cache = HashMap::from([("a".into(), newer)]);
        let (data, cached, _) = resolve_snapshot(&mut cache, Some("a"), Ok(older));
        assert_eq!(cache["a"].daily_tokens["2026-11-08"], 60);
        assert!(cached);
        assert_eq!(window(&data.unwrap(), 1).unwrap().tokens, 60);
    }

    #[test]
    fn cache_preserves_failures_but_accepts_downward_corrections_and_isolates_accounts() {
        let mut cache = HashMap::new();
        resolve_snapshot(
            &mut cache,
            Some("account-a"),
            Ok(snapshot(&[("2026-11-08", 100)])),
        );
        let (data, cached, _) =
            resolve_snapshot(&mut cache, Some("account-a"), Err("offline".into()));
        assert!(cached);
        assert_eq!(window(&data.unwrap(), 1).unwrap().tokens, 100);
        resolve_snapshot(
            &mut cache,
            Some("account-a"),
            Ok(snapshot(&[("2026-11-08", 60)])),
        );
        assert_eq!(cache["account-a"].daily_tokens["2026-11-08"], 60);
        assert!(
            resolve_snapshot(&mut cache, Some("account-b"), Err("offline".into()))
                .0
                .is_none()
        );
        let (data, cached, _) = resolve_snapshot(&mut cache, None, Err("signed out".into()));
        assert!(data.is_none());
        assert!(!cached);
    }

    fn native_fixture() -> (std::path::PathBuf, std::path::PathBuf) {
        use std::fs;

        // Exercise the same native fixture as the desktop scenario, including
        // Windows CREATE_NO_WINDOW, without relying on shell associations.
        let home = crate::tests::temp_jsonl_path("模拟 账号");
        fs::create_dir(&home).unwrap();
        let cli = home.join(format!("mock codex{}", env::consts::EXE_SUFFIX));
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/desktop/mock_cli.rs");
        let compiler = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let compiled = Command::new(compiler)
            .arg("--edition=2021")
            .arg(source)
            .arg("-o")
            .arg(&cli)
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );

        (home, cli)
    }

    #[test]
    fn native_app_server_handles_unicode_paths_crlf_errors_and_cancellation() {
        use std::fs;
        let (home, cli) = native_fixture();
        let mode = home.join("mode.txt");
        let calls = home.join("calls.txt");
        let run = |name, timeout| {
            fs::write(&mode, name).unwrap();
            read_from_cli(&cli, &home, timeout, &AtomicBool::new(false))
        };
        let timeout = Duration::from_secs(5);
        let alpha = run("alpha", timeout).unwrap();
        assert_eq!(alpha.daily_tokens["2026-11-08"], 1234);
        assert_eq!(alpha.lifetime_tokens, Some(12345));
        for (name, reason) in [
            ("init-error", "sign-in"),
            ("offline", "sign-in"),
            ("malformed", "invalid"),
        ] {
            let message = run(name, timeout).unwrap_err();
            assert!(message.contains(reason));
            assert!(!message.contains("private-"));
        }
        assert_eq!(
            fs::read_to_string(&calls).unwrap(),
            "alpha\noffline\nmalformed\n"
        );
        let error = run("stall", Duration::from_millis(100)).unwrap_err();
        assert!(error.contains("timed out"));
        fs::remove_file(&calls).unwrap();
        let cancelled = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let handle =
                scope.spawn(|| read_from_cli(&cli, &home, Duration::from_secs(10), &cancelled));
            let started = Instant::now();
            while !calls.exists() {
                assert!(started.elapsed() < timeout);
                std::thread::sleep(Duration::from_millis(5));
            }
            let stop = Instant::now();
            cancelled.store(true, Ordering::Relaxed);
            assert!(handle.join().unwrap().unwrap_err().contains("cancelled"));
            assert!(stop.elapsed() < Duration::from_secs(2));
        });
        fs::remove_dir_all(home.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn inherited_stdout_does_not_block_the_rpc_deadline() {
        let (home, cli) = native_fixture();
        std::fs::write(home.join("mode.txt"), "helper").unwrap();
        let started = Instant::now();
        let error = read_from_cli(
            &cli,
            &home,
            Duration::from_millis(500),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(home.join("inherited").is_file());
        assert!(error.contains("timed out"));
        assert!(started.elapsed() < Duration::from_millis(1500));
        std::fs::remove_dir_all(home.parent().unwrap()).unwrap();
    }

    #[test]
    fn cancelling_a_pending_query_does_not_wait_for_the_rpc_deadline() {
        let (home, cli) = native_fixture();
        let dir = home.as_path();
        std::fs::write(dir.join("mode.txt"), "init-stall").unwrap();
        let cancelled = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let handle =
                scope.spawn(|| read_from_cli(&cli, dir, Duration::from_secs(5), &cancelled));
            let started = Instant::now();
            while !dir.join("ready").exists() {
                assert!(started.elapsed() < Duration::from_secs(3));
                std::thread::sleep(Duration::from_millis(5));
            }
            let stop = Instant::now();
            cancelled.store(true, Ordering::Relaxed);
            assert!(handle.join().unwrap().unwrap_err().contains("cancelled"));
            assert!(stop.elapsed() < Duration::from_secs(1));
        });
        std::fs::remove_dir_all(home.parent().unwrap()).unwrap();
    }
}
