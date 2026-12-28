use super::messages::{read_chat_file, read_chat_record, scan_chats, ChatRecord};
use super::storage::{
    display_field, format_plan_label, is_display_identifier, parse_json_value, state_db_candidates,
    visit_state_items, Label, Profile,
};
use crate::scan_cache::{ScanCacheStore, ScanDiagnostics};
use crate::{
    build_stats_from_threads, empty_stats, finish_scan, home_dir, initials_from_name, Account,
    Pricing, Settings, StatsScanResult, MAX_CHART_DAYS, MIN_CHART_DAYS,
};
use chrono::Local;
use serde_json::{json, Value};
use std::env;

use std::path::{Path, PathBuf};
use std::time::Instant;

fn vscode_user_roots() -> Vec<PathBuf> {
    let names = ["Code", "Code - Insiders", "VSCodium", "Cursor", "Windsurf"];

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

    names
        .iter()
        .map(|name| base.join(name).join("User"))
        .collect()
}

fn copilot_default_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for user_root in vscode_user_roots() {
        candidates.push(user_root.join("globalStorage").join("github.copilot-chat"));
        candidates.push(user_root.join("globalStorage").join("github.copilot"));
        candidates.push(user_root.join("workspaceStorage"));
    }
    candidates
}

fn copilot_home(settings: &Settings) -> PathBuf {
    if !settings.copilot_home.trim().is_empty() {
        return PathBuf::from(&settings.copilot_home);
    }
    for key in ["GITHUB_COPILOT_HOME", "COPILOT_HOME"] {
        if let Ok(value) = env::var(key) {
            if !value.trim().is_empty() {
                return PathBuf::from(value);
            }
        }
    }

    let candidates = copilot_default_candidates();
    candidates
        .iter()
        .find(|path| path.exists())
        .cloned()
        .unwrap_or_else(|| {
            candidates
                .first()
                .cloned()
                .unwrap_or_else(|| home_dir().join(".copilot"))
        })
}

fn copilot_paths(settings: &Settings) -> (PathBuf, Vec<PathBuf>, Value) {
    let configured = !settings.copilot_home.trim().is_empty()
        || env::var("GITHUB_COPILOT_HOME")
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
        || env::var("COPILOT_HOME")
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false);
    let home = copilot_home(settings);
    let scan_roots = if configured {
        vec![home.clone()]
    } else {
        let existing = copilot_default_candidates()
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
      "copilotHome": home.to_string_lossy(),
      "scanRoots": scan_roots
        .iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect::<Vec<_>>()
    });

    (home, scan_roots, paths)
}

fn read_copilot_values_as_thread(
    path: &Path,
    values: Vec<Value>,
    id_suffix: Option<&str>,
) -> Option<ChatRecord> {
    read_chat_record(
        path,
        values,
        id_suffix,
        "GitHub Copilot",
        "VS Code",
        "VS Code Workspace",
    )
}

pub(crate) fn try_read_copilot_sqlite_threads(path: &Path) -> Result<Vec<ChatRecord>, String> {
    let mut threads = Vec::new();
    visit_state_items(path, |key, value| {
        if key.eq_ignore_ascii_case("workbench.panel.aichat.view.aichat.chatdata")
            || key.eq_ignore_ascii_case("composer.composerHeaders")
        {
            return;
        }
        let searchable = format!("{} {}", key, value).to_lowercase();
        if !searchable.contains("copilot") && !searchable.contains("chat") {
            return;
        }
        let Some(parsed) = serde_json::from_str::<Value>(value).ok() else {
            return;
        };
        if let Some(thread) = read_copilot_values_as_thread(path, vec![parsed], Some(key)) {
            threads.push(thread);
        }
    })
    .map_err(|error| error.to_string())?;
    Ok(threads)
}

fn read_github_copilot_account(scan_roots: &[PathBuf]) -> Account {
    let mut profiles = Profile::default();
    for db_path in state_db_candidates(scan_roots)
        .iter()
        .filter(|path| path.is_file())
    {
        let mut profile = Profile::default();
        let mut ids = Label::default();
        let result = visit_state_items(db_path, |key, value| {
            let lower = key.to_ascii_lowercase();
            if lower.contains("secret") || lower.contains("token") {
                return;
            }
            if lower.starts_with("github-") && !lower.ends_with("-usages") {
                let login = key["github-".len()..].trim();
                if is_display_identifier(login) {
                    profile.name.add(Some(login.to_owned()));
                }
            }
            if !lower.contains("copilot") {
                return;
            }
            if matches!(
                key,
                "extensionsAssignmentFilterProvider.copilotSku" | "exp.github.copilot.sku"
            ) {
                profile.plan.add(super::storage::plain_display_value(value));
            }
            if let Some(parsed) = parse_json_value(value) {
                profile.plan.add(display_field(
                    &parsed,
                    &[
                        "exp.github.copilot.sku",
                        "copilotSku",
                        "sku",
                        "plan",
                        "planType",
                    ],
                ));
                ids.add(display_field(&parsed, &["accountId", "account_id"]));
            }
        });
        if result.is_ok() {
            profile.name.conflict |= ids.conflict;
            if profile.name.value.is_none() {
                profile.name.add(ids.value.map(|id| format!("GitHub {id}")));
            }
            profiles.merge(profile);
        }
    }
    let (display_name, plan_type) = profiles.labels("GitHub Copilot");
    let plan_label = format_plan_label("GitHub Copilot", plan_type.as_deref());

    Account {
        initials: initials_from_name(&display_name, "GH"),
        display_name,
        plan_type,
        plan_label,
        plan_monthly_usd: None,
    }
}

fn is_copilot_data_file(path: &Path) -> bool {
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
    path_text.contains("copilot") || path_text.contains("chat")
}

pub(crate) fn read_copilot_threads_from_path(path: &Path) -> Result<Vec<ChatRecord>, String> {
    if path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("state.vscdb"))
    {
        try_read_copilot_sqlite_threads(path)
    } else {
        read_chat_file(path, 20, false, read_copilot_values_as_thread)
    }
}

pub(super) fn read_copilot_stats(
    settings: &Settings,
    scan_cache: &ScanCacheStore,
    force: bool,
) -> Result<StatsScanResult, String> {
    let started_at = Instant::now();
    let chart_days = settings.chart_days.clamp(MIN_CHART_DAYS, MAX_CHART_DAYS);
    let (home, scan_roots, paths) = copilot_paths(settings);

    if !scan_roots.iter().any(|path| path.exists()) {
        let stats = empty_stats(
            "GitHub Copilot",
            "GH",
            chart_days,
            format!(
                "GitHub Copilot local storage not found at {}",
                home.to_string_lossy()
            ),
            paths,
        );
        return Ok(finish_scan(
            "copilot",
            started_at,
            stats,
            ScanDiagnostics::empty("copilot", force),
        ));
    }

    let (threads, diagnostics) = scan_chats(
        scan_cache,
        &scan_roots,
        force,
        "copilot",
        is_copilot_data_file,
        read_copilot_threads_from_path,
    )?;

    scan_cache.check_cancelled()?;
    let account = read_github_copilot_account(&scan_roots);
    let pricing = Some(Pricing {
        label: "GitHub Copilot local token estimate".to_string(),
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
    Ok(finish_scan("copilot", started_at, stats, diagnostics))
}

#[cfg(test)]
mod tests;
