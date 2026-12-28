use crate::{persistence::write_json_file, MAX_CHART_DAYS, MIN_CHART_DAYS};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};
const DEFAULT_CHART_DAYS: u32 = 30;
const DEFAULT_AUTO_REFRESH_ENABLED: bool = false;
const DEFAULT_AUTO_REFRESH_MINUTES: u32 = 30;
const MAX_AUTO_REFRESH_MINUTES: u32 = 1440;
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Settings {
    pub(crate) active_provider: String,
    #[serde(default = "default_enabled_providers")]
    pub(crate) enabled_providers: Vec<String>,
    #[serde(default)]
    pub(crate) codex_home: String,
    #[serde(default)]
    pub(crate) claude_home: String,
    #[serde(default)]
    pub(crate) copilot_home: String,
    #[serde(default)]
    pub(crate) cursor_home: String,
    #[serde(default)]
    pub(crate) chatgpt_home: String,
    #[serde(default = "default_language")]
    pub(crate) language: String,
    pub(crate) theme: String,
    pub(crate) accent_color: String,
    pub(crate) chart_days: u32,
    #[serde(default = "default_auto_refresh_enabled")]
    pub(crate) auto_refresh_enabled: bool,
    #[serde(default = "default_auto_refresh_minutes")]
    pub(crate) auto_refresh_minutes: u32,
}

pub(crate) fn default_settings() -> Settings {
    Settings {
        active_provider: "codex".to_string(),
        enabled_providers: default_enabled_providers(),
        codex_home: String::new(),
        claude_home: String::new(),
        copilot_home: String::new(),
        cursor_home: String::new(),
        chatgpt_home: String::new(),
        language: default_language(),
        theme: "system".to_string(),
        accent_color: "blue".to_string(),
        chart_days: DEFAULT_CHART_DAYS,
        auto_refresh_enabled: DEFAULT_AUTO_REFRESH_ENABLED,
        auto_refresh_minutes: DEFAULT_AUTO_REFRESH_MINUTES,
    }
}

fn default_language() -> String {
    "auto".to_string()
}

fn default_auto_refresh_minutes() -> u32 {
    DEFAULT_AUTO_REFRESH_MINUTES
}

fn default_auto_refresh_enabled() -> bool {
    DEFAULT_AUTO_REFRESH_ENABLED
}

fn default_enabled_providers() -> Vec<String> {
    ["codex", "claude", "copilot", "cursor", "chatgpt"]
        .iter()
        .map(|provider| provider.to_string())
        .collect()
}

pub(crate) fn normalize_settings(settings: Settings) -> Settings {
    let providers = ["codex", "claude", "copilot", "cursor", "chatgpt"];
    let languages = ["auto", "zh", "en"];
    let themes = ["system", "light", "dark"];
    let accents = [
        "blue",
        "turquoise",
        "green",
        "purple",
        "red",
        "orange",
        "graphite",
    ];

    let mut enabled_providers = Vec::new();
    for provider in settings.enabled_providers {
        if providers.contains(&provider.as_str()) && !enabled_providers.contains(&provider) {
            enabled_providers.push(provider);
        }
    }
    if enabled_providers.is_empty() {
        enabled_providers = default_enabled_providers();
    }

    let active_provider = if providers.contains(&settings.active_provider.as_str())
        && enabled_providers.contains(&settings.active_provider)
    {
        settings.active_provider
    } else {
        enabled_providers
            .first()
            .cloned()
            .unwrap_or_else(|| "codex".to_string())
    };

    Settings {
        active_provider,
        enabled_providers,
        codex_home: settings.codex_home,
        claude_home: settings.claude_home,
        copilot_home: settings.copilot_home,
        cursor_home: settings.cursor_home,
        chatgpt_home: settings.chatgpt_home,
        language: if languages.contains(&settings.language.as_str()) {
            settings.language
        } else {
            default_language()
        },
        theme: if themes.contains(&settings.theme.as_str()) {
            settings.theme
        } else {
            "system".to_string()
        },
        accent_color: if accents.contains(&settings.accent_color.as_str()) {
            settings.accent_color
        } else {
            "blue".to_string()
        },
        chart_days: settings.chart_days.clamp(MIN_CHART_DAYS, MAX_CHART_DAYS),
        auto_refresh_enabled: settings.auto_refresh_enabled,
        auto_refresh_minutes: settings
            .auto_refresh_minutes
            .clamp(1, MAX_AUTO_REFRESH_MINUTES),
    }
}

