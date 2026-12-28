//! A single worker per provider. The mutex only protects scheduling and
//! publication. No disk access, account calls or native UI work under it.
use crate::{
    apply_tray_display, providers, scan_cache::ScanDiagnostics, Settings, Stats, StatsScanResult,
    TrayDisplayState, TrayUiState,
};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tauri::Manager;
pub(super) mod privacy;
use tokio::sync::oneshot;

type Reply = Result<Arc<Stats>, String>;
type Waiter = oneshot::Sender<Reply>;

// Stronger requests can serve weaker ones. In particular, a tray refresh
// doesn't query the Codex account, so it cannot serve a dashboard request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Mode {
    Tray,
    Dashboard,
    Rebuild,
}

struct Batch {
    cancelled: Arc<AtomicBool>,
    mode: Mode,
    waiters: Vec<Waiter>,
}

impl Batch {
    fn new(mode: Mode, waiter: Option<Waiter>) -> Self {
        Self {
            mode,
            waiters: waiter.into_iter().collect(),
            cancelled: Arc::default(),
        }
    }

    fn deliver(self, result: Result<StatsScanResult, String>) {
        let reply = result.map(|scan| Arc::new(scan.stats));
        for waiter in self.waiters {
            let _ = waiter.send(reply.clone());
        }
    }
}

struct Worker {
    // None means the worker is draining an obsolete blocking task. Dropping
    // its senders releases callers immediately, even on an A -> B -> A switch.
    running: Option<Batch>,
    pending: Option<Batch>,
}

impl Worker {
    fn cancel(&mut self) {
        if let Some(batch) = self.running.take() {
            batch.cancelled.store(true, Ordering::Relaxed);
        }
        self.pending = None;
    }
}

struct Job {
    cancelled: Arc<AtomicBool>,
    provider: String,
    settings: Settings,
    mode: Mode,
}

pub(super) struct RefreshState {
    pub(super) settings: Settings,
    pub(super) display: TrayDisplayState,
    preview: Option<privacy::Preview>,
    last_reset: Instant,
    workers: HashMap<String, Worker>,
    diagnostics: HashMap<String, ScanDiagnostics>,
}

impl RefreshState {
    pub(super) fn new(settings: Settings, display: TrayDisplayState) -> Self {
        Self {
            settings,
            display,
            preview: None,
            last_reset: Instant::now(),
            workers: HashMap::new(),
            diagnostics: HashMap::new(),
        }
    }

    pub(super) fn diagnostics(&self) -> Vec<ScanDiagnostics> {
        let mut items = self.diagnostics.values().cloned().collect::<Vec<_>>();
        items.sort_by(|a, b| a.provider.cmp(&b.provider));
        items
    }

    fn invalidate(&mut self, provider: &str) {
        self.diagnostics.remove(provider);
        if let Some(worker) = self.workers.get_mut(provider) {
            worker.cancel();
        }
        if self.display.active_provider == provider {
            self.display.update_usage(provider, None);
            self.display.is_refreshing = false;
            self.last_reset = Instant::now();
        }
    }

    pub(super) fn configure(&mut self, saved: &Settings) -> bool {
        let old = &self.settings;
        if old.codex_home != saved.codex_home || old.enabled_providers != saved.enabled_providers {
            self.preview = None;
        }
        let active = &saved.active_provider;
        let changed = old.active_provider != *active || old.home(active) != saved.home(active);
        let timing_changed = old.auto_refresh_enabled != saved.auto_refresh_enabled
            || old.auto_refresh_minutes != saved.auto_refresh_minutes;
        let source_invalid = |provider: &String| {
            old.home(provider) != saved.home(provider)
                || !saved.enabled_providers.contains(provider)
        };
        self.diagnostics
            .retain(|provider, _| !source_invalid(provider));
        for (provider, worker) in &mut self.workers {
            let switched = (provider == active) != (provider == &old.active_provider);
            if switched || source_invalid(provider) || old.chart_days != saved.chart_days {
                worker.cancel();
            }
        }
        let display = &mut self.display;
        if changed {
            display.active_provider.clone_from(active);
            display.remaining_percent = None;
            display.windows.clear();
            display.refresh_failed = false;
        }
        if changed || old.chart_days != saved.chart_days {
            display.is_refreshing = false;
        }
        display.theme.clone_from(&saved.theme);
        display.accent_color.clone_from(&saved.accent_color);
        display.auto_refresh_enabled = saved.auto_refresh_enabled;
        display.auto_refresh_minutes = saved.auto_refresh_minutes;
        let reset = timing_changed || changed || old.chart_days != saved.chart_days;
        self.settings = saved.clone();
        if reset {
            self.last_reset = Instant::now();
        }
        reset
    }

