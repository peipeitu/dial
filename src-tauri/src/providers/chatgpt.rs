use super::messages::{read_chat_file, read_chat_record, scan_chats, ChatRecord};
use super::storage::{format_plan_label, is_display_identifier, parse_json_value, Label, Profile};
use crate::scan_cache::{ScanCacheStore, ScanDiagnostics};
use crate::{
    build_stats_from_threads, empty_stats, finish_scan, home_dir, initials_from_name, iso_now,
    plan_monthly_usd, rate_limit_window_label, Account, ActivitySummary, ActivityWindow, Pricing,
    Settings, StatsScanResult, Thread, UsageEvent, MAX_CHART_DAYS, MIN_CHART_DAYS,
};
use chrono::{DateTime, Local};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use walkdir::WalkDir;

const CHATGPT_SQLITE_ROW_SCAN_LIMIT: usize = 2_000;

fn chatgpt_default_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    #[cfg(target_os = "macos")]
    {
        let app_support = home_dir().join("Library").join("Application Support");
        candidates.push(app_support.join("com.openai.chat"));
        candidates.push(app_support.join("ChatGPT"));
        candidates.push(home_dir().join("Downloads").join("chatgpt-export"));
    }

    #[cfg(target_os = "windows")]
    {
        let appdata = env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home_dir().join("AppData").join("Roaming"));
        candidates.push(appdata.join("com.openai.chat"));
        candidates.push(appdata.join("ChatGPT"));
        candidates.push(home_dir().join("Downloads").join("chatgpt-export"));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let config = env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home_dir().join(".config"));
        candidates.push(config.join("com.openai.chat"));
        candidates.push(config.join("ChatGPT"));
        candidates.push(home_dir().join("Downloads").join("chatgpt-export"));
    }

    candidates
}

fn chatgpt_home(settings: &Settings) -> PathBuf {
    if !settings.chatgpt_home.trim().is_empty() {
        return PathBuf::from(&settings.chatgpt_home);
    }
    for key in ["AI_USAGE_CHATGPT_HOME", "CHATGPT_HOME"] {
        if let Ok(value) = env::var(key) {
            if !value.trim().is_empty() {
                return PathBuf::from(value);
            }
        }
    }

    let candidates = chatgpt_default_candidates();
    candidates
        .iter()
        .find(|path| path.exists())
        .cloned()
        .unwrap_or_else(|| {
            candidates
                .first()
                .cloned()
                .unwrap_or_else(|| home_dir().join(".chatgpt"))
        })
}

fn chatgpt_paths(settings: &Settings) -> (PathBuf, Vec<PathBuf>, Value) {
    let configured = !settings.chatgpt_home.trim().is_empty()
        || env::var("AI_USAGE_CHATGPT_HOME")
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
        || env::var("CHATGPT_HOME")
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false);
    let home = chatgpt_home(settings);
    let scan_roots = if configured {
        vec![home.clone()]
    } else {
        let existing = chatgpt_default_candidates()
            .into_iter()
            .filter(|path| path.exists())
            .collect::<Vec<_>>();
        if existing.is_empty() {
            vec![home.clone()]
        } else {
            existing
        }
    };

    let paths = json!({
      "chatgptHome": home.to_string_lossy(),
      "scanRoots": scan_roots
        .iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect::<Vec<_>>()
    });

    (home, scan_roots, paths)
}

fn read_chatgpt_values_as_thread(
    path: &Path,
    values: Vec<Value>,
    id_suffix: Option<&str>,
) -> Option<ChatRecord> {
    read_chat_record(
        path,
        values,
        id_suffix,
        "ChatGPT",
        "ChatGPT",
        "ChatGPT Export",
    )
}

fn system_time_to_ms(time: std::time::SystemTime) -> Option<i64> {
    time.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_millis() as i64)
}

fn read_chatgpt_data_file(path: &Path) -> Option<Thread> {
    let path_text = path.to_string_lossy().to_lowercase();
    if !path_text.contains("conversations-v") {
        return None;
    }

    let metadata = fs::metadata(path).ok()?;
    if metadata.len() == 0 {
        return None;
    }

    let id = path.file_stem()?.to_string_lossy().to_string();
    let updated_at_ms = metadata.modified().ok().and_then(system_time_to_ms)?;
    let created_at_ms = metadata
        .created()
        .ok()
        .and_then(system_time_to_ms)
        .unwrap_or(updated_at_ms);
    let tokens_used = metadata.len().div_ceil(4).max(1);
    let model = "ChatGPT".to_string();
    let event = UsageEvent {
        thread_id: id.clone(),
        timestamp_ms: updated_at_ms,
        model: model.clone(),
        total_tokens: tokens_used,
        plan_type: None,
        rate_limits: None,
    };

    Some(Thread {
        id: id.clone(),
        title: format!(
            "ChatGPT conversation {}",
            id.chars().take(8).collect::<String>()
        ),
        source: "ChatGPT Desktop".to_string(),
        model,
        cwd: String::new(),
        archived: false,
        tokens_used,
        created_at_ms,
        updated_at_ms,
        rollout_path: path.to_string_lossy().to_string(),
        usage_events: vec![event],
    })
}