pub(crate) fn settings_path() -> PathBuf {
    #[cfg(feature = "desktop-e2e")]
    let config = crate::desktop_e2e::root().join("config");
    #[cfg(not(feature = "desktop-e2e"))]
    let config = dirs::config_dir().unwrap_or_else(|| crate::home_dir().join(".config"));
    config.join("ai-usage").join("settings.json")
}

pub(crate) fn usage_history_path() -> PathBuf {
    settings_path().with_file_name("usage-history.json")
}

// Provider integration tests can reach the real scan pipeline, even when
// the platform configuration directory does not honor a temporary HOME.
#[cfg(test)]
pub(crate) fn scan_cache_dir() -> PathBuf {
    static CACHE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| crate::tests::temp_jsonl_path("scan-cache"))
        .clone()
}

#[cfg(not(test))]
pub(crate) fn scan_cache_dir() -> PathBuf {
    settings_path().with_file_name("scan-cache")
}

// One settings snapshot per running app. Reload the on-disk document for
// each edit so two windows changing different fields cannot undo each other.
fn read_document(path: &Path) -> std::io::Result<(Settings, serde_json::Value)> {
    Ok(read_existing(path)?.unwrap_or_else(|| (default_settings(), serde_json::json!({}))))
}

fn read_existing(path: &Path) -> std::io::Result<Option<(Settings, serde_json::Value)>> {
    let content = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    // serde_json maps truncated input to UnexpectedEof, even though
    // the file read succeeded. Only decoding errors may be quarantined.
    let decode_error = |err| std::io::Error::new(std::io::ErrorKind::InvalidData, err);
    let document: serde_json::Value = serde_json::from_slice(&content).map_err(decode_error)?;
    let settings: Settings = serde_json::from_value(document.clone()).map_err(decode_error)?;
    Ok(Some((normalize_settings(settings), document)))
}

// Background checks must never quarantine settings or create a lock file.
pub(crate) fn read_current(path: &Path) -> std::io::Result<Option<Settings>> {
    Ok(read_existing(path)?.map(|(settings, _)| settings))
}

pub(crate) fn load_settings() -> Settings {
    load_from(&settings_path())
}

fn load_from(path: &Path) -> Settings {
    match read_document(path) {
        Ok((settings, _)) => settings,
        Err(err) if err.kind() == std::io::ErrorKind::InvalidData => {
            let Ok(_lock) = crate::persistence::lock_file(path) else {
                return default_settings();
            };
            // A writer may have fixed the file between our first read and lock.
            match read_document(path) {
                Ok((settings, _)) => settings,
                Err(err) => {
                    if err.kind() == std::io::ErrorKind::InvalidData {
                        quarantine_invalid_settings(path);
                    }
                    default_settings()
                }
            }
        }
        Err(_) => default_settings(),
    }
}

fn quarantine_invalid_settings(path: &Path) {
    let backup = path.with_file_name(format!(
        "settings.invalid-{}-{}.json",
        Utc::now().format("%Y%m%d%H%M%S%9f"),
        std::process::id()
    ));
    if !backup.exists() {
        let _ = fs::rename(path, backup);
    }
}

