use super::messages::{
    find_string_deep, object_f64, object_string, object_u64, read_chat_file, read_chat_record,
    scan_chats, timestamp_ms_from_value, ChatRecord,
};
use super::storage::{
    format_plan_label, key_contains_ci, parse_json_or_nested_value, parse_json_value,
    plain_display_value, state_db_candidates, storage_json_candidates, visit_state_items, Profile,
};
use crate::scan_cache::{ScanCacheStore, ScanDiagnostics};
use crate::{
    build_stats_from_threads, empty_stats, finish_scan, home_dir, initials_from_name, Account,
    Pricing, Settings, StatsScanResult, Thread, UsageEvent, MAX_CHART_DAYS, MIN_CHART_DAYS,
};
use chrono::Local;
use serde_json::{json, Value};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn read_cursor_account(scan_roots: &[PathBuf]) -> Account {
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
        "membershipType",
        "subscription",
        "subscriptionType",
        "sku",
    ];
    let mut profiles = Profile::default();
    for db_path in state_db_candidates(scan_roots)
        .iter()
        .filter(|path| path.is_file())
    {
        let mut profile = Profile::default();
        let result = visit_state_items(db_path, |key, value| {
            let key = key.to_ascii_lowercase();
            if !key.starts_with("cursor")
                || key.contains("token")
                || key.contains("secret")
                || ![
                    "account",
                    "profile",
                    "user",
                    "auth",
                    "membership",
                    "subscription",
                    "email",
                    "plan",
                    "tier",
                ]
                .iter()
                .any(|needle| key.contains(needle))
            {
                return;
            }
            if let Some(parsed) = parse_json_or_nested_value(value).filter(Value::is_object) {
                profile.read_json(&parsed, &display_keys, &plan_keys);
            } else if key_contains_ci(&key, &display_keys[..5]) {
                profile.name.add(plain_display_value(value));
            } else if key_contains_ci(&key, &plan_keys) {
                profile.plan.add(plain_display_value(value));
            }
        });
        if result.is_ok() {
            profiles.merge(profile);
        }
    }
    for path in storage_json_candidates(scan_roots)
        .iter()
        .filter(|path| path.is_file())
    {
        if let Some(value) = fs::read_to_string(path)
            .ok()
            .and_then(|text| parse_json_value(&text))
        {
            profiles.read_json(&value, &display_keys, &plan_keys);
        }
    }
    let (display_name, plan_type) = profiles.labels("Cursor");
    let plan_label = format_plan_label("Cursor", plan_type.as_deref());

    Account {
        initials: initials_from_name(&display_name, "CU"),
        display_name,
        plan_type,
        plan_label,
        plan_monthly_usd: None,
    }
}

fn cursor_user_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    let base = home_dir().join("Library").join("Application Support");

    #[cfg(target_os = "windows")]
    let base = env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home_dir().join("AppData").join("Roaming"));

    #[cfg(all(unix, not(target_os = "macos")))]
    let base = env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home_dir().join(".config"));

    vec![base.join("Cursor").join("User")]
}

fn cursor_default_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for user_root in cursor_user_roots() {
        candidates.push(user_root.join("globalStorage"));
        candidates.push(user_root.join("workspaceStorage"));
    }
    candidates
}

fn cursor_scan_roots_for_home(home: &Path) -> Vec<PathBuf> {
    let mut roots = vec![home.to_path_buf()];
    if home.is_file() {
        return roots;
    }

    let file_name = home.file_name().and_then(|name| name.to_str());
    if matches!(file_name, Some("globalStorage" | "workspaceStorage")) {
        if let Some(user_root) = home.parent() {
            roots.push(user_root.join("globalStorage"));
            roots.push(user_root.join("workspaceStorage"));
        }
    } else if file_name == Some("User") {
        roots.push(home.join("globalStorage"));
        roots.push(home.join("workspaceStorage"));
    } else if let Some(parent) = home.parent() {
        if parent.file_name().and_then(|name| name.to_str()) == Some("workspaceStorage") {
            roots.push(parent.to_path_buf());
            if let Some(user_root) = parent.parent() {
                roots.push(user_root.join("globalStorage"));
            }
        }
    }

    roots.sort();
    roots.dedup();
    roots
}

