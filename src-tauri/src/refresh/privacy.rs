//! Local context checks, read-only inventory and explicit storage selection.
//! The renderer receives invalidation flags, never the observed credentials.
use super::*;
use crate::codex_history::store::{
    account::{self, Action},
    recovery, CHANGED,
};
use crate::{codex_history, providers::codex::codex_home, scan_cache::FileStamp, settings};
use std::path::Path;
use tauri::Emitter;

#[derive(Default, serde::Serialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Change {
    settings: bool,
    active: bool,
    codex: bool,
    history: bool,
}

// A preview can be opened while a different provider is active. Track only
// metadata, without opening credentials or adding the home to LoginTracker.
#[derive(Clone, PartialEq)]
pub(super) struct PreviewStamp {
    login: Option<FileStamp>,
    history: codex_history::store::Stamp,
}

impl PreviewStamp {
    fn read(home: &Path, history: &Path) -> Self {
        Self {
            login: FileStamp::read(&home.join("auth.json")),
            history: codex_history::store::Stamp::read(history),
        }
    }
}

// Keep the content digest native. The main window only sees a one-use
// sequence number, unrelated to the directory or account data.
#[derive(Clone, PartialEq)]
enum Purpose {
    Storage,
    Account(Action, u64),
    Retention(chrono::NaiveDate),
    Recovery,
}

#[derive(Clone, PartialEq)]
pub(super) struct Preview {
    stamp: PreviewStamp,
    id: String,
    revision: String,
    purpose: Purpose,
}

impl Preview {
    // Keep a distinct native generation for invalidation, never an IPC confirmation ID.
    fn retention(stamp: PreviewStamp, today: chrono::NaiveDate) -> Self {
        let mut preview = Self::issue(stamp, &mut String::new());
        preview.purpose = Purpose::Retention(today);
        preview
    }

    fn issue(stamp: PreviewStamp, revision: &mut String) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed).to_string();
        Self {
            stamp,
            revision: std::mem::replace(revision, id.clone()),
            purpose: Purpose::Storage,
            id,
        }
    }
}

impl RefreshState {
    fn expire_preview(
        &mut self,
        expected: &Preview,
        now: &PreviewStamp,
        today: chrono::NaiveDate,
    ) -> bool {
        let date_changed = matches!(expected.purpose, Purpose::Retention(day) if day != today);
        if self.preview.as_ref() == Some(expected) && (date_changed || now != &expected.stamp) {
            self.preview = None;
            return true;
        }
        false
    }

    fn take_preview(&mut self, id: &str) -> Result<Preview, String> {
        if self.preview.as_ref().is_none_or(|preview| {
            preview.id != id || matches!(preview.purpose, Purpose::Retention(_))
        }) {
            return Err(READ_ERROR.into());
        }
        self.preview.take().ok_or_else(|| READ_ERROR.to_string())
    }

    fn reconcile(
        &mut self,
        observed: &Settings,
        disk: Option<Settings>,
        changed_login: bool,
    ) -> Change {
        // A concurrent local save wins over a probe started before that save.
        let mut change = Change::default();
        if let Some(saved) = disk.filter(|saved| self.settings == *observed && saved != observed) {
            change.settings = true;
            let provider = &saved.active_provider;
            change.active = provider != &observed.active_provider
                || saved.home(provider) != observed.home(provider)
                || saved.chart_days != observed.chart_days;
            self.configure(&saved);
        }
        if changed_login && self.settings.codex_home == observed.codex_home {
            self.invalidate("codex");
            change.codex = true;
        }
        change
    }
}

fn check(app: &tauri::AppHandle) -> Change {
    let state = app.state::<TrayUiState>();
    let (before, preview) = {
        let refresh = state.refresh();
        (refresh.settings.clone(), refresh.preview.clone())
    };
    let path = crate::settings_path();
    // A missing or damaged file cannot authorize switching to default roots.
    let disk = settings::read_current(&path).ok().flatten();
    let changed_login = before.enabled_providers.iter().any(|id| id == "codex")
        && state
            .codex_logins
            .poll(&codex_home(&before), &crate::usage_history_path());
    let mut change = state.refresh().reconcile(&before, disk, changed_login);
    if let Some(expected) = preview {
        let now = PreviewStamp::read(&codex_home(&before), &crate::usage_history_path());
        change.history =
            state
                .refresh()
                .expire_preview(&expected, &now, chrono::Utc::now().date_naive());
    }
    if change.settings || change.codex {
        state.auto_refresh_notify.notify_one();
        publish(app);
    }
    change
}

