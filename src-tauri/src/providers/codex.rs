mod login;
use login::Login;
pub(crate) use login::LoginTracker;
pub(crate) mod quota;
use crate::codex_account_usage;
use crate::codex_history::{apply_codex_usage_history, capture_codex_session_history, store};
use crate::scan_cache::{ScanCacheStore, ScanDiagnostics, ScannedFile};
use crate::{
    build_stats_from_threads, finish_scan, home_dir, iso_from_ms, rate_limit_window_label,
    scan_request, DailyPoint, Pricing, RateLimitWindow, RateLimits, Settings, Stats,
    StatsScanResult, Thread, UsageEvent, CODEX_USD_PER_MILLION_TOKENS, MAX_CHART_DAYS,
    MIN_CHART_DAYS,
};
use chrono::{DateTime, Datelike, Duration, Local};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::env;
#[cfg(test)]
use std::fs;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

const ROLLOUT_PARSER: &str = "codex-rollout-v4";

fn source_label(value: Option<&str>) -> String {
    let Some(value) = value else {
        return "Unknown".to_string();
    };

    if let Ok(parsed) = serde_json::from_str::<Value>(value) {
        if parsed.get("subagent").is_some() {
            return "子任务".to_string();
        }
    }

    if value.eq_ignore_ascii_case("vscode") {
        "VS Code".to_string()
    } else if value.is_empty() {
        "Unknown".to_string()
    } else {
        value.to_string()
    }
}

pub(crate) fn codex_home(settings: &Settings) -> PathBuf {
    if !settings.codex_home.trim().is_empty() {
        return PathBuf::from(&settings.codex_home);
    }
    if let Ok(value) = env::var("CODEX_HOME") {
        if !value.trim().is_empty() {
            return PathBuf::from(value);
        }
    }
    home_dir().join(".codex")
}

fn first_existing(paths: &[PathBuf]) -> PathBuf {
    paths
        .iter()
        .find(|path| path.exists())
        .cloned()
        .unwrap_or_else(|| paths[0].clone())
}

fn codex_paths(settings: &Settings) -> (PathBuf, PathBuf, Value) {
    let home = codex_home(settings);
    let state_db = first_existing(&[
        home.join("state_5.sqlite"),
        home.join("sqlite").join("state_5.sqlite"),
    ]);
    let logs_db = first_existing(&[
        home.join("logs_2.sqlite"),
        home.join("sqlite").join("logs_2.sqlite"),
    ]);

    let paths = json!({
      "codexHome": home.to_string_lossy(),
      "stateDbPath": state_db.to_string_lossy(),
      "logsDbPath": logs_db.to_string_lossy(),
      "sessionIndexPath": home.join("session_index.jsonl").to_string_lossy()
    });

    (home, state_db, paths)
}

fn sqlite_nonnegative_u64(value: Option<i64>) -> u64 {
    value
        .and_then(|value| u64::try_from(value).ok())
        .unwrap_or(0)
}

fn read_codex_threads(db_path: &Path) -> Result<Vec<Thread>, String> {
    let connection = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| error.to_string())?;
    // Some databases only have second precision. Project just the metadata
    // Dial uses, without requiring preview text or a model_provider column.
    let (has_created_ms, has_updated_ms): (bool, bool) = connection
        .query_row(
            "SELECT count(*) FILTER (WHERE name='created_at_ms'),
                count(*) FILTER (WHERE name='updated_at_ms') FROM pragma_table_info('threads')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|error| error.to_string())?;
    let created_ms = if has_created_ms {
        "created_at_ms"
    } else {
        "NULL"
    };
    let updated_ms = if has_updated_ms {
        "updated_at_ms"
    } else {
        "NULL"
    };
    let query = format!(
        "SELECT id, title, source, model, cwd, archived, tokens_used, rollout_path,
                created_at, updated_at, {created_ms} AS created_ms, {updated_ms} AS updated_ms
         FROM threads"
    );
    let mut statement = connection
        .prepare(&query)
        .map_err(|error| error.to_string())?;

    let rows = statement
        .query_map([], |row| {
            let created_at_ms: Option<i64> = row.get("created_ms")?;
            let updated_at_ms: Option<i64> = row.get("updated_ms")?;
            let created_at: Option<i64> = row.get("created_at")?;
            let updated_at: Option<i64> = row.get("updated_at")?;
            let created =
                created_at_ms.unwrap_or_else(|| created_at.unwrap_or(0).saturating_mul(1000));
            let updated = updated_at_ms.unwrap_or_else(|| {
                updated_at.map_or(created, |seconds| seconds.saturating_mul(1000))
            });
            let source: Option<String> = row.get("source")?;

            Ok(Thread {
                id: row.get::<_, Option<String>>("id")?.unwrap_or_default(),
                title: row
                    .get::<_, Option<String>>("title")?
                    .unwrap_or_else(|| "Untitled".to_string()),
                source: source_label(source.as_deref()),
                model: row
                    .get::<_, Option<String>>("model")?
                    .unwrap_or_else(|| "Unknown".to_string()),
                cwd: row.get::<_, Option<String>>("cwd")?.unwrap_or_default(),
                archived: row.get::<_, Option<i64>>("archived")?.unwrap_or(0) == 1,
                tokens_used: sqlite_nonnegative_u64(row.get::<_, Option<i64>>("tokens_used")?),
                rollout_path: row
                    .get::<_, Option<String>>("rollout_path")?
                    .unwrap_or_default(),
                created_at_ms: created,
                updated_at_ms: updated,
                usage_events: Vec::new(),
            })
        })
        .map_err(|error| error.to_string())?;

    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())
}