fn cursor_home(settings: &Settings) -> PathBuf {
    if !settings.cursor_home.trim().is_empty() {
        return PathBuf::from(&settings.cursor_home);
    }
    for key in ["AI_USAGE_CURSOR_HOME", "CURSOR_HOME"] {
        if let Ok(value) = env::var(key) {
            if !value.trim().is_empty() {
                return PathBuf::from(value);
            }
        }
    }

    let candidates = cursor_default_candidates();
    candidates
        .iter()
        .find(|path| path.exists())
        .cloned()
        .unwrap_or_else(|| {
            candidates
                .first()
                .cloned()
                .unwrap_or_else(|| home_dir().join(".cursor"))
        })
}

fn cursor_paths(settings: &Settings) -> (PathBuf, Vec<PathBuf>, Value) {
    let configured = !settings.cursor_home.trim().is_empty()
        || env::var("AI_USAGE_CURSOR_HOME")
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
        || env::var("CURSOR_HOME")
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false);
    let home = cursor_home(settings);
    let scan_roots = if configured {
        cursor_scan_roots_for_home(&home)
    } else {
        let existing = cursor_default_candidates()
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
      "cursorHome": home.to_string_lossy(),
      "scanRoots": scan_roots
        .iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect::<Vec<_>>()
    });

    (home, scan_roots, paths)
}

fn read_cursor_values_as_thread(
    path: &Path,
    values: Vec<Value>,
    id_suffix: Option<&str>,
) -> Option<ChatRecord> {
    read_chat_record(
        path,
        values,
        id_suffix,
        "Cursor",
        "Cursor",
        "Cursor Workspace",
    )
}

fn cursor_header_token_estimate(object: &serde_json::Map<String, Value>) -> u64 {
    let explicit = object_u64(
        object,
        &[
            "total_tokens",
            "totalTokens",
            "tokenCount",
            "tokensUsed",
            "tokens",
        ],
    )
    .unwrap_or(0);
    if explicit > 0 {
        return explicit;
    }

    if let Some(percent) = object_f64(object, &["contextUsagePercent"]) {
        if percent > 0.0 {
            return (percent * 100.0).round().max(1.0) as u64;
        }
    }

    let changed_lines = object_u64(object, &["totalLinesAdded"]).unwrap_or(0)
        + object_u64(object, &["totalLinesRemoved"]).unwrap_or(0);
    changed_lines.saturating_mul(12)
}

fn cursor_workspace_from_header(object: &serde_json::Map<String, Value>) -> String {
    object
        .get("workspaceIdentifier")
        .and_then(|value| find_string_deep(value, &["fsPath", "workspacePath", "rootPath"]))
        .or_else(|| {
            object
                .get("workspaceIdentifier")
                .and_then(|value| find_string_deep(value, &["path"]))
                .filter(|path| path.starts_with('/'))
        })
        .unwrap_or_default()
}

fn read_cursor_composer_headers(path: &Path, value: &Value) -> Vec<ChatRecord> {
    let headers = value
        .get("allComposers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    let mut threads = Vec::new();

    for header in headers {
        let Some(object) = header.as_object() else {
            continue;
        };
        if object
            .get("isDraft")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let Some(id) = object_string(object, &["composerId", "id"]).map(str::to_string) else {
            continue;
        };
        let created_at_ms = object
            .get("createdAt")
            .and_then(timestamp_ms_from_value)
            .or_else(|| {
                object
                    .get("lastUpdatedAt")
                    .and_then(timestamp_ms_from_value)
            })
            .unwrap_or(0);
        let updated_at_ms = object
            .get("lastUpdatedAt")
            .and_then(timestamp_ms_from_value)
            .or_else(|| {
                object
                    .get("conversationCheckpointLastUpdatedAt")
                    .and_then(timestamp_ms_from_value)
            })
            .unwrap_or(created_at_ms);
        let tokens_used = cursor_header_token_estimate(object);
        let model = object_string(object, &["unifiedMode", "forceMode"])
            .map(|mode| format!("Cursor {mode}"))
            .unwrap_or_else(|| "Cursor".to_string());
        let event = UsageEvent {
            thread_id: id.clone(),
            timestamp_ms: updated_at_ms,
            model: model.clone(),
            total_tokens: tokens_used,
            plan_type: None,
            rate_limits: None,
        };

        let thread = Thread {
            id: id.clone(),
            title: object_string(object, &["name", "title"])
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!("Cursor session {}", id.chars().take(8).collect::<String>())
                }),
            source: "Cursor Composer".to_string(),
            model,
            cwd: cursor_workspace_from_header(object),
            archived: object
                .get("isArchived")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            tokens_used,
            created_at_ms,
            updated_at_ms,
            rollout_path: path.to_string_lossy().to_string(),
            usage_events: if tokens_used > 0 {
                vec![event]
            } else {
                Vec::new()
            },
        };
        let keyed = object_string(object, &["composerId"]).is_some()
            && created_at_ms > 0
            && updated_at_ms >= created_at_ms;
        threads.push(if keyed {
            ChatRecord::composer_header(thread)
        } else {
            ChatRecord::unkeyed(thread)
        });
    }

    threads
}