pub(crate) fn start(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if app.try_state::<TrayUiState>().is_none() {
                return;
            }
            let handle = app.clone();
            if let Ok(change) = tauri::async_runtime::spawn_blocking(move || check(&handle)).await {
                if change.settings || change.codex || change.history {
                    let _ = app.emit_to("main", "dial-context-changed", change);
                }
            }
        }
    });
}

#[tauri::command]
pub(crate) async fn check_context(app: tauri::AppHandle) -> Result<Change, String> {
    tauri::async_runtime::spawn_blocking(move || check(&app))
        .await
        .map_err(|_| "contextUnavailable".into())
}

// A hidden dashboard must not later attach to an old in-flight query.
// Leave completed tray data and background-only jobs intact.
pub(crate) fn suspend(app: &tauri::AppHandle) {
    let state = app.state::<TrayUiState>();
    let mut refresh = state.refresh();
    refresh.preview = None;
    let provider = refresh.settings.active_provider.clone();
    if refresh.workers.get(&provider).is_some_and(|worker| {
        worker.pending.is_some()
            || worker
                .running
                .as_ref()
                .is_some_and(|batch| batch.mode != Mode::Tray)
    }) {
        refresh.invalidate(&provider);
        drop(refresh);
        state.auto_refresh_notify.notify_one();
        publish(app);
    }
}

const READ_ERROR: &str = "historyReadFailed";

fn read_preview(
    settings_path: &Path,
    history_path: &Path,
    expected: &Settings,
    include_local: bool,
) -> Result<(codex_history::Inventory, PreviewStamp), String> {
    // No startup repair, folder creation or writer lock. Atomic replacement
    // leaves a reader with one complete document or a generic failure.
    let home = codex_home(expected);
    let validate = || {
        let current = settings::read_current(settings_path)
            .map_err(|_| READ_ERROR)?
            .unwrap_or_else(settings::default_settings);
        if current.codex_home != expected.codex_home
            || current.enabled_providers != expected.enabled_providers
        {
            return Err(READ_ERROR);
        }
        Ok(PreviewStamp::read(&home, history_path))
    };
    let before = validate()?;
    let inventory = codex_history::read_inventory(history_path, &home, include_local)?;
    if before != validate()? {
        return Err(READ_ERROR.into());
    }
    Ok((inventory, before))
}

#[tauri::command]
pub(crate) async fn read_history_inventory(
    window: tauri::Window,
    app: tauri::AppHandle,
    include_local: bool,
) -> Result<codex_history::Inventory, String> {
    if window.label() != "main" {
        return Err(READ_ERROR.into());
    }
    let expected = app.state::<TrayUiState>().refresh().settings.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (mut result, stamp) = read_preview(
            &crate::settings_path(),
            &crate::usage_history_path(),
            &expected,
            include_local,
        )?;
        let state = app.state::<TrayUiState>();
        let mut refresh = state.refresh();
        if refresh.settings != expected {
            return Err(READ_ERROR.into());
        }
        refresh.preview = Some(Preview::issue(stamp, &mut result.storage.revision));
        Ok(result)
    })
    .await
    .map_err(|_| READ_ERROR.to_owned())?
}