    fn next_deadline(&self) -> Option<Instant> {
        if self.display.is_refreshing {
            return None;
        }
        // The renderer starts its timer after painting and fetching diagnostics.
        // Give it a short head start. The native timer also works if JS is suspended.
        tray_auto_refresh_delay(&self.settings)
            .map(|delay| self.last_reset + delay + Duration::from_secs(1))
    }

    fn due_tray_job(&mut self, now: Instant) -> Option<Job> {
        // Re-check under the scheduling lock: a settings change or a manual
        // refresh may have raced with the timeout.
        if self.next_deadline()? > now {
            return None;
        }
        self.enqueue(None, Mode::Tray, None).ok().flatten()
    }

    fn enqueue(
        &mut self,
        provider: Option<String>,
        mode: Mode,
        waiter: Option<Waiter>,
    ) -> Result<Option<Job>, String> {
        let provider = provider.unwrap_or_else(|| self.settings.active_provider.clone());
        if !self.settings.enabled_providers.contains(&provider) {
            return Err("Unknown or disabled provider.".into());
        }
        if provider == self.settings.active_provider {
            // A same-folder account switch is invisible to settings. Keep the
            // old percentage off every tray surface until this scan succeeds.
            self.display.update_usage(&provider, None);
            self.display.is_refreshing = true;
        }
        if let Some(worker) = self.workers.get_mut(&provider) {
            if let Some(pending) = &mut worker.pending {
                pending.mode = pending.mode.max(mode);
                pending.waiters.extend(waiter);
            } else if let Some(running) = worker.running.as_mut().filter(|job| job.mode >= mode) {
                running.waiters.extend(waiter);
            } else {
                worker.pending = Some(Batch::new(mode, waiter));
            }
            return Ok(None);
        }
        Ok(Some(self.start(provider, Batch::new(mode, waiter))))
    }

    fn start(&mut self, provider: String, batch: Batch) -> Job {
        let job = Job {
            provider: provider.clone(),
            settings: self.settings.clone(),
            mode: batch.mode,
            cancelled: batch.cancelled.clone(),
        };
        self.workers.insert(
            provider,
            Worker {
                running: Some(batch),
                pending: None,
            },
        );
        job
    }

    fn complete(
        &mut self,
        provider: String,
        result: Result<StatsScanResult, String>,
    ) -> Option<Job> {
        let worker = self.workers.remove(&provider)?;
        let mut pending = worker.pending.filter(|batch| {
            batch.mode == Mode::Tray || batch.waiters.iter().any(|waiter| !waiter.is_closed())
        });
        if let Some(current) = worker.running {
            // A queued rebuild predates detection of a peer's cleanup. Starting
            // it with a fresh revision would immediately repopulate the cache.
            if provider == "codex"
                && matches!(&result,Err(message) if message==crate::codex_history::store::CHANGED)
            {
                if let Some(next) = pending.take() {
                    next.deliver(Err(crate::codex_history::store::CHANGED.into()));
                }
            }
            if pending.is_none() {
                if let Ok(scan) = &result {
                    self.diagnostics
                        .insert(provider.clone(), scan.diagnostics.clone());
                } else {
                    self.diagnostics.remove(&provider);
                }
                if self.display.active_provider == provider {
                    match &result {
                        Err(_) => self.display.refresh_failed = true,
                        Ok(scan) => {
                            let limits = scan.stats.rate_limits.as_ref();
                            // Codex quotas come from individual snapshots. Claude's
                            // estimate needs all records to compute remaining usage.
                            let incomplete = scan.diagnostics.failed_files > 0
                                && (limits.is_none() || provider == "claude");
                            if incomplete
                                || scan.stats.error.as_deref() == Some("codexLocalUnavailable")
                            {
                                self.display.refresh_failed = true;
                            } else {
                                self.display.update_usage(&provider, limits);
                            }
                        }
                    }
                }
            }
            current.deliver(result);
        }
        if let Some(batch) = pending {
            return Some(self.start(provider, batch));
        }
        if self.display.active_provider == provider && self.display.is_refreshing {
            self.display.is_refreshing = false;
            self.last_reset = Instant::now();
        }
        None
    }
}

