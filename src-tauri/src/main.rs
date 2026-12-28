#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(all(feature = "desktop-e2e", not(debug_assertions)))]
compile_error!("The desktop acceptance harness is debug-only.");
mod codex_account_usage;
mod codex_history;
#[cfg(feature = "desktop-e2e")]
mod desktop_e2e;
#[cfg(test)]
use codex_history::{apply_codex_usage_history, capture_codex_session_history, UsageHistory};
#[cfg(target_os = "macos")]
mod macos_tray_menu;
mod persistence;
#[cfg(test)]
mod provider_tests;
mod providers;
mod refresh;
mod scan_cache;
#[cfg(any(windows, target_os = "macos"))]
use refresh::request_tray_refresh;
use refresh::{run_stats_scan, start_tray_auto_refresh, RefreshState};
mod settings;
mod statistics;
#[cfg(test)]
use providers::{
    claude::read_claude_session,
    codex::{apply_codex_account_snapshot, codex_pricing, read_codex_usage_events},
};
use settings::{load_settings, scan_cache_dir, settings_path, usage_history_path, Settings};
#[cfg(test)]
use statistics::thread_usage_total;
use statistics::{build_stats_from_threads, empty_stats};

use std::{env, path::PathBuf, process::Command, sync::Mutex, time::Instant};

#[cfg(any(test, windows, target_os = "linux"))]
use chrono::DateTime;
use chrono::{Local, TimeZone, Utc};
use scan_cache::{cache_source_key, ScanCacheStore, ScanDiagnostics, ScanRequest};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
#[cfg(test)]
use std::fs::{self, File};
#[cfg(test)]
use std::{collections::HashMap, path::Path};
#[cfg(not(target_os = "macos"))]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
use tauri::{
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    Emitter, Manager,
};
#[cfg(any(test, target_os = "windows"))]
use tauri::{PhysicalPosition, PhysicalSize};
#[cfg(any(windows, target_os = "linux"))]
use tauri_plugin_updater::UpdaterExt;

#[cfg(target_os = "windows")]
use windows::Win32::{
    Foundation::{LPARAM, WPARAM},
    UI::WindowsAndMessaging::{CreateIcon, DestroyIcon, SendMessageW, HICON, ICON_BIG, WM_SETICON},
};

#[cfg(any(windows, target_os = "linux"))]
const UPDATE_ENDPOINT: &str =
    "https://github.com/peipeitu/dial/releases/latest/download/latest.json";
const MIN_CHART_DAYS: u32 = 7;
const MAX_CHART_DAYS: u32 = 90;
const CODEX_USD_PER_MILLION_TOKENS: f64 = 1.0;

const TRAY_ID: &str = "ai-usage-status";
const TRAY_STATUS_WINDOW_LABEL: &str = "tray-status";
const TRAY_OPEN_MENU_ID: &str = "tray-open";
const TRAY_QUIT_MENU_ID: &str = "tray-quit";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayLanguage {
    Zh,
    En,
}