pub(crate) fn try_read_chatgpt_sqlite_threads(path: &Path) -> Result<Vec<ChatRecord>, String> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| error.to_string())?;
    let mut tables = connection
        .prepare("select name from sqlite_master where type = 'table' and name not like 'sqlite_%'")
        .map_err(|error| error.to_string())?;
    let table_rows = tables
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| error.to_string())?;

    let mut threads = Vec::new();
    let mut scanned_rows = 0_usize;
    for table in table_rows {
        let table = table.map_err(|error| error.to_string())?;
        if scanned_rows >= CHATGPT_SQLITE_ROW_SCAN_LIMIT {
            break;
        }
        if !table
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
        {
            continue;
        }
        let remaining_rows = CHATGPT_SQLITE_ROW_SCAN_LIMIT - scanned_rows;
        let mut statement = connection
            .prepare(&format!("select * from \"{table}\" limit {remaining_rows}"))
            .map_err(|error| error.to_string())?;
        let column_count = statement.column_count();
        let column_names = statement
            .column_names()
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>();
        let rows = statement
            .query_map([], |row| {
                let mut object = serde_json::Map::new();
                for index in 0..column_count {
                    let name = column_names
                        .get(index)
                        .cloned()
                        .unwrap_or_else(|| format!("column{index}"));
                    if let Ok(value) = row.get::<_, String>(index) {
                        object.insert(name, Value::String(value));
                    } else if let Ok(value) = row.get::<_, i64>(index) {
                        object.insert(name, Value::Number(value.into()));
                    } else if let Ok(value) = row.get::<_, f64>(index) {
                        object.insert(name, Value::from(value));
                    }
                }
                Ok(Value::Object(object))
            })
            .map_err(|error| error.to_string())?;

        for (index, value) in rows.enumerate() {
            let value = value.map_err(|error| error.to_string())?;
            scanned_rows += 1;
            let searchable = value.to_string().to_lowercase();
            if !["chatgpt", "openai", "conversation", "message", "gpt"]
                .iter()
                .any(|needle| searchable.contains(needle))
            {
                continue;
            }
            let parsed_values = if let Some(parsed) = value
                .as_object()
                .into_iter()
                .flat_map(|object| object.values())
                .filter_map(Value::as_str)
                .filter_map(parse_json_value)
                .find(|parsed| parsed.is_object() || parsed.is_array())
            {
                vec![parsed]
            } else {
                vec![value]
            };
            if let Some(thread) = read_chatgpt_values_as_thread(
                path,
                parsed_values,
                Some(&format!("{table}:{index}")),
            ) {
                threads.push(thread);
            }

            if scanned_rows >= CHATGPT_SQLITE_ROW_SCAN_LIMIT {
                break;
            }
        }
    }

    Ok(threads)
}

pub(crate) fn build_chatgpt_activity_summary(
    threads: &[Thread],
    now: DateTime<Local>,
) -> Option<ActivitySummary> {
    let samples = threads.iter().flat_map(|thread| {
        let mut dated = thread
            .usage_events
            .iter()
            .filter(|event| event.timestamp_ms > 0)
            .map(|event| (event.timestamp_ms, 0))
            .peekable();
        // Only undated conversations fall back to the thread timestamp.
        let fallback = dated.peek().is_none().then_some((thread.updated_at_ms, 0));
        dated.chain(fallback)
    });
    let usage = crate::statistics::rolling_usage(samples, now.timestamp_millis(), 180)?;
    let windows = ["recent", "weekly"]
        .into_iter()
        .zip(usage)
        .map(|(id, window)| ActivityWindow {
            id: id.to_string(),
            label: rate_limit_window_label(window.minutes),
            count: window.count,
            window_minutes: window.minutes,
        })
        .collect();

    Some(ActivitySummary {
        updated_at: Some(iso_now()),
        windows,
    })
}