impl TrayUiState {
    pub(super) fn refresh(&self) -> std::sync::MutexGuard<'_, RefreshState> {
        self.refresh
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

// Workers can finish in any order. Only take a snapshot at UI delivery time.
pub(super) fn publish(app: &tauri::AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(state) = handle.try_state::<TrayUiState>() {
            let display = state.refresh().display.clone();
            apply_tray_display(&handle, &display);
        }
    });
}

fn submit(
    app: &tauri::AppHandle,
    provider: Option<String>,
    mode: Mode,
    waiter: Option<Waiter>,
) -> Result<(), String> {
    let state = app
        .try_state::<TrayUiState>()
        .ok_or("Tray state is not initialized.")?;
    let job = state.refresh().enqueue(provider, mode, waiter)?;
    if mode != Mode::Tray {
        state.auto_refresh_notify.notify_one();
    }
    if let Some(job) = job {
        publish(app);
        tauri::async_runtime::spawn(run_worker(app.clone(), job));
    }
    Ok(())
}

async fn run_worker(app: tauri::AppHandle, mut job: Job) {
    loop {
        let state = app.state::<TrayUiState>();
        let cache = state.scan_cache.for_job(job.cancelled);
        let logins = state.codex_logins.clone();
        let Job {
            settings,
            provider,
            mode,
            ..
        } = job;
        let source = provider.clone();
        let result = tauri::async_runtime::spawn_blocking(move || {
            cache.check_cancelled()?;
            providers::read_stats_for_provider(
                &settings,
                &source,
                &cache,
                mode == Mode::Rebuild,
                &logins,
                mode != Mode::Tray,
            )
        })
        .await
        .map_err(|_| "Usage scan was interrupted.".to_string())
        .and_then(|result| result);
        let next = state.refresh().complete(provider, result);
        state.auto_refresh_notify.notify_one();
        publish(&app);
        match next {
            Some(next) => job = next,
            None => return,
        }
    }
}

pub(super) async fn run_stats_scan(
    app: tauri::AppHandle,
    provider: Option<String>,
    force: bool,
) -> Result<Stats, String> {
    let (sender, receiver) = oneshot::channel();
    let mode = if force {
        Mode::Rebuild
    } else {
        Mode::Dashboard
    };
    submit(&app, provider, mode, Some(sender))?;
    receiver
        .await
        .map_err(|_| "Settings changed during refresh.".to_string())?
        .map(Arc::unwrap_or_clone)
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn request_tray_refresh(app: &tauri::AppHandle) {
    let _ = submit(app, None, Mode::Tray, None);
}

fn tray_auto_refresh_delay(settings: &Settings) -> Option<std::time::Duration> {
    if !settings.auto_refresh_enabled {
        return None;
    }
    Some(std::time::Duration::from_secs(
        u64::from(settings.auto_refresh_minutes) * 60,
    ))
}

pub(super) fn start_tray_auto_refresh(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            let Some(state) = app.try_state::<TrayUiState>() else {
                return;
            };
            let deadline = state.refresh().next_deadline();
            let notified = state.auto_refresh_notify.notified();
            let Some(deadline) = deadline else {
                notified.await;
                continue;
            };
            if tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), notified)
                .await
                .is_err()
            {
                let job = state.refresh().due_tray_job(Instant::now());
                if let Some(job) = job {
                    publish(&app);
                    tauri::async_runtime::spawn(run_worker(app.clone(), job));
                }
            }
        }
    });
}

#[cfg(test)]
mod tests;