fn normalize_rate_limit_window(id: &str, window: Option<&Value>) -> Option<RateLimitWindow> {
    let window = window?;
    let used_percent = window
        .get("used_percent")
        .and_then(Value::as_f64)
        .filter(|percent| percent.is_finite())?
        .clamp(0.0, 100.0);
    let window_minutes = window
        .get("window_minutes")
        .and_then(Value::as_u64)
        .filter(|minutes| *minutes > 0)?;
    let resets_at = window
        .get("resets_at")
        .and_then(Value::as_i64)
        .and_then(|seconds| seconds.checked_mul(1000))
        .and_then(iso_from_ms);

    Some(RateLimitWindow {
        id: id.to_string(),
        label: rate_limit_window_label(window_minutes),
        used_percent,
        remaining_percent: (100.0 - used_percent).max(0.0),
        window_minutes,
        resets_at,
    })
}

fn normalize_rate_limits(rate_limits: Option<&Value>, timestamp_ms: i64) -> Option<RateLimits> {
    let rate_limits = rate_limits?;
    let windows: Vec<_> = [
        normalize_rate_limit_window("primary", rate_limits.get("primary")),
        normalize_rate_limit_window("secondary", rate_limits.get("secondary")),
    ]
    .into_iter()
    .flatten()
    .collect();

    if windows.is_empty() {
        return None;
    }

    Some(RateLimits {
        updated_at: iso_from_ms(timestamp_ms),
        limit_id: rate_limits
            .get("limit_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        limit_name: rate_limits
            .get("limit_name")
            .and_then(Value::as_str)
            .map(str::to_string),
        plan_type: rate_limits
            .get("plan_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        reached_type: rate_limits
            .get("rate_limit_reached_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        windows,
    })
}

pub(crate) fn read_codex_usage_events(
    path: &Path,
    thread: &Thread,
) -> Result<Vec<UsageEvent>, String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    // Archived logs can contain multiple concatenated Zstandard frames.
    // Decode as one stream so cumulative token deltas span frame boundaries.
    let reader: Box<dyn Read> = if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zst"))
    {
        Box::new(zstd::Decoder::new(file).map_err(|error| error.to_string())?)
    } else {
        Box::new(file)
    };
    let mut events = Vec::new();
    let mut previous_total_usage: Option<u64> = None;
    for line in BufReader::new(reader).lines() {
        let line = line.map_err(|error| error.to_string())?;
        if !line.contains("\"token_count\"") {
            continue;
        }

        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if entry.get("type").and_then(Value::as_str) != Some("event_msg")
            || entry.pointer("/payload/type").and_then(Value::as_str) != Some("token_count")
        {
            continue;
        }

        let timestamp_ms = entry
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok())
            .map(|timestamp| timestamp.timestamp_millis());
        let Some(timestamp_ms) = timestamp_ms else {
            continue;
        };

        let last_total_tokens = entry
            .pointer("/payload/info/last_token_usage/total_tokens")
            .and_then(Value::as_u64);
        let cumulative_total_tokens = entry
            .pointer("/payload/info/total_token_usage/total_tokens")
            .and_then(Value::as_u64);
        let total_tokens = match cumulative_total_tokens {
            Some(cumulative) => {
                let delta = previous_total_usage
                    .map(|previous| cumulative.saturating_sub(previous))
                    .unwrap_or_else(|| last_total_tokens.unwrap_or(cumulative));
                previous_total_usage = Some(cumulative);
                delta
            }
            None => last_total_tokens.unwrap_or(0),
        };
        let rate_limits =
            normalize_rate_limits(entry.pointer("/payload/rate_limits"), timestamp_ms);
        if total_tokens == 0 && rate_limits.is_none() {
            continue;
        }

        events.push(UsageEvent {
            thread_id: thread.id.clone(),
            timestamp_ms,
            model: thread.model.clone(),
            total_tokens,
            plan_type: entry
                .pointer("/payload/rate_limits/plan_type")
                .and_then(Value::as_str)
                .map(str::to_string),
            rate_limits,
        });
    }
    Ok(events)
}

fn bind_codex_usage_events(
    scanned_files: Vec<ScannedFile<UsageEvent>>,
    rollout_threads: &HashMap<PathBuf, Vec<usize>>,
    threads: &mut [Thread],
) {
    fn assign(thread: &mut Thread, mut events: Vec<UsageEvent>) {
        // The cache can outlive the original owner of this rollout.
        for event in &mut events {
            event.thread_id.clone_from(&thread.id);
            event.model.clone_from(&thread.model);
        }
        thread.usage_events = events;
    }

    for file in scanned_files {
        let Some((&first, others)) = rollout_threads
            .get(&file.path)
            .and_then(|ids| ids.split_first())
        else {
            continue;
        };
        for &index in others {
            assign(&mut threads[index], file.values.clone());
        }
        assign(&mut threads[first], file.values);
    }
}

pub(crate) fn codex_pricing() -> Pricing {
    Pricing {
        label: "Codex local log estimate".to_string(),
        url: Some("https://developers.openai.com/codex/pricing".to_string()),
        checked_at: "2026-06-30".to_string(),
    }
}

pub(crate) fn apply_codex_account_snapshot(
    stats: &mut Stats,
    snapshot: Option<&codex_account_usage::Snapshot>,
    cached: bool,
    error: Option<String>,
) {
    let local_total_tokens = stats.totals.total_tokens;
    let local_days: HashMap<_, _> = stats
        .daily_series
        .iter()
        .map(|day| (day.date.clone(), day.threads))
        .collect();
    // No local token fallback: unavailable account activity must not look like verified zero usage.
    stats.daily_series.clear();
    stats.featured.today_tokens = 0;
    stats.featured.latest_token_usage = 0;
    stats.featured.period_tokens = 0;
    stats.featured.today_cost = 0.0;
    stats.featured.period_cost = 0.0;
    stats.featured.cost_available = false;
    stats.featured.cost_estimated_from_token_events = false;
    stats.pricing = None;
    stats.totals.total_tokens = 0;
    let mut usage = codex_account_usage::AccountUsage {
        data_through: None,
        fetched_at: snapshot.map(|s| s.fetched_at.clone()),
        cached,
        error,
        windows: Vec::new(),
        missing_dates: Vec::new(),
        local_total_tokens,
        local_history_hidden: false,
        identity_available: false,
        live_only: false,
    };
    if let Some(snapshot) = snapshot {
        usage.windows = [1, 7, 30]
            .into_iter()
            .filter_map(|days| codex_account_usage::window(snapshot, days))
            .collect();
        if let Some(end) = snapshot
            .daily_tokens
            .last_key_value()
            .and_then(|(date, _)| chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok())
        {
            usage.data_through = Some(end.to_string());
            // Include missing calendar dates explicitly; the renderer labels these as unknown.
            for offset in (0..stats.settings.chart_days.max(30)).rev() {
                let date = end - Duration::days(i64::from(offset));
                let key = date.to_string();
                let tokens = snapshot.daily_tokens.get(&key).copied();
                if tokens.is_none() {
                    usage.missing_dates.push(key.clone());
                }
                if offset < stats.settings.chart_days {
                    stats.daily_series.push(DailyPoint {
                        date: key.clone(),
                        label: format!("{}/{}", date.month(), date.day()),
                        threads: local_days.get(&key).copied().unwrap_or(0),
                        tokens: tokens.unwrap_or(0),
                        cost: 0.0,
                    });
                }
            }
        }
        stats.featured.today_tokens = snapshot
            .daily_tokens
            .get(&Local::now().format("%Y-%m-%d").to_string())
            .copied()
            .unwrap_or(0);
        stats.featured.latest_token_usage = usage
            .windows
            .first()
            .map(|window| window.tokens)
            .unwrap_or(0);
        stats.featured.period_tokens = stats.daily_series.iter().map(|day| day.tokens).sum();
        stats.totals.total_tokens = snapshot
            .lifetime_tokens
            .unwrap_or_else(|| snapshot.daily_tokens.values().sum());
    }
    stats.account_usage = Some(usage);
}

pub(crate) type AccountReader =
    fn(&Path, &std::sync::atomic::AtomicBool) -> Result<codex_account_usage::Snapshot, String>;

pub(crate) fn read_codex_stats(
    settings: &Settings,
    scan_cache: &ScanCacheStore,
    force: bool,
    history_path: &Path,
    logins: &LoginTracker,
    read_account: Option<AccountReader>,
) -> Result<StatsScanResult, String> {
    let started_at = Instant::now();
    let (home, state_db, mut paths) = codex_paths(settings);
    // Another instance may change the configured root faster than the
    // background check runs. Check before the RPC and at every commit guard.
    let settings_path = history_path.with_file_name("settings.json");
    let validate_scope = || {
        scan_cache.check_cancelled()?;
        let latest = crate::settings::read_current(&settings_path)
            .map_err(|_| "Cannot verify Codex settings.".to_string())?;
        if latest.is_some_and(|saved| {
            saved.codex_home != settings.codex_home
                || !saved.enabled_providers.iter().any(|id| id == "codex")
                || (saved.active_provider == "codex") != (settings.active_provider == "codex")
        }) {
            return Err("Codex settings changed during refresh. Refresh again.".to_string());
        }
        Ok(())
    };
    validate_scope()?;
    let login = logins.observe(&home);
    logins.remember(&home, history_path);
    let (ticket, collection) = store::Ticket::for_scan(history_path, &home)?;
    let response = read_account.map(|read| {
        if collection == store::Collection::Paused {
            Err("accountPaused".into())
        } else {
            read(&home, &scan_cache.cancelled)
        }
    });
    scan_cache.check_cancelled()?;

    let after_query = read_account.map(|_| logins.observe(&home));
    let chart_days = settings.chart_days.clamp(MIN_CHART_DAYS, MAX_CHART_DAYS);
    let (threads, diagnostics, local_error) =
        match read_codex_local_threads(&home, &state_db, scan_cache, force) {
            Ok((threads, diagnostics)) => (threads, diagnostics, None),
            Err(error) if read_account.is_none() => {
                logins.remember(&home, history_path);
                return Err(error);
            }
            // Missing or unreadable local data must not block account usage.
            Err(_) => (
                Vec::new(),
                ScanDiagnostics::empty("codex", force),
                Some("codexLocalUnavailable".to_string()),
            ),
        };
    // No account RPC or rollout scan while another instance is waiting.
    scan_cache.check_cancelled()?;
    let lock = crate::persistence::lock_file(history_path);
    scan_cache.check_cancelled()?;
    let now = Local::now();
    ticket.check(history_path)?;
    let loaded = store::read(history_path);
    let can_save = loaded.is_ok();
    let (mut manifest, mut history) = loaded.unwrap_or_default();
    let current = logins.observe(&home);
    let switched = login != current || after_query.is_some_and(|observed| observed != login);
    let access = manifest.access(&home, current.login.key());
    if can_save && access.collection != collection {
        return Err(store::CHANGED.into());
    }
    let other_login = access.permanent || history.has_other_login(&home, current.login.key());
    paths["usageHistoryPath"] = Value::String(
        manifest
            .selected_path(history_path)
            .to_string_lossy()
            .into_owned(),
    );
    if !access.permanent
        && (access.foreign
            || current
                .login
                .key()
                .is_some_and(|key| history.confirmed_conflict(&home, key)))
    {
        logins.note_conflict(&home);
    }
    let evidence = !access.permanent && logins.needs_evidence(&home);
    let hide_local =
        access.hidden || switched || !can_save || logins.hide_local(&home, &current) || other_login;

    // The DB, live logs and retained history are all directory-scoped. On
    // conflict keep the original aggregates untouched and expose none via IPC.
    let mut changed = false;
    let mut stats = if hide_local {
        let mut stats = crate::empty_stats("Codex", "CD", chart_days, String::new(), paths);
        stats.account = current.login.account();
        stats
    } else {
        changed |=
            capture_codex_session_history(&mut history, &home, &threads, now.timestamp_millis());
        let mut stats = build_stats_from_threads(
            threads,
            now,
            chart_days,
            current.login.account(),
            Some(codex_pricing()),
            Some(CODEX_USD_PER_MILLION_TOKENS),
            true,
            paths,
        );
        changed |= apply_codex_usage_history(
            &mut history,
            &home,
            &mut stats,
            CODEX_USD_PER_MILLION_TOKENS,
            now.timestamp_millis(),
        );
        stats
    };
    stats.error = local_error;
    if let Some(response) = response {
        let (safe_key, response) = if switched {
            (
                None,
                Err("Codex account changed during refresh. Refresh again.".to_string()),
            )
        } else if current.login == Login::Invalid {
            (None, Err("Could not identify the Codex account.".into()))
        } else {
            (current.login.key(), response)
        };
        // None disables both offline fallback and insertion, even when
        // unrelated local aggregates need to be saved by this same scan.
        let cache_key = safe_key.filter(|_| collection == store::Collection::Normal);
        let received = response.is_ok() && cache_key.is_some();
        let (snapshot, cached, error) =
            codex_account_usage::resolve_snapshot(&mut history.codex_accounts, cache_key, response);
        changed |= received && !cached;
        apply_codex_account_snapshot(&mut stats, snapshot.as_ref(), cached, error);
        if let Some(usage) = &mut stats.account_usage {
            usage.local_history_hidden = hide_local;
            usage.identity_available = safe_key.is_some();
            usage.live_only = collection == store::Collection::LiveOnly;
        }
    }
    let validate = || {
        validate_scope()?;
        if logins.observe(&home) != current {
            return Err("Codex account changed during refresh. Refresh again.".into());
        }
        Ok(())
    };
    validate()?;
    ticket.check(history_path)?;
    if !can_save {
        stats.error = Some("historyReadFailed".into());
    } else if changed || evidence {
        let result = if lock.is_ok() {
            store::commit(
                history_path,
                &ticket,
                &mut manifest,
                evidence.then_some(home.as_path()),
                changed.then_some(&history),
                validate,
            )
        } else {
            Err("historyWriteFailed".into())
        };
        if let Err(error) = result {
            if error == store::CHANGED {
                return Err(error);
            }
            stats.error = Some("historyWriteFailed".into());
        }
    }
    if lock.is_err() {
        ticket.check(history_path)?;
    }
    let stamp = store::Stamp::read(history_path);
    drop(lock);
    validate()?;
    stamp.check(history_path)?;
    logins.published(
        &home,
        &current,
        read_account.map(|_| history.account_days(current.login.key())),
        stamp,
        access.generation,
        other_login,
    );
    Ok(finish_scan("codex", started_at, stats, diagnostics))
}

fn read_codex_local_threads(
    home: &Path,
    state_db: &Path,
    scan_cache: &ScanCacheStore,
    force: bool,
) -> Result<(Vec<Thread>, ScanDiagnostics), String> {
    if !state_db.try_exists().map_err(|error| error.to_string())? {
        return Ok((Vec::new(), ScanDiagnostics::empty("codex", force)));
    }
    let mut threads = read_codex_threads(state_db)?;
    let request = scan_request(
        "codex",
        ROLLOUT_PARSER,
        &[home.to_path_buf()],
        Vec::new(),
        force,
    );
    let diagnostics = scan_codex_rollouts(&mut threads, scan_cache, request);
    Ok((threads, diagnostics))
}

fn scan_codex_rollouts(
    threads: &mut [Thread],
    scan_cache: &ScanCacheStore,
    mut request: crate::scan_cache::ScanRequest,
) -> ScanDiagnostics {
    // ScanCacheStore emits a single original spelling for each normalized path.
    // Preserve every owner of that file, including paths with different spellings.
    let mut groups = HashMap::<String, Vec<usize>>::new();
    for (index, thread) in threads.iter().enumerate() {
        if !thread.rollout_path.is_empty() {
            let key = crate::scan_cache::normalize_existing_path(Path::new(&thread.rollout_path));
            groups.entry(key).or_default().push(index);
        }
    }
    let rollout_threads: HashMap<_, _> = groups
        .into_values()
        .map(|indices| {
            let path = PathBuf::from(&threads[indices[0]].rollout_path);
            (path, indices)
        })
        .collect();
    // Codex can retain an index row after removing its log. Exclude only
    // absent leaf files, never inaccessible directories or broken symlinks.
    // A file lost after enumeration still fails the normal stability checks.
    request.files = rollout_threads
        .keys()
        .filter(|path| {
            !(path
                .symlink_metadata()
                .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
                && path.parent().is_some_and(Path::is_dir))
        })
        .cloned()
        .collect();
    let missing_files = rollout_threads.len() - request.files.len();
    let outcome = scan_cache.scan(request, |path| {
        let first = rollout_threads
            .get(path)
            .and_then(|indices| indices.first())
            .ok_or_else(|| "Codex rollout no longer belongs to a known thread".to_string())?;
        read_codex_usage_events(path, &threads[*first])
    });
    bind_codex_usage_events(outcome.files, &rollout_threads, threads);
    ScanDiagnostics {
        missing_files,
        ..outcome.diagnostics
    }
}

#[cfg(test)]
mod account_usage_tests;
#[cfg(test)]
mod tests;