pub(crate) fn read_chatgpt_account(scan_roots: &[PathBuf]) -> Account {
    let display_keys = [
        "email",
        "login",
        "username",
        "userName",
        "displayName",
        "name",
    ];
    let plan_keys = [
        "plan",
        "planType",
        "tier",
        "subscription",
        "subscriptionType",
        "sku",
    ];
    let mut profiles = Profile::default();
    let mut folders = Label::default();
    for root in scan_roots.iter().filter(|path| path.exists()) {
        for entry in WalkDir::new(root)
            .max_depth(4)
            .into_iter()
            .filter_map(Result::ok)
        {
            let Some(name) = entry.file_name().to_str() else {
                continue;
            };
            if entry.file_type().is_dir() {
                if let Some(id) = name
                    .strip_prefix("user-")
                    .and_then(|rest| rest.split("__").next())
                {
                    if is_display_identifier(id)
                        && id
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                    {
                        folders.add(Some(id.to_owned()));
                    }
                }
                continue;
            }
            if !entry.file_type().is_file()
                || !matches!(
                    name.to_ascii_lowercase().as_str(),
                    "account.json" | "profile.json" | "user.json" | "settings.json"
                )
            {
                continue;
            }
            if let Some(value) = fs::read_to_string(entry.path())
                .ok()
                .and_then(|text| parse_json_value(&text))
            {
                profiles.read_json(&value, &display_keys, &plan_keys);
            }
        }
    }
    // Compare full folder IDs before shortening the one visible hint.
    profiles.name.conflict |= folders.conflict;
    let fallback = folders
        .value
        .map(|id| format!("ChatGPT user {}", id.chars().take(8).collect::<String>()))
        .filter(|_| !profiles.name.conflict)
        .unwrap_or_else(|| "ChatGPT".into());
    let (display_name, plan_type) = profiles.labels(&fallback);
    let plan_label = format_plan_label("ChatGPT", plan_type.as_deref());
    let plan_monthly_usd = plan_monthly_usd(plan_type.as_deref());

    Account {
        initials: if display_name.starts_with("ChatGPT user ") {
            "CG".to_string()
        } else {
            initials_from_name(&display_name, "CG")
        },
        display_name,
        plan_type,
        plan_label,
        plan_monthly_usd,
    }
}

fn is_chatgpt_data_file(path: &Path) -> bool {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_lowercase();
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_lowercase();

    if ["sqlite", "sqlite3", "db"].contains(&extension.as_str()) {
        let path_text = path.to_string_lossy().to_lowercase();
        return [
            "chatgpt",
            "openai",
            "conversation",
            "message",
            "com.openai.chat",
        ]
        .iter()
        .any(|needle| path_text.contains(needle));
    }
    if extension == "data" {
        return path
            .to_string_lossy()
            .to_lowercase()
            .contains("conversations-v");
    }
    if !["json", "jsonl", "log"].contains(&extension.as_str()) {
        return false;
    }
    if file_name == "conversations.json" || file_name == "chat.json" {
        return true;
    }

    let path_text = path.to_string_lossy().to_lowercase();
    ["chatgpt", "openai", "conversation", "message"]
        .iter()
        .any(|needle| path_text.contains(needle))
}

pub(crate) fn read_chatgpt_threads_from_path(path: &Path) -> Result<Vec<ChatRecord>, String> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_lowercase();
    if ["sqlite", "sqlite3", "db"].contains(&extension.as_str()) {
        try_read_chatgpt_sqlite_threads(path)
    } else if extension == "data" {
        Ok(read_chatgpt_data_file(path)
            .into_iter()
            .map(ChatRecord::unkeyed)
            .collect())
    } else {
        read_chat_file(path, 80, true, read_chatgpt_values_as_thread)
    }
}

pub(super) fn read_chatgpt_stats(
    settings: &Settings,
    scan_cache: &ScanCacheStore,
    force: bool,
) -> Result<StatsScanResult, String> {
    let started_at = Instant::now();
    let chart_days = settings.chart_days.clamp(MIN_CHART_DAYS, MAX_CHART_DAYS);
    let (home, scan_roots, paths) = chatgpt_paths(settings);

    if !scan_roots.iter().any(|path| path.exists()) {
        let stats = empty_stats(
            "ChatGPT",
            "CG",
            chart_days,
            format!("ChatGPT data not found at {}", home.to_string_lossy()),
            paths,
        );
        return Ok(finish_scan(
            "chatgpt",
            started_at,
            stats,
            ScanDiagnostics::empty("chatgpt", force),
        ));
    }

    let (threads, diagnostics) = scan_chats(
        scan_cache,
        &scan_roots,
        force,
        "chatgpt",
        is_chatgpt_data_file,
        read_chatgpt_threads_from_path,
    )?;

    scan_cache.check_cancelled()?;
    let account = read_chatgpt_account(&scan_roots);
    let pricing = Some(Pricing {
        label: "ChatGPT local activity estimate".to_string(),
        url: None,
        checked_at: "2026-07-02".to_string(),
    });

    let activity = build_chatgpt_activity_summary(&threads, Local::now());
    let mut stats = build_stats_from_threads(
        threads,
        Local::now(),
        chart_days,
        account,
        pricing,
        None,
        false,
        paths,
    );
    stats.activity = activity;

    Ok(finish_scan("chatgpt", started_at, stats, diagnostics))
}

#[cfg(test)]
mod tests;