pub(crate) fn update(
    path: &Path,
    next: Settings,
    base: Option<&Settings>,
    commit: impl FnOnce(&Settings),
) -> Result<Settings, String> {
    let _lock = crate::persistence::lock_file(path)
        .map_err(|_| "Settings are busy or unavailable.".to_owned())?;
    let (latest, mut document) =
        read_document(path).map_err(|_| "Cannot read the current settings.".to_owned())?;
    let mut merged = latest;
    if let Some(base) = base {
        // Compare typed fields, including fields added in future versions.
        let base = serde_json::to_value(base).map_err(|err| err.to_string())?;
        let next = serde_json::to_value(next).map_err(|err| err.to_string())?;
        let mut values = serde_json::to_value(merged).map_err(|err| err.to_string())?;
        for (key, value) in next.as_object().ok_or("Invalid settings")? {
            if base.get(key) != Some(value) {
                values[key] = value.clone();
            }
        }
        merged = serde_json::from_value(values).map_err(|err| err.to_string())?;
    } else {
        merged = next;
    }
    let saved = normalize_settings(merged);
    let fields = serde_json::to_value(&saved).map_err(|err| err.to_string())?;
    for (key, value) in fields.as_object().ok_or("Invalid settings")? {
        document[key] = value.clone();
    }
    write_json_file(path, &document)?;
    // Publish in disk order before releasing the file lock. No UI or scan here.
    commit(&saved);
    Ok(saved)
}

impl Settings {
    pub(crate) fn home(&self, provider: &str) -> &str {
        match provider {
            "claude" => &self.claude_home,
            "cursor" => &self.cursor_home,
            "copilot" => &self.copilot_home,
            "chatgpt" => &self.chatgpt_home,
            _ => &self.codex_home,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::temp_jsonl_path;
    #[test]
    fn normalize_settings_switches_active_to_enabled_provider() {
        let mut settings = default_settings();
        settings.active_provider = "cursor".to_string();
        settings.enabled_providers = vec!["claude".to_string(), "copilot".to_string()];

        let normalized = normalize_settings(settings);

        assert_eq!(normalized.enabled_providers, vec!["claude", "copilot"]);
        assert_eq!(normalized.active_provider, "claude");
    }
    #[test]
    fn normalize_settings_keeps_at_least_one_enabled_provider() {
        let mut settings = default_settings();
        settings.active_provider = "unknown".to_string();
        settings.enabled_providers = vec!["unknown".to_string()];

        let normalized = normalize_settings(settings);

        assert_eq!(normalized.enabled_providers, default_enabled_providers());
        assert_eq!(normalized.active_provider, "codex");
    }
    #[test]
    fn normalize_settings_caps_chart_days() {
        let mut settings = default_settings();
        settings.chart_days = MAX_CHART_DAYS + 1;

        let normalized = normalize_settings(settings);

        assert_eq!(normalized.chart_days, MAX_CHART_DAYS);
    }
    #[test]
    fn normalize_settings_caps_auto_refresh_minutes() {
        let mut settings = default_settings();
        settings.auto_refresh_enabled = true;
        settings.auto_refresh_minutes = MAX_AUTO_REFRESH_MINUTES + 1;

        let normalized = normalize_settings(settings);

        assert!(normalized.auto_refresh_enabled);
        assert_eq!(normalized.auto_refresh_minutes, MAX_AUTO_REFRESH_MINUTES);
    }
    #[test]
    fn normalize_settings_keeps_auto_refresh_minutes_positive() {
        let mut settings = default_settings();
        settings.auto_refresh_minutes = 0;

        let normalized = normalize_settings(settings);

        assert_eq!(normalized.auto_refresh_minutes, 1);
    }
    #[test]
    fn quarantine_invalid_settings_renames_original_file() {
        let settings_file = temp_jsonl_path("settings.json");
        let settings_dir = settings_file.parent().unwrap().to_path_buf();
        fs::write(&settings_file, "{ invalid json").expect("invalid settings should be written");

        quarantine_invalid_settings(&settings_file);

        assert!(!settings_file.exists());
        let backups = fs::read_dir(&settings_dir)
            .expect("settings dir should be readable")
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("settings.invalid-")
            })
            .count();
        assert_eq!(backups, 1);

        let _ = fs::remove_dir_all(settings_dir);
    }