#[cfg(test)]
fn read_cursor_sqlite_threads(path: &Path) -> Vec<Thread> {
    try_read_cursor_sqlite_threads(path)
        .unwrap_or_default()
        .into_iter()
        .map(|r| r.thread)
        .collect()
}

pub(crate) fn try_read_cursor_sqlite_threads(path: &Path) -> Result<Vec<ChatRecord>, String> {
    let mut threads = Vec::new();
    visit_state_items(path, |key, value| {
        if key.eq_ignore_ascii_case("github.copilot-chat")
            || key.eq_ignore_ascii_case("github.copilot")
        {
            return;
        }
        let searchable = format!("{} {}", key, value).to_lowercase();
        if ![
            "cursor",
            "chat",
            "composer",
            "aichat",
            "ai_chat",
            "workbench.panel.aichat",
        ]
        .iter()
        .any(|needle| searchable.contains(needle))
        {
            return;
        }
        let Some(parsed) = parse_json_or_nested_value(value) else {
            return;
        };
        if key == "composer.composerHeaders" {
            threads.extend(read_cursor_composer_headers(path, &parsed));
        } else if let Some(thread) = read_cursor_values_as_thread(path, vec![parsed], Some(key)) {
            threads.push(thread);
        }
    })
    .map_err(|error| error.to_string())?;
    Ok(threads)
}

fn is_cursor_data_file(path: &Path) -> bool {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_lowercase();
    if file_name == "state.vscdb" {
        return true;
    }

    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_lowercase();
    if !["json", "jsonl", "log"].contains(&extension.as_str()) {
        return false;
    }

    let path_text = path.to_string_lossy().to_lowercase();
    ["cursor", "chat", "composer", "aichat", "ai_chat"]
        .iter()
        .any(|needle| path_text.contains(needle))
}

pub(crate) fn read_cursor_threads_from_path(path: &Path) -> Result<Vec<ChatRecord>, String> {
    if path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("state.vscdb"))
    {
        try_read_cursor_sqlite_threads(path)
    } else {
        read_chat_file(path, 20, false, read_cursor_values_as_thread)
    }
}

pub(super) fn read_cursor_stats(
    settings: &Settings,
    scan_cache: &ScanCacheStore,
    force: bool,
) -> Result<StatsScanResult, String> {
    let started_at = Instant::now();
    let chart_days = settings.chart_days.clamp(MIN_CHART_DAYS, MAX_CHART_DAYS);
    let (home, scan_roots, paths) = cursor_paths(settings);

    if !scan_roots.iter().any(|path| path.exists()) {
        let stats = empty_stats(
            "Cursor",
            "CU",
            chart_days,
            format!(
                "Cursor local storage not found at {}",
                home.to_string_lossy()
            ),
            paths,
        );
        return Ok(finish_scan(
            "cursor",
            started_at,
            stats,
            ScanDiagnostics::empty("cursor", force),
        ));
    }

    let (threads, diagnostics) = scan_chats(
        scan_cache,
        &scan_roots,
        force,
        "cursor",
        is_cursor_data_file,
        read_cursor_threads_from_path,
    )?;

    scan_cache.check_cancelled()?;
    let account = read_cursor_account(&scan_roots);
    let pricing = Some(Pricing {
        label: "Cursor local token estimate".to_string(),
        url: None,
        checked_at: "2026-06-30".to_string(),
    });

    let stats = build_stats_from_threads(
        threads,
        Local::now(),
        chart_days,
        account,
        pricing,
        None,
        false,
        paths,
    );
    Ok(finish_scan("cursor", started_at, stats, diagnostics))
}

#[cfg(test)]
mod tests;