#[derive(Clone, Debug, PartialEq)]
struct TrayDisplayState {
    language: TrayLanguage,
    active_provider: String,
    remaining_percent: Option<u8>,
    windows: Vec<RateLimitWindow>,
    theme: String,
    accent_color: String,
    auto_refresh_enabled: bool,
    auto_refresh_minutes: u32,
    is_refreshing: bool,
    refresh_failed: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TrayStatusPayload {
    provider: String,
    provider_label: String,
    remaining_percent: Option<u8>,
    windows: Vec<RateLimitWindow>,
    usage_label: String,
    status_label: String,
    open_label: String,
    language: String,
    theme: String,
    accent_color: String,
}

struct TrayUiState {
    refresh: Mutex<RefreshState>,
    auto_refresh_notify: tokio::sync::Notify,
    scan_cache: ScanCacheStore,
    codex_logins: providers::codex::LoginTracker,
    open_item: MenuItem<tauri::Wry>,
    quit_item: MenuItem<tauri::Wry>,
}

#[cfg(target_os = "windows")]
struct WindowsTaskbarIcon(Mutex<isize>);

#[cfg(target_os = "windows")]
impl WindowsTaskbarIcon {
    fn replace(&self, icon: isize) {
        let mut current = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = std::mem::replace(&mut *current, icon);
        if previous != 0 {
            let _ = unsafe { DestroyIcon(HICON(previous as _)) };
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for WindowsTaskbarIcon {
    fn drop(&mut self) {
        let icon = self
            .0
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *icon != 0 {
            let _ = unsafe { DestroyIcon(HICON(*icon as _)) };
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    display_name: String,
    initials: String,
    plan_type: Option<String>,
    plan_label: String,
    plan_monthly_usd: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChartSettings {
    chart_days: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInfo {
    supported: bool,
    available: bool,
    current_version: String,
    version: Option<String>,
    notes: Option<String>,
    published_at: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Pricing {
    label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    checked_at: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Featured {
    today_tokens: u64,
    today_cost: f64,
    period_cost: f64,
    period_tokens: u64,
    latest_token_usage: u64,
    cost_available: bool,
    cost_estimated_from_token_events: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Totals {
    threads: usize,
    active_threads: usize,
    archived_threads: usize,
    total_tokens: u64,
    updated_this_week: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DailyPoint {
    date: String,
    label: String,
    threads: u64,
    tokens: u64,
    cost: f64,
}

#[derive(Clone, Debug, Serialize)]
struct RankItem {
    name: String,
    value: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LatestThread {
    id: String,
    title: String,
    model: String,
    source: String,
    tokens_used: u64,
    updated_at: Option<String>,
    cwd: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct RateLimitWindow {
    id: String,
    label: String,
    used_percent: f64,
    remaining_percent: f64,
    window_minutes: u64,
    resets_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct RateLimits {
    updated_at: Option<String>,
    limit_id: Option<String>,
    limit_name: Option<String>,
    plan_type: Option<String>,
    reached_type: Option<String>,
    windows: Vec<RateLimitWindow>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RateLimitHistoryPoint {
    timestamp: String,
    used_percent: f64,
    remaining_percent: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RateLimitHistorySeries {
    id: String,
    label: String,
    window_minutes: u64,
    #[serde(deserialize_with = "crate::codex_history::object_list")]
    points: Vec<RateLimitHistoryPoint>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ActivityWindow {
    id: String,
    label: String,
    count: u64,
    window_minutes: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ActivitySummary {
    updated_at: Option<String>,
    windows: Vec<ActivityWindow>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Stats {
    generated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    account: Account,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_usage: Option<codex_account_usage::AccountUsage>,
    settings: ChartSettings,
    #[serde(skip_serializing_if = "Option::is_none")]
    pricing: Option<Pricing>,
    featured: Featured,
    rate_limits: Option<RateLimits>,
    rate_limit_history: Vec<RateLimitHistorySeries>,
    activity: Option<ActivitySummary>,
    totals: Totals,
    daily_series: Vec<DailyPoint>,
    models: Vec<RankItem>,
    sources: Vec<RankItem>,
    workspaces: Vec<RankItem>,
    latest_threads: Vec<LatestThread>,
    paths: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Thread {
    id: String,
    title: String,
    source: String,
    model: String,
    cwd: String,
    archived: bool,
    tokens_used: u64,
    created_at_ms: i64,
    updated_at_ms: i64,
    rollout_path: String,
    usage_events: Vec<UsageEvent>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct UsageEvent {
    thread_id: String,
    timestamp_ms: i64,
    model: String,
    total_tokens: u64,
    plan_type: Option<String>,
    rate_limits: Option<RateLimits>,
}

struct StatsScanResult {
    stats: Stats,
    diagnostics: ScanDiagnostics,
}

fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn scan_request(
    provider: &str,
    parser_version: &str,
    roots: &[PathBuf],
    files: Vec<PathBuf>,
    force: bool,
) -> ScanRequest {
    ScanRequest {
        provider: provider.to_string(),
        parser_version: parser_version.to_string(),
        source_key: cache_source_key(roots),
        cache_path: scan_cache_dir().join(format!("{provider}.json")),
        files,
        force,
    }
}

fn finish_scan(
    provider: &str,
    started_at: Instant,
    mut stats: Stats,
    mut diagnostics: ScanDiagnostics,
) -> StatsScanResult {
    if diagnostics.failed_files > 0 && stats.error.is_none() {
        stats.error = Some("localScanIncomplete".into());
    }
    diagnostics.provider = provider.to_string();
    diagnostics.elapsed_ms = started_at
        .elapsed()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX);
    diagnostics.record();
    StatsScanResult { stats, diagnostics }
}

fn current_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[cfg(any(windows, target_os = "linux"))]
fn updater_public_key() -> Option<&'static str> {
    #[cfg(debug_assertions)]
    {
        None
    }

    #[cfg(not(debug_assertions))]
    {
        option_env!("AI_USAGE_UPDATER_PUBLIC_KEY").and_then(|key| {
            let key = key.trim();
            if key.is_empty() {
                None
            } else {
                Some(key)
            }
        })
    }
}

fn unsupported_update_info() -> UpdateInfo {
    UpdateInfo {
        supported: false,
        available: false,
        current_version: current_app_version(),
        version: None,
        notes: None,
        published_at: None,
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn updater_published_at(date: time::OffsetDateTime) -> Option<String> {
    DateTime::<Utc>::from_timestamp(date.unix_timestamp(), date.nanosecond())
        .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

fn provider_label(provider: &str) -> &'static str {
    match provider {
        "claude" => "Claude Code",
        "copilot" => "GitHub Copilot",
        "cursor" => "Cursor",
        "chatgpt" => "ChatGPT",
        _ => "Codex",
    }
}

fn tray_language(language: &str) -> TrayLanguage {
    let language = if language == "auto" {
        env::var("LANG").unwrap_or_default()
    } else {
        language.to_string()
    };
    if language.to_lowercase().starts_with("zh") {
        TrayLanguage::Zh
    } else {
        TrayLanguage::En
    }
}

fn tray_menu_labels(language: TrayLanguage) -> (&'static str, &'static str) {
    match language {
        TrayLanguage::Zh => ("打开 Dial", "退出"),
        TrayLanguage::En => ("Open Dial", "Quit"),
    }
}

impl TrayDisplayState {
    fn update_usage(&mut self, provider: &str, rate_limits: Option<&RateLimits>) -> bool {
        if self.active_provider != provider {
            return false;
        }
        self.remaining_percent = tray_remaining_percent(rate_limits);
        self.windows = rate_limits
            .map(|limits| {
                limits
                    .windows
                    .iter()
                    .filter(|window| is_available_rate_limit_window(window))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        self.refresh_failed = false;
        true
    }
}

fn tray_provider_label(display: &TrayDisplayState) -> &'static str {
    if display.active_provider == "codex" && display.remaining_percent.is_some() {
        return match display.language {
            TrayLanguage::Zh => "Codex · 本地快照",
            TrayLanguage::En => "Codex · Local snapshot",
        };
    }
    // Claude's rolling windows are inferred from local events and preset limits.
    if display.active_provider == "claude" && !display.windows.is_empty() {
        return match display.language {
            TrayLanguage::Zh => "Claude Code · 本地估算",
            TrayLanguage::En => "Claude Code · Estimate",
        };
    }
    provider_label(&display.active_provider)
}

fn tray_tooltip(display: &TrayDisplayState) -> String {
    let provider = tray_provider_label(display);
    match (display.language, display.remaining_percent) {
        (TrayLanguage::Zh, Some(percent)) => {
            format!("Dial · {provider} · 剩余 {percent}%")
        }
        (TrayLanguage::En, Some(percent)) => {
            format!("Dial · {provider} · {percent}% remaining")
        }
        (_, None) => format!("Dial · {provider}"),
    }
}

fn tray_remaining_percent(rate_limits: Option<&RateLimits>) -> Option<u8> {
    let windows = &rate_limits?.windows;
    let window = windows
        .iter()
        .filter(|window| is_available_rate_limit_window(window))
        .find(|window| window.id == "primary")
        .or_else(|| {
            windows
                .iter()
                .find(|window| is_available_rate_limit_window(window))
        })?;
    Some(window.remaining_percent.clamp(0.0, 100.0).round() as u8)
}

fn is_available_rate_limit_window(window: &RateLimitWindow) -> bool {
    window.window_minutes > 0
        && window.used_percent.is_finite()
        && window.remaining_percent.is_finite()
}

fn tray_status_payload(display: &TrayDisplayState) -> TrayStatusPayload {
    let (usage_label, open_label, language) = match display.language {
        TrayLanguage::Zh => ("剩余用量", "打开详情", "zh-CN"),
        TrayLanguage::En => ("Remaining usage", "Open details", "en"),
    };
    let status_label = match display.language {
        TrayLanguage::Zh if display.is_refreshing => "正在更新...".to_string(),
        TrayLanguage::En if display.is_refreshing => "Updating...".to_string(),
        TrayLanguage::Zh if display.refresh_failed => "更新失败".to_string(),
        TrayLanguage::En if display.refresh_failed => "Update failed".to_string(),
        TrayLanguage::Zh if display.remaining_percent.is_none() => "暂无可用数据".to_string(),
        TrayLanguage::En if display.remaining_percent.is_none() => "Usage unavailable".to_string(),
        TrayLanguage::Zh if display.auto_refresh_enabled => {
            format!("每 {} 分钟更新", display.auto_refresh_minutes)
        }
        TrayLanguage::En if display.auto_refresh_enabled => {
            format!("Updates every {} min", display.auto_refresh_minutes)
        }
        TrayLanguage::Zh => "自动更新已关闭".to_string(),
        TrayLanguage::En => "Auto refresh is off".to_string(),
    };

    TrayStatusPayload {
        provider: display.active_provider.clone(),
        provider_label: tray_provider_label(display).to_string(),
        remaining_percent: display.remaining_percent,
        windows: display.windows.clone(),
        usage_label: usage_label.to_string(),
        status_label,
        open_label: open_label.to_string(),
        language: language.to_string(),
        theme: display.theme.clone(),
        accent_color: display.accent_color.clone(),
    }
}

#[cfg(any(test, target_os = "windows"))]
fn tray_status_window_position(
    tray_position: PhysicalPosition<f64>,
    tray_size: PhysicalSize<u32>,
    window_size: PhysicalSize<u32>,
    monitor_position: PhysicalPosition<i32>,
    monitor_size: PhysicalSize<u32>,
) -> PhysicalPosition<i32> {
    const MARGIN: f64 = 8.0;

    let monitor_left = f64::from(monitor_position.x);
    let monitor_top = f64::from(monitor_position.y);
    let monitor_right = monitor_left + f64::from(monitor_size.width);
    let monitor_bottom = monitor_top + f64::from(monitor_size.height);
    let tray_center_x = tray_position.x + f64::from(tray_size.width) / 2.0;
    let tray_center_y = tray_position.y + f64::from(tray_size.height) / 2.0;
    let window_width = f64::from(window_size.width);
    let window_height = f64::from(window_size.height);
    let distances = [
        tray_center_y - monitor_top,
        monitor_right - tray_center_x,
        monitor_bottom - tray_center_y,
        tray_center_x - monitor_left,
    ];
    let nearest_edge = distances
        .iter()
        .enumerate()
        .min_by(|left, right| left.1.total_cmp(right.1))
        .map(|(index, _)| index)
        .unwrap_or(2);

    let (x, y) = match nearest_edge {
        0 => (
            tray_center_x - window_width / 2.0,
            tray_position.y + f64::from(tray_size.height) + MARGIN,
        ),
        1 => (
            tray_position.x - window_width - MARGIN,
            tray_center_y - window_height / 2.0,
        ),
        3 => (
            tray_position.x + f64::from(tray_size.width) + MARGIN,
            tray_center_y - window_height / 2.0,
        ),
        _ => (
            tray_center_x - window_width / 2.0,
            tray_position.y - window_height - MARGIN,
        ),
    };
    let min_x = monitor_left + MARGIN;
    let min_y = monitor_top + MARGIN;
    let max_x = (monitor_right - window_width - MARGIN).max(min_x);
    let max_y = (monitor_bottom - window_height - MARGIN).max(min_y);

    PhysicalPosition::new(
        x.clamp(min_x, max_x).round() as i32,
        y.clamp(min_y, max_y).round() as i32,
    )
}

fn emit_tray_status(app: &tauri::AppHandle, display: &TrayDisplayState) {
    let _ = app.emit_to(
        TRAY_STATUS_WINDOW_LABEL,
        "tray-status-updated",
        tray_status_payload(display),
    );
}

fn apply_tray_display(app: &tauri::AppHandle, display: &TrayDisplayState) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };

    #[cfg(not(target_os = "windows"))]
    {
        let title = display
            .remaining_percent
            .map(|percent| format!("{percent}%"))
            .unwrap_or_else(|| "--%".to_string());
        let _ = tray.set_title(Some(title));
    }
    let _ = tray.set_tooltip(Some(tray_tooltip(display)));
    emit_tray_status(app, display);
}

fn show_main_window(app: &tauri::AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    #[cfg(target_os = "macos")]
    if let Err(error) = app.set_activation_policy(tauri::ActivationPolicy::Regular) {
        eprintln!("failed to restore macOS Dock icon: {error}");
    }
    if matches!(window.is_visible(), Ok(false)) {
        let _ = app.emit_to("main", "dial-main-restored", ());
    }
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
}

#[tauri::command]
fn get_tray_status(app: tauri::AppHandle) -> Result<TrayStatusPayload, String> {
    let state = app
        .try_state::<TrayUiState>()
        .ok_or_else(|| "tray state is not initialized".to_string())?;
    let refresh = state.refresh();
    Ok(tray_status_payload(&refresh.display))
}

#[tauri::command]
fn open_main_window(app: tauri::AppHandle) {
    if let Some(window) = app.get_webview_window(TRAY_STATUS_WINDOW_LABEL) {
        let _ = window.hide();
    }
    show_main_window(&app);
}

#[cfg(target_os = "windows")]
fn toggle_tray_status_window(
    app: &tauri::AppHandle,
    tray_position: PhysicalPosition<f64>,
    tray_size: PhysicalSize<u32>,
) {
    let Some(window) = app.get_webview_window(TRAY_STATUS_WINDOW_LABEL) else {
        return;
    };
    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
        return;
    }

    let tray_center_x = tray_position.x + f64::from(tray_size.width) / 2.0;
    let tray_center_y = tray_position.y + f64::from(tray_size.height) / 2.0;
    if let Ok(Some(monitor)) = app.monitor_from_point(tray_center_x, tray_center_y) {
        let window_size = window
            .outer_size()
            .unwrap_or_else(|_| PhysicalSize::new(360, 320));
        let position = tray_status_window_position(
            tray_position,
            tray_size,
            window_size,
            *monitor.position(),
            *monitor.size(),
        );
        let _ = window.set_position(position);
    }

    if let Some(state) = app.try_state::<TrayUiState>() {
        let display = state.refresh().display.clone();
        emit_tray_status(app, &display);
    }
    let _ = window.show();
    let _ = window.set_focus();
    request_tray_refresh(app);
}

#[cfg(any(test, target_os = "windows"))]
fn windows_icon_size(base_size: u32, scale_factor: f64) -> u32 {
    const SIZES: [u32; 15] = [16, 20, 24, 28, 32, 36, 40, 48, 56, 64, 72, 80, 96, 112, 128];
    let target = (f64::from(base_size) * scale_factor.clamp(1.0, 4.0)).round() as u32;

    SIZES
        .into_iter()
        .min_by_key(|size| size.abs_diff(target))
        .unwrap_or(base_size)
}

#[cfg(target_os = "windows")]
fn windows_icon(size: u32) -> Result<tauri::image::Image<'static>, Box<dyn std::error::Error>> {
    let bytes: &'static [u8] = match size {
        20 => include_bytes!("../../build/icons/20x20.png"),
        24 => include_bytes!("../../build/icons/24x24.png"),
        28 => include_bytes!("../../build/icons/28x28.png"),
        32 => include_bytes!("../../build/icons/32x32.png"),
        36 => include_bytes!("../../build/icons/36x36.png"),
        40 => include_bytes!("../../build/icons/40x40.png"),
        48 => include_bytes!("../../build/icons/48x48.png"),
        56 => include_bytes!("../../build/icons/56x56.png"),
        64 => include_bytes!("../../build/icons/64x64.png"),
        72 => include_bytes!("../../build/icons/72x72.png"),
        80 => include_bytes!("../../build/icons/80x80.png"),
        96 => include_bytes!("../../build/icons/96x96.png"),
        112 => include_bytes!("../../build/icons/112x112.png"),
        128 => include_bytes!("../../build/icons/128x128.png"),
        _ => include_bytes!("../../build/icons/16x16.png"),
    };
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info()?;
    let mut rgba = vec![0; reader.output_buffer_size()];
    let output = reader.next_frame(&mut rgba)?;
    if output.color_type != png::ColorType::Rgba || output.bit_depth != png::BitDepth::Eight {
        return Err("Windows icon must be an 8-bit RGBA PNG".into());
    }
    rgba.truncate(output.buffer_size());

    Ok(tauri::image::Image::new_owned(
        rgba,
        output.width,
        output.height,
    ))
}

#[cfg(target_os = "windows")]
fn set_windows_taskbar_icon(
    window: &tauri::WebviewWindow,
    image: &tauri::image::Image<'_>,
) -> Result<isize, Box<dyn std::error::Error>> {
    let mut bgra = image.rgba().to_vec();
    let mut and_mask = Vec::with_capacity(bgra.len() / 4);
    for pixel in bgra.as_chunks_mut::<4>().0 {
        and_mask.push(pixel[3].wrapping_sub(u8::MAX));
        pixel.swap(0, 2);
    }

    let icon = unsafe {
        CreateIcon(
            None,
            image.width() as i32,
            image.height() as i32,
            1,
            32,
            and_mask.as_ptr(),
            bgra.as_ptr(),
        )
    }?;
    let hwnd = window.hwnd()?;
    unsafe {
        SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(icon.0 as isize)),
        );
    }

    Ok(icon.0 as isize)
}

#[cfg(target_os = "windows")]
fn refresh_windows_window_icons(
    window: &tauri::WebviewWindow,
    scale_factor: f64,
) -> Result<(), Box<dyn std::error::Error>> {
    window.set_icon(windows_icon(windows_icon_size(16, scale_factor))?)?;
    let taskbar_icon = windows_icon(windows_icon_size(32, scale_factor))?;
    let taskbar_icon = set_windows_taskbar_icon(window, &taskbar_icon)?;
    let Some(state) = window.app_handle().try_state::<WindowsTaskbarIcon>() else {
        let _ = unsafe { DestroyIcon(HICON(taskbar_icon as _)) };
        return Err("Windows taskbar icon is not initialized".into());
    };
    state.replace(taskbar_icon);

    if let Ok(Some(monitor)) = window.app_handle().primary_monitor() {
        if let Some(tray) = window.app_handle().tray_by_id(TRAY_ID) {
            tray.set_icon(Some(windows_icon(windows_icon_size(
                16,
                monitor.scale_factor(),
            ))?))?;
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn paint_tray_icon_disc(rgba: &mut [u8], center_x: i32, center_y: i32, radius: i32) {
    const SIZE: i32 = 32;
    for y in (center_y - radius)..=(center_y + radius) {
        for x in (center_x - radius)..=(center_x + radius) {
            if x < 0
                || y < 0
                || x >= SIZE
                || y >= SIZE
                || (x - center_x).pow(2) + (y - center_y).pow(2) > radius.pow(2)
            {
                continue;
            }
            let pixel = (y as usize * SIZE as usize + x as usize) * 4;
            rgba[pixel + 3] = u8::MAX;
        }
    }
}

#[cfg(target_os = "macos")]
fn paint_tray_icon_segment(rgba: &mut [u8], start: (i32, i32), end: (i32, i32)) {
    let steps = (end.0 - start.0).abs().max((end.1 - start.1).abs());
    for step in 0..=steps {
        let x = start.0 + (end.0 - start.0) * step / steps;
        let y = start.1 + (end.1 - start.1) * step / steps;
        paint_tray_icon_disc(rgba, x, y, 1);
    }
}

#[cfg(target_os = "macos")]
fn paint_tray_icon_arc(
    rgba: &mut [u8],
    center: (i32, i32),
    radius: f32,
    start_degrees: f32,
    end_degrees: f32,
) {
    let sweep = (end_degrees - start_degrees).abs();
    let steps = ((sweep / 360.0 * 96.0).ceil() as i32).max(1);
    for step in 0..=steps {
        let progress = step as f32 / steps as f32;
        let angle = (start_degrees + (end_degrees - start_degrees) * progress).to_radians();
        let x = center.0 + (radius * angle.cos()).round() as i32;
        let y = center.1 + (radius * angle.sin()).round() as i32;
        paint_tray_icon_disc(rgba, x, y, 1);
    }
}

#[cfg(target_os = "macos")]
fn tray_template_icon() -> tauri::image::Image<'static> {
    const SIZE: usize = 32;
    let mut rgba = vec![0_u8; SIZE * SIZE * 4];

    for (start_degrees, end_degrees) in [(150.0, 210.0), (232.0, 308.0), (330.0, 390.0)] {
        paint_tray_icon_arc(&mut rgba, (16, 18), 11.0, start_degrees, end_degrees);
    }

    paint_tray_icon_segment(&mut rgba, (16, 19), (22, 13));
    paint_tray_icon_disc(&mut rgba, 16, 19, 2);

    tauri::image::Image::new_owned(rgba, SIZE as u32, SIZE as u32)
}

fn handle_run_event(app: &tauri::AppHandle, event: tauri::RunEvent) {
    #[cfg(target_os = "macos")]
    if matches!(event, tauri::RunEvent::Reopen { .. }) {
        show_main_window(app);
    }

    #[cfg(not(target_os = "macos"))]
    let _ = (app, event);
}

#[cfg(target_os = "windows")]
fn create_tray_status_window(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    if app.get_webview_window(TRAY_STATUS_WINDOW_LABEL).is_some() {
        return Ok(());
    }

    let builder = tauri::WebviewWindowBuilder::new(
        app,
        TRAY_STATUS_WINDOW_LABEL,
        tauri::WebviewUrl::App("tray.html".into()),
    )
    .title("Dial Status")
    .inner_size(360.0, 320.0)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .closable(false)
    .decorations(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .visible(false)
    .shadow(true);
    #[cfg(target_os = "windows")]
    let builder = builder.transparent(true);
    builder.build()?;
    Ok(())
}

fn setup_tray(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "windows")]
    create_tray_status_window(app)?;

    let settings = load_settings();
    let language = tray_language(&settings.language);
    let (open_label, quit_label) = tray_menu_labels(language);
    let open = MenuItem::with_id(app, TRAY_OPEN_MENU_ID, open_label, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, TRAY_QUIT_MENU_ID, quit_label, true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &quit])?;

    let mut tray = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .title("--%")
        .tooltip("Dial")
        .on_menu_event(|app, event| match event.id().as_ref() {
            TRAY_OPEN_MENU_ID => show_main_window(app),
            TRAY_QUIT_MENU_ID => app.exit(0),
            _ => {}
        });
    #[cfg(not(target_os = "macos"))]
    {
        tray = tray.on_tray_icon_event(|tray, event| {
            #[cfg(target_os = "windows")]
            if let TrayIconEvent::Click {
                rect,
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let scale_factor = tray
                    .app_handle()
                    .get_webview_window(TRAY_STATUS_WINDOW_LABEL)
                    .and_then(|window| window.scale_factor().ok())
                    .unwrap_or(1.0);
                toggle_tray_status_window(
                    tray.app_handle(),
                    rect.position.to_physical(scale_factor),
                    rect.size.to_physical(scale_factor),
                );
            }

            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });
    }

    #[cfg(target_os = "macos")]
    {
        tray = tray.icon(tray_template_icon()).icon_as_template(true);
    }
    #[cfg(target_os = "windows")]
    {
        let tray_scale_factor = app
            .primary_monitor()?
            .map(|monitor| monitor.scale_factor())
            .unwrap_or(1.0);
        tray = tray.icon(windows_icon(windows_icon_size(16, tray_scale_factor))?);
        if let Some(window) = app.get_webview_window("main") {
            let window_scale_factor = window.scale_factor().unwrap_or(tray_scale_factor);
            window.set_icon(windows_icon(windows_icon_size(16, window_scale_factor))?)?;
            let taskbar_icon = windows_icon(windows_icon_size(32, window_scale_factor))?;
            let taskbar_icon = set_windows_taskbar_icon(&window, &taskbar_icon)?;
            if !app.manage(WindowsTaskbarIcon(Mutex::new(taskbar_icon))) {
                return Err("Windows taskbar icon is already initialized".into());
            }
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(icon) = app.default_window_icon().cloned() {
        tray = tray.icon(icon);
    }
    tray.build(app)?;
    let display = TrayDisplayState {
        language,
        active_provider: settings.active_provider.clone(),
        remaining_percent: None,
        windows: Vec::new(),
        theme: settings.theme.clone(),
        accent_color: settings.accent_color.clone(),
        auto_refresh_enabled: settings.auto_refresh_enabled,
        auto_refresh_minutes: settings.auto_refresh_minutes,
        is_refreshing: false,
        refresh_failed: false,
    };
    let initial_display = display.clone();
    if !app.manage(TrayUiState {
        refresh: Mutex::new(RefreshState::new(settings, display)),
        auto_refresh_notify: tokio::sync::Notify::new(),
        scan_cache: ScanCacheStore::default(),
        codex_logins: Default::default(),
        open_item: open,
        quit_item: quit,
    }) {
        return Err("tray state is already initialized".into());
    }
    #[cfg(target_os = "macos")]
    macos_tray_menu::install(app.handle())?;
    apply_tray_display(app.handle(), &initial_display);
    start_tray_auto_refresh(app.handle().clone());
    refresh::privacy::start(app.handle().clone());
    Ok(())
}

#[tauri::command]
fn sync_tray_language(app: tauri::AppHandle, language: String) -> Result<(), String> {
    let language = tray_language(&language);
    let Some(state) = app.try_state::<TrayUiState>() else {
        return Err("tray state is not initialized".to_string());
    };
    let (open_label, quit_label) = tray_menu_labels(language);
    state
        .open_item
        .set_text(open_label)
        .map_err(|error| error.to_string())?;
    state
        .quit_item
        .set_text(quit_label)
        .map_err(|error| error.to_string())?;
    state.refresh().display.language = language;
    refresh::publish(&app);
    Ok(())
}

#[tauri::command]
fn get_settings(state: tauri::State<'_, TrayUiState>) -> Settings {
    state.refresh().settings.clone()
}

#[tauri::command]
async fn update_settings(
    app: tauri::AppHandle,
    settings: Settings,
    base: Option<Settings>,
) -> Result<Settings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<TrayUiState>();
        let saved = settings::update(&settings_path(), settings, base.as_ref(), |saved| {
            if state.refresh().configure(saved) {
                state.auto_refresh_notify.notify_one();
            }
        })?;
        refresh::publish(&app);
        Ok(saved)
    })
    .await
    .map_err(|err| err.to_string())?
}

#[tauri::command]
async fn get_stats(app: tauri::AppHandle, provider: Option<String>) -> Result<Stats, String> {
    run_stats_scan(app, provider, false).await
}

#[tauri::command]
async fn rebuild_stats_cache(
    app: tauri::AppHandle,
    provider: Option<String>,
) -> Result<Stats, String> {
    run_stats_scan(app, provider, true).await
}

#[tauri::command]
fn get_scan_diagnostics(state: tauri::State<'_, TrayUiState>) -> Vec<ScanDiagnostics> {
    state.refresh().diagnostics()
}

#[tauri::command]
async fn choose_home(provider: String) -> Result<Option<String>, String> {
    let title = match provider.as_str() {
        "claude" => "Select Claude Code data directory",
        "copilot" => "Select GitHub Copilot data directory",
        "cursor" => "Select Cursor data directory",
        "chatgpt" => "Select ChatGPT data directory",
        "codex" => "Select Codex data directory",
        _ => return Err("Unknown provider.".into()),
    };

    Ok(rfd::AsyncFileDialog::new()
        .set_title(title)
        .pick_folder()
        .await
        .map(|folder| folder.path().to_string_lossy().into_owned()))
}

#[tauri::command]
fn start_window_drag(window: tauri::Window) -> Result<(), String> {
    window.start_dragging().map_err(|error| error.to_string())
}

#[tauri::command]
fn open_external(url: String) -> Result<(), String> {
    let allowed_urls = [
        "https://github.com/peipeitu/dial",
        "https://github.com/peipeitu/dial/issues",
    ];

    if !allowed_urls.contains(&url.as_str()) {
        return Err("URL is not allowed".to_string());
    }

    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg(&url).status();

    #[cfg(target_os = "windows")]
    let status = Command::new("cmd").args(["/C", "start", "", &url]).status();

    #[cfg(all(unix, not(target_os = "macos")))]
    let status = Command::new("xdg-open").arg(&url).status();

    status
        .map_err(|error| error.to_string())
        .and_then(|status| {
            status
                .success()
                .then_some(())
                .ok_or_else(|| "Unable to open URL".to_string())
        })
}

#[tauri::command]
async fn check_update(app: tauri::AppHandle) -> Result<UpdateInfo, String> {
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = app;
        Ok(unsupported_update_info())
    }

    #[cfg(any(windows, target_os = "linux"))]
    {
        let Some(pubkey) = updater_public_key() else {
            return Ok(unsupported_update_info());
        };
        let endpoint = url::Url::parse(UPDATE_ENDPOINT).map_err(|error| error.to_string())?;
        let updater = app
            .updater_builder()
            .pubkey(pubkey)
            .endpoints(vec![endpoint])
            .map_err(|error| error.to_string())?
            .build()
            .map_err(|error| error.to_string())?;

        match updater.check().await.map_err(|error| error.to_string())? {
            Some(update) => Ok(UpdateInfo {
                supported: true,
                available: true,
                current_version: update.current_version,
                version: Some(update.version),
                notes: update.body,
                published_at: update.date.and_then(updater_published_at),
            }),
            None => Ok(UpdateInfo {
                supported: true,
                available: false,
                current_version: current_app_version(),
                version: None,
                notes: None,
                published_at: None,
            }),
        }
    }
}

#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = app;
        Err("Automatic updates are not supported on this platform.".to_string())
    }

    #[cfg(any(windows, target_os = "linux"))]
    {
        let Some(pubkey) = updater_public_key() else {
            return Err("Updater public key is not configured.".to_string());
        };
        let endpoint = url::Url::parse(UPDATE_ENDPOINT).map_err(|error| error.to_string())?;
        let updater = app
            .updater_builder()
            .pubkey(pubkey)
            .endpoints(vec![endpoint])
            .map_err(|error| error.to_string())?
            .build()
            .map_err(|error| error.to_string())?;

        let Some(update) = updater.check().await.map_err(|error| error.to_string())? else {
            return Ok(());
        };

        update
            .download_and_install(|_, _| {}, || {})
            .await
            .map_err(|error| error.to_string())?;
        app.restart();
    }
}

fn iso_now() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn iso_from_ms(ms: i64) -> Option<String> {
    Utc.timestamp_millis_opt(ms)
        .single()
        .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

fn local_date_key(ms: i64) -> Option<String> {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|date| date.format("%Y-%m-%d").to_string())
}

fn format_plan_type(plan_type: Option<&str>) -> String {
    let Some(plan_type) = plan_type else {
        return "Codex".to_string();
    };

    let normalized = plan_type.trim().to_lowercase();
    if normalized == "prolite" {
        return "Pro".to_string();
    }

    let mut chars = normalized.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => "Codex".to_string(),
    }
}

fn plan_monthly_usd(plan_type: Option<&str>) -> Option<f64> {
    match plan_type.unwrap_or("").trim().to_lowercase().as_str() {
        "free" => Some(0.0),
        "go" => Some(8.0),
        "plus" => Some(20.0),
        "pro" | "prolite" => Some(100.0),
        "business" | "team" => Some(20.0),
        _ => None,
    }
}

fn initials_from_name(name: &str, fallback: &str) -> String {
    let initials: String = name
        .split_whitespace()
        .filter_map(|part| part.chars().next())
        .take(2)
        .flat_map(|character| character.to_uppercase())
        .collect();

    if initials.is_empty() {
        fallback.to_string()
    } else {
        initials
    }
}

fn rate_limit_window_label(minutes: u64) -> String {
    if minutes == 300 {
        "5 小时".to_string()
    } else if minutes == 10080 {
        "1 周".to_string()
    } else if minutes >= 10080 && minutes.is_multiple_of(10080) {
        format!("{} 周", minutes / 10080)
    } else if minutes >= 1440 && minutes.is_multiple_of(1440) {
        format!("{} 天", minutes / 1440)
    } else if minutes >= 60 && minutes.is_multiple_of(60) {
        format!("{} 小时", minutes / 60)
    } else {
        format!("{minutes} 分钟")
    }
}

fn main() {
    #[cfg(feature = "desktop-e2e")]
    desktop_e2e::prepare();
    let builder = tauri::Builder::default();
    #[cfg(feature = "desktop-e2e")]
    let builder = builder.on_page_load(desktop_e2e::start);

    #[cfg(any(windows, target_os = "linux"))]
    let builder = {
        let mut builder = builder;
        if let Some(pubkey) = updater_public_key() {
            builder = builder.plugin(tauri_plugin_updater::Builder::new().pubkey(pubkey).build());
        }
        builder
    };

    let app = builder
        .setup(setup_tray)
        .on_window_event(|window, event| {
            if window.label() == TRAY_STATUS_WINDOW_LABEL {
                match event {
                    tauri::WindowEvent::Focused(false) => {
                        let _ = window.hide();
                    }
                    tauri::WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                    _ => {}
                }
                return;
            }
            if window.label() != "main" {
                return;
            }
            #[cfg(target_os = "windows")]
            if let tauri::WindowEvent::ScaleFactorChanged { scale_factor, .. } = event {
                if let Some(webview_window) = window.app_handle().get_webview_window("main") {
                    if let Err(error) = refresh_windows_window_icons(&webview_window, *scale_factor)
                    {
                        eprintln!("failed to refresh Windows window icons: {error}");
                    }
                }
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                if let Err(error) = window.hide() {
                    eprintln!("failed to hide main window: {error}");
                    return;
                }
                refresh::privacy::suspend(window.app_handle());
                let _ = window.app_handle().emit_to("main", "dial-main-hidden", ());
                #[cfg(target_os = "macos")]
                if let Err(error) = window
                    .app_handle()
                    .set_activation_policy(tauri::ActivationPolicy::Accessory)
                {
                    eprintln!("failed to hide macOS Dock icon: {error}");
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            #[cfg(feature = "desktop-e2e")]
            desktop_e2e::desktop_step,
            get_settings,
            update_settings,
            sync_tray_language,
            get_tray_status,
            open_main_window,
            get_stats,
            rebuild_stats_cache,
            get_scan_diagnostics,
            refresh::privacy::read_history_inventory,
            refresh::privacy::diagnose_history,
            refresh::privacy::recover_history,
            refresh::privacy::switch_history_storage,
            refresh::privacy::preview_account_history,
            refresh::privacy::apply_account_history,
            refresh::privacy::check_context,
            choose_home,
            start_window_drag,
            open_external,
            check_update,
            install_update
        ])
        .build(tauri::generate_context!())
        .expect("error while building Dial");
    app.run(handle_run_event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    static TEST_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    pub(super) fn test_account() -> Account {
        Account {
            display_name: "Codex".to_string(),
            initials: "CD".to_string(),
            plan_type: None,
            plan_label: "Codex".to_string(),
            plan_monthly_usd: None,
        }
    }

    fn test_rate_limit_window(id: &str, remaining_percent: f64) -> RateLimitWindow {
        RateLimitWindow {
            id: id.to_string(),
            label: id.to_string(),
            used_percent: 100.0 - remaining_percent,
            remaining_percent,
            window_minutes: 300,
            resets_at: None,
        }
    }

    pub(super) fn test_rate_limits(limit_id: Option<&str>, remaining_percent: f64) -> RateLimits {
        RateLimits {
            updated_at: None,
            limit_id: limit_id.map(str::to_string),
            limit_name: None,
            plan_type: Some("pro".to_string()),
            reached_type: None,
            windows: vec![test_rate_limit_window("primary", remaining_percent)],
        }
    }

    pub(super) fn test_tray_display() -> TrayDisplayState {
        TrayDisplayState {
            language: TrayLanguage::Zh,
            active_provider: "codex".to_string(),
            remaining_percent: Some(50),
            windows: Vec::new(),
            theme: "system".to_string(),
            accent_color: "blue".to_string(),
            auto_refresh_enabled: false,
            auto_refresh_minutes: 30,
            is_refreshing: false,
            refresh_failed: false,
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn updater_timestamp_uses_browser_compatible_rfc3339() {
        let date = time::OffsetDateTime::from_unix_timestamp(0).unwrap();

        assert_eq!(
            updater_published_at(date).as_deref(),
            Some("1970-01-01T00:00:00.000Z")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn tray_template_icon_is_square_with_transparent_background() {
        let icon = tray_template_icon();
        let alpha = icon.rgba().iter().skip(3).step_by(4).copied();

        assert_eq!(icon.width(), 32);
        assert_eq!(icon.height(), 32);
        assert!(alpha.clone().any(|value| value == 0));
        assert!(alpha.clone().any(|value| value == u8::MAX));
        assert_eq!(icon.rgba()[3], 0);
        assert_eq!(icon.rgba()[(2 * 32 + 16) * 4 + 3], 0);
        assert_eq!(icon.rgba()[(7 * 32 + 16) * 4 + 3], u8::MAX);
        assert_eq!(icon.rgba()[(19 * 32 + 16) * 4 + 3], u8::MAX);
    }

    #[test]
    fn tray_status_payload_follows_selected_language() {
        let mut display = test_tray_display();
        display.remaining_percent = Some(98);

        let payload = tray_status_payload(&display);
        assert_eq!(payload.provider_label, "Codex · 本地快照");
        assert_eq!(payload.remaining_percent, Some(98));
        assert_eq!(payload.usage_label, "剩余用量");
        assert_eq!(payload.open_label, "打开详情");
        assert_eq!(payload.status_label, "自动更新已关闭");
        assert_eq!(payload.theme, "system");

        display.language = TrayLanguage::En;
        display.auto_refresh_enabled = true;
        display.auto_refresh_minutes = 12;
        let payload = tray_status_payload(&display);
        assert_eq!(payload.usage_label, "Remaining usage");
        assert_eq!(payload.open_label, "Open details");
        assert_eq!(payload.status_label, "Updates every 12 min");
        assert_eq!(payload.language, "en");
    }

    #[test]
    fn tray_status_window_stays_inside_bottom_taskbar_monitor() {
        let position = tray_status_window_position(
            PhysicalPosition::new(1800.0, 1040.0),
            PhysicalSize::new(24, 24),
            PhysicalSize::new(360, 320),
            PhysicalPosition::new(0, 0),
            PhysicalSize::new(1920, 1080),
        );

        assert_eq!(position, PhysicalPosition::new(1552, 712));
    }

    #[test]
    fn tray_status_window_sits_below_retina_menu_bar() {
        let position = tray_status_window_position(
            PhysicalPosition::new(2400.0, 0.0),
            PhysicalSize::new(60, 48),
            PhysicalSize::new(720, 640),
            PhysicalPosition::new(0, 0),
            PhysicalSize::new(3024, 1964),
        );
        assert_eq!(position, PhysicalPosition::new(2070, 56));
    }

    #[test]
    fn tray_status_window_has_default_capability() {
        let capability: Value = serde_json::from_str(include_str!("../capabilities/default.json"))
            .expect("default capability should be valid JSON");
        let windows = capability["windows"]
            .as_array()
            .expect("default capability should list windows");

        assert!(windows
            .iter()
            .any(|window| window.as_str() == Some(TRAY_STATUS_WINDOW_LABEL)));
    }

    #[test]
    fn tray_status_window_is_not_in_cross_platform_config() {
        let config: Value = serde_json::from_str(include_str!("../tauri.conf.json"))
            .expect("Tauri config should be valid JSON");
        let windows = config["app"]["windows"]
            .as_array()
            .expect("Tauri config should list windows");

        assert!(windows
            .iter()
            .all(|window| window["label"].as_str() != Some(TRAY_STATUS_WINDOW_LABEL)));
    }

    #[test]
    fn windows_icons_match_common_dpi_scales() {
        assert_eq!(windows_icon_size(16, 1.0), 16);
        assert_eq!(windows_icon_size(16, 1.25), 20);
        assert_eq!(windows_icon_size(16, 1.5), 24);
        assert_eq!(windows_icon_size(16, 1.75), 28);
        assert_eq!(windows_icon_size(16, 2.0), 32);
        assert_eq!(windows_icon_size(32, 1.0), 32);
        assert_eq!(windows_icon_size(32, 1.25), 40);
        assert_eq!(windows_icon_size(32, 1.5), 48);
        assert_eq!(windows_icon_size(32, 1.75), 56);
        assert_eq!(windows_icon_size(32, 2.0), 64);
    }

    #[test]
    fn tray_remaining_percent_prefers_primary_window_and_rounds() {
        let rate_limits = RateLimits {
            updated_at: None,
            limit_id: None,
            limit_name: None,
            plan_type: None,
            reached_type: None,
            windows: vec![
                test_rate_limit_window("secondary", 88.0),
                test_rate_limit_window("primary", 42.6),
            ],
        };

        assert_eq!(tray_remaining_percent(Some(&rate_limits)), Some(43));
    }

    #[test]
    fn tray_remaining_percent_falls_back_to_first_window_and_clamps() {
        let rate_limits = RateLimits {
            updated_at: None,
            limit_id: None,
            limit_name: None,
            plan_type: None,
            reached_type: None,
            windows: vec![test_rate_limit_window("rolling", 104.0)],
        };

        assert_eq!(tray_remaining_percent(Some(&rate_limits)), Some(100));
        assert_eq!(tray_remaining_percent(None), None);
    }

    #[test]
    fn tray_display_rejects_usage_from_inactive_provider() {
        let mut display = test_tray_display();

        assert!(!display.update_usage("claude", Some(&test_rate_limits(None, 90.0))));
        assert_eq!(display.remaining_percent, Some(50));
        assert!(display.update_usage("codex", Some(&test_rate_limits(None, 45.0))));
        assert_eq!(display.remaining_percent, Some(45));
    }

    #[test]
    fn tray_payload_keeps_quota_periods_and_reset_times_together() {
        let mut display = test_tray_display();
        let mut limits = test_rate_limits(None, 78.0);
        limits.windows[0].resets_at = Some("2026-11-13T06:00:00Z".to_string());
        let mut weekly = test_rate_limit_window("secondary", 42.0);
        weekly.window_minutes = 10080;
        limits.windows.push(weekly);
        let mut invalid = test_rate_limit_window("invalid", 0.0);
        invalid.window_minutes = 0;
        limits.windows.push(invalid);
        display.update_usage("codex", Some(&limits));
        let payload = tray_status_payload(&display);
        assert_eq!(payload.windows.len(), 2);
        assert_eq!(payload.windows[0].remaining_percent, 78.0);
        assert_eq!(payload.windows[0].resets_at, limits.windows[0].resets_at);
        assert_eq!(payload.windows[1].window_minutes, 10080);
        assert!(!display.update_usage("claude", None));
        assert_eq!(display.windows.len(), 2);
        display.update_usage("codex", None);
        assert!(tray_status_payload(&display).windows.is_empty());
        assert_eq!(display.remaining_percent, None);
    }

    #[test]
    fn tray_labels_claude_rolling_quota_as_an_estimate() {
        let mut display = test_tray_display();
        display.active_provider = "claude".into();
        assert_eq!(tray_provider_label(&display), "Claude Code");
        display.update_usage("claude", Some(&test_rate_limits(None, 78.0)));
        assert!(tray_tooltip(&display).contains("本地估算"));
        display.language = TrayLanguage::En;
        assert_eq!(
            tray_status_payload(&display).provider_label,
            "Claude Code · Estimate"
        );
        display.update_usage("claude", None);
        assert_eq!(tray_provider_label(&display), "Claude Code");
    }

    #[test]
    fn tray_copy_follows_selected_language() {
        assert_eq!(tray_language("zh-CN"), TrayLanguage::Zh);
        assert_eq!(tray_language("en-US"), TrayLanguage::En);
        assert_eq!(tray_menu_labels(TrayLanguage::Zh), ("打开 Dial", "退出"));
        assert_eq!(tray_menu_labels(TrayLanguage::En), ("Open Dial", "Quit"));

        let mut display = test_tray_display();
        display.remaining_percent = Some(47);
        assert_eq!(tray_tooltip(&display), "Dial · Codex · 本地快照 · 剩余 47%");

        display.language = TrayLanguage::En;
        assert_eq!(
            tray_tooltip(&display),
            "Dial · Codex · Local snapshot · 47% remaining"
        );
    }

    #[test]
    fn tray_status_payload_distinguishes_refreshing_and_failed_scans() {
        let mut display = test_tray_display();
        display.is_refreshing = true;
        assert_eq!(tray_status_payload(&display).status_label, "正在更新...");

        display.is_refreshing = false;
        display.update_usage("codex", None);
        display.refresh_failed = true;
        assert_eq!(tray_status_payload(&display).status_label, "更新失败");
    }

    #[test]
    fn codex_usage_history_preserves_daily_tokens_after_source_shrinks() {
        let now = DateTime::parse_from_rfc3339("2026-06-30T12:00:00.000Z")
            .unwrap()
            .with_timezone(&Local);
        let timestamp_ms = DateTime::parse_from_rfc3339("2026-06-30T12:00:00.000Z")
            .unwrap()
            .timestamp_millis();
        let home = env::temp_dir().join("ai-usage-codex-history-home-a");
        let thread = Thread {
            id: "codex-one".to_string(),
            title: "Codex estimate".to_string(),
            source: "Codex".to_string(),
            model: "gpt-5-codex".to_string(),
            cwd: String::new(),
            archived: false,
            tokens_used: 1200,
            created_at_ms: timestamp_ms,
            updated_at_ms: timestamp_ms,
            rollout_path: String::new(),
            usage_events: vec![UsageEvent {
                thread_id: "codex-one".to_string(),
                timestamp_ms,
                model: "gpt-5-codex".to_string(),
                total_tokens: 1200,
                plan_type: None,
                rate_limits: None,
            }],
        };
        let mut history = UsageHistory::default();
        capture_codex_session_history(
            &mut history,
            &home,
            std::slice::from_ref(&thread),
            timestamp_ms,
        );
        let mut first_stats = build_stats_from_threads(
            vec![thread],
            now,
            7,
            test_account(),
            Some(codex_pricing()),
            Some(CODEX_USD_PER_MILLION_TOKENS),
            true,
            json!({ "test": true }),
        );

        assert!(apply_codex_usage_history(
            &mut history,
            &home,
            &mut first_stats,
            CODEX_USD_PER_MILLION_TOKENS,
            timestamp_ms,
        ));

        let mut second_stats = build_stats_from_threads(
            Vec::new(),
            now,
            7,
            test_account(),
            Some(codex_pricing()),
            Some(CODEX_USD_PER_MILLION_TOKENS),
            true,
            json!({ "test": true }),
        );

        assert!(!apply_codex_usage_history(
            &mut history,
            &home,
            &mut second_stats,
            CODEX_USD_PER_MILLION_TOKENS,
            timestamp_ms,
        ));

        assert_eq!(second_stats.featured.today_tokens, 1200);
        assert_eq!(second_stats.featured.period_tokens, 1200);
        assert_eq!(second_stats.featured.latest_token_usage, 1200);
        assert_eq!(second_stats.totals.total_tokens, 1200);
        assert_eq!(second_stats.daily_series.last().unwrap().tokens, 1200);
    }

    #[test]
    fn codex_usage_history_is_scoped_by_home() {
        let now = DateTime::parse_from_rfc3339("2026-06-30T12:00:00.000Z")
            .unwrap()
            .with_timezone(&Local);
        let timestamp_ms = DateTime::parse_from_rfc3339("2026-06-30T12:00:00.000Z")
            .unwrap()
            .timestamp_millis();
        let first_home = env::temp_dir().join("ai-usage-codex-history-home-a");
        let second_home = env::temp_dir().join("ai-usage-codex-history-home-b");
        let thread = Thread {
            id: "codex-one".to_string(),
            title: "Codex estimate".to_string(),
            source: "Codex".to_string(),
            model: "gpt-5-codex".to_string(),
            cwd: String::new(),
            archived: false,
            tokens_used: 900,
            created_at_ms: timestamp_ms,
            updated_at_ms: timestamp_ms,
            rollout_path: String::new(),
            usage_events: vec![UsageEvent {
                thread_id: "codex-one".to_string(),
                timestamp_ms,
                model: "gpt-5-codex".to_string(),
                total_tokens: 900,
                plan_type: None,
                rate_limits: None,
            }],
        };
        let mut history = UsageHistory::default();
        capture_codex_session_history(
            &mut history,
            &first_home,
            std::slice::from_ref(&thread),
            timestamp_ms,
        );
        let mut first_stats = build_stats_from_threads(
            vec![thread],
            now,
            7,
            test_account(),
            Some(codex_pricing()),
            Some(CODEX_USD_PER_MILLION_TOKENS),
            true,
            json!({ "test": true }),
        );
        apply_codex_usage_history(
            &mut history,
            &first_home,
            &mut first_stats,
            CODEX_USD_PER_MILLION_TOKENS,
            timestamp_ms,
        );

        let mut second_stats = build_stats_from_threads(
            Vec::new(),
            now,
            7,
            test_account(),
            Some(codex_pricing()),
            Some(CODEX_USD_PER_MILLION_TOKENS),
            true,
            json!({ "test": true }),
        );
        apply_codex_usage_history(
            &mut history,
            &second_home,
            &mut second_stats,
            CODEX_USD_PER_MILLION_TOKENS,
            timestamp_ms,
        );

        assert_eq!(second_stats.featured.period_tokens, 0);
        assert_eq!(second_stats.totals.total_tokens, 0);
        assert_eq!(second_stats.totals.threads, 0);
    }

    #[test]
    fn codex_usage_history_preserves_aggregates_after_session_deletion() {
        let now = DateTime::parse_from_rfc3339("2026-06-30T12:00:00.000Z")
            .unwrap()
            .with_timezone(&Local);
        let now_ms = now.timestamp_millis();
        let home = env::temp_dir().join("ai-usage-codex-history-delete");
        let kept = Thread {
            id: "kept".to_string(),
            title: "Kept session".to_string(),
            source: "Codex CLI".to_string(),
            model: "gpt-5.5".to_string(),
            cwd: "/work/kept-workspace".to_string(),
            archived: false,
            tokens_used: 400,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            rollout_path: String::new(),
            usage_events: vec![UsageEvent {
                thread_id: "kept".to_string(),
                timestamp_ms: now_ms,
                model: "gpt-5.5".to_string(),
                total_tokens: 400,
                plan_type: None,
                rate_limits: None,
            }],
        };
        let deleted = Thread {
            id: "deleted".to_string(),
            title: "Deleted session".to_string(),
            source: "Codex VS Code".to_string(),
            model: "gpt-5.6".to_string(),
            cwd: "/work/deleted-workspace".to_string(),
            archived: false,
            tokens_used: 600,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            rollout_path: String::new(),
            usage_events: vec![UsageEvent {
                thread_id: "deleted".to_string(),
                timestamp_ms: now_ms,
                model: "gpt-5.6".to_string(),
                total_tokens: 600,
                plan_type: Some("pro".to_string()),
                rate_limits: Some(test_rate_limits(Some("codex"), 75.0)),
            }],
        };
        let all_threads = vec![kept.clone(), deleted];
        let mut history = UsageHistory::default();
        assert!(capture_codex_session_history(
            &mut history,
            &home,
            &all_threads,
            now_ms,
        ));
        let mut first_stats = build_stats_from_threads(
            all_threads,
            now,
            7,
            test_account(),
            Some(codex_pricing()),
            Some(CODEX_USD_PER_MILLION_TOKENS),
            true,
            json!({ "test": true }),
        );
        assert!(apply_codex_usage_history(
            &mut history,
            &home,
            &mut first_stats,
            CODEX_USD_PER_MILLION_TOKENS,
            now_ms,
        ));

        let mut second_stats = build_stats_from_threads(
            vec![kept],
            now,
            7,
            test_account(),
            Some(codex_pricing()),
            Some(CODEX_USD_PER_MILLION_TOKENS),
            true,
            json!({ "test": true }),
        );
        assert!(!apply_codex_usage_history(
            &mut history,
            &home,
            &mut second_stats,
            CODEX_USD_PER_MILLION_TOKENS,
            now_ms,
        ));

        assert_eq!(second_stats.totals.threads, 2);
        assert_eq!(second_stats.totals.active_threads, 1);
        assert_eq!(second_stats.totals.archived_threads, 0);
        assert_eq!(second_stats.totals.total_tokens, 1000);
        assert_eq!(second_stats.daily_series.last().unwrap().threads, 2);
        assert_eq!(second_stats.daily_series.last().unwrap().tokens, 1000);
        assert_eq!(second_stats.latest_threads.len(), 1);
        assert_eq!(second_stats.latest_threads[0].id, "kept");
        assert!(second_stats.rate_limits.is_none());
        assert_eq!(second_stats.rate_limit_history.len(), 1);
        assert_eq!(second_stats.rate_limit_history[0].points.len(), 1);

        let models = second_stats
            .models
            .iter()
            .map(|item| (item.name.as_str(), item.value))
            .collect::<HashMap<_, _>>();
        assert_eq!(models.get("gpt-5.5"), Some(&400));
        assert_eq!(models.get("gpt-5.6"), Some(&600));
        let sources = second_stats
            .sources
            .iter()
            .map(|item| (item.name.as_str(), item.value))
            .collect::<HashMap<_, _>>();
        assert_eq!(sources.get("Codex CLI"), Some(&1));
        assert_eq!(sources.get("Codex VS Code"), Some(&1));
        let workspaces = second_stats
            .workspaces
            .iter()
            .map(|item| (item.name.as_str(), item.value))
            .collect::<HashMap<_, _>>();
        assert_eq!(workspaces.get("kept-workspace"), Some(&400));
        assert_eq!(workspaces.get("deleted-workspace"), Some(&600));
    }

    #[test]
    fn session_read_failure_cannot_be_cached_as_a_complete_prefix() {
        let path = temp_jsonl_path("session.jsonl");
        fs::write(&path, b"{}\n").unwrap();
        let thread = read_claude_session(&path).unwrap();
        fs::write(&path, b"{}\n\xff\n{}\n").unwrap();
        assert!(read_claude_session(&path).is_err());
        assert!(read_codex_usage_events(&path, &thread).is_err());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    pub(super) fn temp_jsonl_path(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time should be after unix epoch")
            .as_nanos();
        let counter = TEST_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "ai-usage-test-{}-{nonce}-{counter}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("test temp dir should be created");
        dir.join(name)
    }

    #[test]
    fn read_codex_usage_events_uses_cumulative_deltas_and_keeps_latest_limits() {
        let file_path = temp_jsonl_path("rollout.jsonl");
        let rows = [
            json!({
              "timestamp": "2026-06-30T10:00:00.000Z",
              "type": "event_msg",
              "payload": {
                "type": "token_count",
                "info": null,
                "rate_limits": {
                  "plan_type": "prolite",
                  "primary": { "used_percent": 12, "window_minutes": 10080, "resets_at": 1783478400 },
                  "secondary": null
                }
              }
            }),
            json!({
              "timestamp": "2026-06-30T10:01:00.000Z",
              "type": "event_msg",
              "payload": {
                "type": "token_count",
                "info": {
                  "total_token_usage": { "total_tokens": 100 },
                  "last_token_usage": { "total_tokens": 100 }
                },
                "rate_limits": {
                  "plan_type": "prolite",
                  "primary": { "used_percent": 13, "window_minutes": 10080, "resets_at": 1783478400 },
                  "secondary": null
                }
              }
            }),
            json!({
              "timestamp": "2026-06-30T10:02:00.000Z",
              "type": "event_msg",
              "payload": {
                "type": "token_count",
                "info": {
                  "total_token_usage": { "total_tokens": 100 },
                  "last_token_usage": { "total_tokens": 100 }
                },
                "rate_limits": {
                  "plan_type": "prolite",
                  "primary": { "used_percent": 14, "window_minutes": 10080, "resets_at": 1783478400 },
                  "secondary": null
                }
              }
            }),
            json!({
              "timestamp": "2026-06-30T10:03:00.000Z",
              "type": "event_msg",
              "payload": {
                "type": "token_count",
                "info": {
                  "total_token_usage": { "total_tokens": 150 },
                  "last_token_usage": { "total_tokens": 50 }
                },
                "rate_limits": {
                  "plan_type": "prolite",
                  "primary": { "used_percent": 15, "window_minutes": 10080, "resets_at": 1783478400 },
                  "secondary": null
                }
              }
            }),
        ];
        let mut file = File::create(&file_path).expect("test jsonl should be created");
        for row in rows {
            writeln!(file, "{row}").expect("test jsonl row should be written");
        }

        let mut thread = Thread {
            id: "codex-one".to_string(),
            title: "Codex rollout".to_string(),
            source: "Codex".to_string(),
            model: "gpt-5.5".to_string(),
            cwd: "/work/app".to_string(),
            archived: false,
            tokens_used: 150,
            created_at_ms: DateTime::parse_from_rfc3339("2026-06-30T09:00:00.000Z")
                .unwrap()
                .timestamp_millis(),
            updated_at_ms: DateTime::parse_from_rfc3339("2026-06-30T10:03:00.000Z")
                .unwrap()
                .timestamp_millis(),
            rollout_path: file_path.to_string_lossy().to_string(),
            usage_events: Vec::new(),
        };

        let events = read_codex_usage_events(&file_path, &thread).unwrap();
        assert_eq!(events.len(), 4);
        assert_eq!(
            events.iter().map(|event| event.total_tokens).sum::<u64>(),
            150
        );
        assert_eq!(events[0].total_tokens, 0);
        assert_eq!(events[1].total_tokens, 100);
        assert_eq!(events[2].total_tokens, 0);
        assert_eq!(events[3].total_tokens, 50);

        thread.usage_events = events;
        let now = DateTime::parse_from_rfc3339("2026-06-30T12:00:00.000Z")
            .unwrap()
            .with_timezone(&Local);
        let stats = build_stats_from_threads(
            vec![thread],
            now,
            30,
            test_account(),
            None,
            Some(CODEX_USD_PER_MILLION_TOKENS),
            true,
            json!({ "test": true }),
        );

        assert_eq!(stats.featured.period_tokens, 150);
        assert_eq!(stats.rate_limits.as_ref().unwrap().windows.len(), 1);
        assert_eq!(stats.rate_limits.as_ref().unwrap().windows[0].label, "1 周");
        assert_eq!(
            stats.rate_limits.as_ref().unwrap().windows[0].remaining_percent,
            85.0
        );

        let _ = fs::remove_dir_all(file_path.parent().unwrap());
    }

    #[test]
    fn quota_history_keeps_latest_512_across_out_of_order_samples_and_reload() {
        use crate::providers::codex::quota::{merge_rate_limit_history, summarize};
        let events = (1..=600)
            .rev()
            .map(|timestamp_ms| UsageEvent {
                thread_id: "fixture".into(),
                timestamp_ms,
                model: "sample".into(),
                total_tokens: 0,
                plan_type: None,
                rate_limits: Some(test_rate_limits(Some("codex"), 45.0)),
            })
            .collect::<Vec<_>>();
        let (_, history) = summarize(&events.iter().collect::<Vec<_>>(), 601);
        assert_eq!(history[0].points.len(), 512);
        assert_eq!(history[0].points[0].timestamp, iso_from_ms(89).unwrap());
        let mut update = events[0].clone();
        update.rate_limits = Some(test_rate_limits(Some("codex"), 39.0));
        let (_, fresh) = summarize(&[&update], 601);
        let merged = merge_rate_limit_history(&history, &fresh, 601);
        assert_eq!(merged[0].points.len(), 512);
        assert_eq!(merged[0].points.last().unwrap().remaining_percent, 39.0);
        assert_eq!(merge_rate_limit_history(&merged, &fresh, 601), merged);
        assert!(merge_rate_limit_history(&merged, &[], 600 + 300 * 60_000 + 1).is_empty());
    }

    #[test]
    fn same_millisecond_quota_updates_agree_between_card_and_chart() {
        let samples = [41.0, 37.0].map(|remaining| UsageEvent {
            thread_id: "same".into(),
            timestamp_ms: 1000,
            model: "model".into(),
            total_tokens: 0,
            plan_type: None,
            rate_limits: Some(test_rate_limits(Some("codex"), remaining)),
        });
        let (live, history) =
            providers::codex::quota::summarize(&samples.iter().collect::<Vec<_>>(), 1001);
        assert_eq!(live.unwrap().windows[0].remaining_percent, 37.0);
        assert_eq!(history[0].points.len(), 1);
        assert_eq!(history[0].points[0].remaining_percent, 37.0);
    }

    #[test]
    fn expired_and_future_quota_samples_never_drive_current_remaining_usage() {
        let now = Local.with_ymd_and_hms(2026, 3, 9, 12, 0, 0).unwrap();
        let event = |offset, remaining| {
            let mut limits = test_rate_limits(Some("codex"), remaining);
            limits.windows[0].resets_at = Some(now.to_rfc3339());
            limits
                .windows
                .push(test_rate_limit_window("secondary", remaining));
            UsageEvent {
                thread_id: "fixture".into(),
                timestamp_ms: now.timestamp_millis() + offset,
                model: "fixture".into(),
                total_tokens: 0,
                plan_type: None,
                rate_limits: Some(limits),
            }
        };
        let thread = Thread {
            id: "fixture".into(),
            title: String::new(),
            source: String::new(),
            model: "fixture".into(),
            cwd: String::new(),
            archived: false,
            tokens_used: 0,
            created_at_ms: now.timestamp_millis(),
            updated_at_ms: now.timestamp_millis(),
            rollout_path: String::new(),
            usage_events: vec![event(-1000, 45.0), event(1000, 99.0)],
        };
        let stats = build_stats_from_threads(
            vec![thread],
            now,
            7,
            test_account(),
            None,
            None,
            true,
            json!({}),
        );
        assert_eq!(tray_remaining_percent(stats.rate_limits.as_ref()), Some(45));
        let windows = stats.rate_limits.unwrap().windows;
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].id, "secondary");
        assert!(stats
            .rate_limit_history
            .iter()
            .all(|series| series.points.len() == 1));
    }

    #[test]
    fn build_stats_keeps_newer_named_quota_from_overriding_codex() {
        let codex_timestamp = DateTime::parse_from_rfc3339("2026-08-08T01:00:00.000Z")
            .unwrap()
            .timestamp_millis();
        let spark_timestamp = DateTime::parse_from_rfc3339("2026-08-08T01:01:00.000Z")
            .unwrap()
            .timestamp_millis();
        let thread = Thread {
            id: "codex-quota-buckets".to_string(),
            title: "Codex quota buckets".to_string(),
            source: "Codex".to_string(),
            model: "gpt-5.6".to_string(),
            cwd: "/work/app".to_string(),
            archived: false,
            tokens_used: 20,
            created_at_ms: codex_timestamp,
            updated_at_ms: spark_timestamp,
            rollout_path: String::new(),
            usage_events: vec![
                UsageEvent {
                    thread_id: "codex-quota-buckets".to_string(),
                    timestamp_ms: codex_timestamp,
                    model: "gpt-5.6".to_string(),
                    total_tokens: 10,
                    plan_type: Some("pro".to_string()),
                    rate_limits: Some(test_rate_limits(Some("codex"), 41.0)),
                },
                UsageEvent {
                    thread_id: "codex-quota-buckets".to_string(),
                    timestamp_ms: spark_timestamp,
                    model: "gpt-5.3-codex-spark".to_string(),
                    total_tokens: 10,
                    plan_type: Some("pro".to_string()),
                    rate_limits: Some(test_rate_limits(Some("codex_bengalfox"), 100.0)),
                },
            ],
        };
        let now = DateTime::parse_from_rfc3339("2026-08-08T01:02:00.000Z")
            .unwrap()
            .with_timezone(&Local);

        let stats = build_stats_from_threads(
            vec![thread],
            now,
            30,
            test_account(),
            None,
            Some(CODEX_USD_PER_MILLION_TOKENS),
            true,
            json!({ "test": true }),
        );

        let rate_limits = stats.rate_limits.expect("Codex quota should be selected");
        assert_eq!(rate_limits.limit_id.as_deref(), Some("codex"));
        assert_eq!(rate_limits.windows[0].remaining_percent, 41.0);
        assert_eq!(stats.rate_limit_history.len(), 1);
        assert_eq!(stats.rate_limit_history[0].points.len(), 1);
        assert_eq!(
            stats.rate_limit_history[0].points[0].remaining_percent,
            41.0
        );
    }
}