    #[test]
    fn independent_changes_from_stale_windows_preserve_each_other_and_unknown_fields() {
        let path = temp_jsonl_path("settings.json");
        let base = default_settings();
        let mut raw = serde_json::to_value(&base).unwrap();
        raw["extra"] = serde_json::json!({"enabled":true});
        write_json_file(&path, &raw).unwrap();
        let mut theme = base.clone();
        theme.theme = "dark".into();
        let mut home = base.clone();
        home.claude_home = "sample".into();
        update(&path, theme, Some(&base), |_| {}).unwrap();
        let saved = update(&path, home, Some(&base), |_| {}).unwrap();
        assert_eq!(saved.theme, "dark");
        assert_eq!(saved.claude_home, "sample");
        let disk: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(disk["extra"]["enabled"], true);
        assert_eq!(serde_json::from_value::<Settings>(disk).unwrap(), saved);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn busy_or_damaged_settings_are_never_replaced_or_published() {
        let path = temp_jsonl_path("settings.json");
        let base = default_settings();
        write_json_file(&path, &base).unwrap();
        let lock = crate::persistence::lock_file(&path).unwrap();
        let mut changed = base.clone();
        changed.language = "en".into();
        let mut published = false;
        assert!(update(&path, changed.clone(), Some(&base), |_| published = true).is_err());
        assert!(!published);
        assert_eq!(
            serde_json::from_slice::<Settings>(&fs::read(&path).unwrap()).unwrap(),
            base
        );
        drop(lock);
        fs::write(&path, "{").unwrap();
        assert!(update(&path, changed, Some(&base), |_| published = true).is_err());
        assert!(!published);
        assert_eq!(fs::read_to_string(&path).unwrap(), "{");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn truncated_settings_are_recoverable_at_startup_without_losing_the_original() {
        let path = temp_jsonl_path("settings.json");
        fs::write(&path, "{").unwrap();
        assert_eq!(load_from(&path), default_settings());
        assert!(!path.exists());
        let dir = path.parent().unwrap();
        let backup = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("settings.invalid-")
            })
            .unwrap();
        assert_eq!(fs::read_to_string(backup.path()).unwrap(), "{");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn two_processes_merge_stale_settings_and_respect_an_existing_writer() {
        use std::{env, process::Command};
        const CHILD_MODE: &str = "DIAL_FIXTURE_SETTINGS_CHILD";
        let base = default_settings();
        if let Ok(mode) = env::var(CHILD_MODE) {
            let dir = env::current_dir().unwrap().canonicalize().unwrap();
            assert!(dir.starts_with(env::temp_dir().canonicalize().unwrap()));
            assert!(dir
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("ai-usage-test-"));
            let mut edit = base.clone();
            match mode.as_str() {
                "busy" | "theme" => edit.theme = "dark".into(),
                "directory" => edit.cursor_home = "fixture-home".into(),
                _ => panic!("unknown fixture"),
            }
            let result = update(&dir.join("settings.json"), edit, Some(&base), |_| {});
            assert_eq!(result.is_err(), mode == "busy");
            return;
        }
        let file = temp_jsonl_path("settings.json");
        let dir = file.parent().unwrap();
        write_json_file(&file, &base).unwrap();
        let spawn = |mode: &str| {
            Command::new(env::current_exe().unwrap())
            .current_dir(dir).arg("--exact").arg("settings::tests::two_processes_merge_stale_settings_and_respect_an_existing_writer")
            .env(CHILD_MODE,mode).stdout(std::process::Stdio::null()).spawn().unwrap()
        };
        let lock = crate::persistence::lock_file(&file).unwrap();
        assert!(spawn("busy").wait().unwrap().success());
        assert_eq!(load_from(&file), base);
        drop(lock);
        let mut first = spawn("theme");
        let mut second = spawn("directory");
        assert!(first.wait().unwrap().success());
        assert!(second.wait().unwrap().success());
        let settings = load_from(&file);
        assert_eq!(settings.theme, "dark");
        assert_eq!(settings.cursor_home, "fixture-home");
        fs::remove_dir_all(dir).unwrap();
    }
}