#[tauri::command]
pub(crate) async fn switch_history_storage(
    window: tauri::Window,
    app: tauri::AppHandle,
    target: String,
    revision: String,
) -> Result<(), String> {
    if window.label() != "main" {
        return Err(READ_ERROR.into());
    }
    let (
        expected,
        Preview {
            stamp, revision, ..
        },
    ) = {
        let state = app.state::<TrayUiState>();
        let mut refresh = state.refresh();
        let preview = refresh.take_preview(&revision)?;
        if preview.purpose != Purpose::Storage {
            return Err(CHANGED.into());
        }
        (refresh.settings.clone(), preview)
    };
    tauri::async_runtime::spawn_blocking(move || {
        let path = crate::usage_history_path();
        let home = codex_home(&expected);
        let state = app.state::<TrayUiState>();
        if PreviewStamp::read(&home, &path) != stamp {
            return Err(READ_ERROR.to_owned());
        }
        codex_history::store::switch(&path, &home, &target, &revision, || {
            let current = settings::read_current(&crate::settings_path())
                .map_err(|_| READ_ERROR)?
                .unwrap_or_else(settings::default_settings);
            if current != expected
                || state.refresh().settings != expected
                || FileStamp::read(&home.join("auth.json")) != stamp.login
            {
                return Err(READ_ERROR.into());
            }
            Ok(())
        })
        .map_err(|_| READ_ERROR.to_owned())?;
        invalidate_history(&app);
        Ok(())
    })
    .await
    .map_err(|_| READ_ERROR.to_owned())?
}

fn invalidate_history(app: &tauri::AppHandle) {
    let state = app.state::<TrayUiState>();
    {
        let mut refresh = state.refresh();
        refresh.preview = None;
        refresh.invalidate("codex");
    }
    state.auto_refresh_notify.notify_one();
    publish(app);
    let change = Change {
        history: true,
        codex: true,
        ..Default::default()
    };
    let _ = app.emit_to("main", "dial-context-changed", change);
}

fn validate_settings(path: &Path, expected: &Settings) -> Result<(), String> {
    let current = settings::read_current(path)
        .map_err(|_| CHANGED)?
        .unwrap_or_else(settings::default_settings);
    if current != *expected
        || !expected
            .enabled_providers
            .iter()
            .any(|name| name == "codex")
    {
        return Err(CHANGED.into());
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn preview_account_history(
    window: tauri::Window,
    app: tauri::AppHandle,
    action: Action,
) -> Result<account::Impact, String> {
    if window.label() != "main" {
        return Err(READ_ERROR.into());
    }
    let expected = app.state::<TrayUiState>().refresh().settings.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<TrayUiState>();
        let home = codex_home(&expected);
        let path = crate::usage_history_path();
        validate_settings(&crate::settings_path(), &expected).map_err(|_| account::UNAVAILABLE)?;
        let stamp = PreviewStamp::read(&home, &path);
        let (key, login_revision) = state
            .codex_logins
            .account_scope(&home)
            .ok_or(account::UNAVAILABLE)?;
        if stamp.login.is_none()
            || (action == Action::RestoreLocal && !state.codex_logins.can_restore(&home, &key))
        {
            return Err(account::UNAVAILABLE.into());
        }
        let request = account::Request {
            path: &path,
            home: &home,
            key: &key,
            action,
        };
        let today = chrono::Utc::now().date_naive();
        let mut impact = request.preview(today)?;
        validate_settings(&crate::settings_path(), &expected)?;
        if PreviewStamp::read(&home, &path) != stamp {
            return Err(CHANGED.into());
        }
        let mut refresh = state.refresh();
        if refresh.settings != expected {
            return Err(CHANGED.into());
        }
        refresh.preview = Some(if action == Action::Retention {
            if today != chrono::Utc::now().date_naive() {
                return Err(CHANGED.into());
            }
            Preview::retention(stamp, today)
        } else {
            let mut preview = Preview::issue(stamp, &mut impact.revision);
            preview.purpose = Purpose::Account(action, login_revision);
            preview
        });
        Ok(impact)
    })
    .await
    .map_err(|_| READ_ERROR.to_owned())?
}

#[tauri::command]
pub(crate) async fn apply_account_history(
    window: tauri::Window,
    app: tauri::AppHandle,
    revision: String,
) -> Result<bool, String> {
    if window.label() != "main" {
        return Err(READ_ERROR.into());
    }
    let (expected, preview) = {
        let state = app.state::<TrayUiState>();
        let mut refresh = state.refresh();
        (
            refresh.settings.clone(),
            refresh.take_preview(&revision).map_err(|_| CHANGED)?,
        )
    };
    let Purpose::Account(action, login_revision) = preview.purpose else {
        return Err(CHANGED.into());
    };
    let exporting = action == Action::Export;
    let output = if exporting {
        let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await else {
            return Ok(false);
        };
        Some(folder.path().to_owned())
    } else {
        None
    };
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<TrayUiState>();
        let path = crate::usage_history_path();
        let home = codex_home(&expected);
        if PreviewStamp::read(&home, &path) != preview.stamp {
            return Err(CHANGED.into());
        }
        let scope = state.codex_logins.account_scope(&home).ok_or(CHANGED)?;
        if scope.1 != login_revision {
            return Err(CHANGED.into());
        }
        let request = account::Request {
            path: &path,
            home: &home,
            key: &scope.0,
            action,
        };
        let validate = || {
            validate_settings(&crate::settings_path(), &expected)?;
            if state.refresh().settings != expected
                || FileStamp::read(&home.join("auth.json")) != preview.stamp.login
                || state.codex_logins.account_scope(&home).as_ref() != Some(&scope)
                || (action == Action::RestoreLocal
                    && !state.codex_logins.can_restore(&home, &scope.0))
            {
                return Err(CHANGED.into());
            }
            Ok(())
        };
        validate()?;
        if !exporting {
            state.refresh().invalidate("codex");
        }
        let outcome = request.apply(&preview.revision, output.as_deref(), validate);
        // A reserved revision or protection marker can survive a failed
        // replacement, so clear old views on both success and failure.
        if !exporting {
            invalidate_history(&app);
        }
        outcome.map(|()| true)
    })
    .await
    .map_err(|_| READ_ERROR.to_owned())?
}

fn recovery_context(
    app: &tauri::AppHandle,
    expected: &Settings,
    stamp: &PreviewStamp,
) -> Result<(), String> {
    let current = settings::read_current(&crate::settings_path())
        .map_err(|_| CHANGED)?
        .unwrap_or_else(settings::default_settings);
    if current != *expected
        || app.state::<TrayUiState>().refresh().settings != *expected
        || PreviewStamp::read(&codex_home(expected), &crate::usage_history_path()) != *stamp
    {
        return Err(CHANGED.into());
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn diagnose_history(
    window: tauri::Window,
    app: tauri::AppHandle,
) -> Result<recovery::Diagnosis, String> {
    if window.label() != "main" {
        return Err(READ_ERROR.into());
    }
    let expected = app.state::<TrayUiState>().refresh().settings.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let path = crate::usage_history_path();
        let stamp = PreviewStamp::read(&codex_home(&expected), &path);
        let mut report = recovery::diagnose(&path);
        recovery_context(&app, &expected, &stamp)?;
        let state = app.state::<TrayUiState>();
        let mut refresh = state.refresh();
        if refresh.settings != expected {
            return Err(CHANGED.to_owned());
        }
        refresh.preview = report.can_recover.then(|| {
            let mut preview = Preview::issue(stamp, &mut report.revision);
            preview.purpose = Purpose::Recovery;
            preview
        });
        Ok(report)
    })
    .await
    .map_err(|_| READ_ERROR.to_owned())?
}

#[tauri::command]
pub(crate) async fn recover_history(
    window: tauri::Window,
    app: tauri::AppHandle,
    revision: String,
) -> Result<(), String> {
    if window.label() != "main" {
        return Err(READ_ERROR.into());
    }
    let (expected, preview) = {
        let state = app.state::<TrayUiState>();
        let mut refresh = state.refresh();
        let preview = refresh.take_preview(&revision)?;
        if preview.purpose != Purpose::Recovery {
            return Err(CHANGED.into());
        }
        (refresh.settings.clone(), preview)
    };
    tauri::async_runtime::spawn_blocking(move || {
        let validate = || recovery_context(&app, &expected, &preview.stamp);
        validate()?;
        app.state::<TrayUiState>().refresh().invalidate("codex");
        let result = recovery::recover(&crate::usage_history_path(), &preview.revision, validate);
        invalidate_history(&app);
        result
    })
    .await
    .map_err(|_| READ_ERROR.to_owned())?
}

#[cfg(test)]
mod tests;
