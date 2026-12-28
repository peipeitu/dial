use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub(super) const DEFAULT_SCAN_MAX_DEPTH: usize = 8;
const DEFAULT_SCAN_MAX_FILES: usize = 20_000;

// Stay within the selected editor profile. An arbitrary export directory
// must not inherit a sibling file or a login from a different installation.
fn editor_files(roots: &[PathBuf], name: &str) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for root in roots {
        if root.is_file() {
            if root.file_name().is_some_and(|file| file == name) {
                candidates.push(root.clone());
            }
            continue;
        }
        candidates.push(root.join(name));
        if let Some(parent) = root.parent() {
            match root.file_name().and_then(|file| file.to_str()) {
                Some("github.copilot-chat" | "github.copilot") => {
                    candidates.push(parent.join(name))
                }
                Some("workspaceStorage") => {
                    candidates.push(parent.join("globalStorage").join(name))
                }
                _ => {}
            }
        }
    }
    candidates.sort();
    candidates.dedup();
    candidates
}

pub(super) fn state_db_candidates(roots: &[PathBuf]) -> Vec<PathBuf> {
    editor_files(roots, "state.vscdb")
}

pub(super) fn storage_json_candidates(roots: &[PathBuf]) -> Vec<PathBuf> {
    editor_files(roots, "storage.json")
}

// Display hints only. Keep ambiguity sticky rather than choosing by file or row order.
#[derive(Default)]
pub(super) struct Label {
    pub value: Option<String>,
    pub conflict: bool,
}

impl Label {
    pub fn add(&mut self, candidate: Option<String>) {
        if let Some(value) = candidate {
            if self.value.as_ref().is_some_and(|first| *first != value) {
                self.conflict = true;
            }
            self.value = Some(value);
        }
    }
}

#[derive(Default)]
pub(super) struct Profile {
    pub name: Label,
    pub plan: Label,
}

impl Profile {
    // Accept a plan only from a source that also identifies the profile.
    pub fn merge(&mut self, source: Self) {
        self.name.conflict |= source.name.conflict;
        if source.name.value.is_some() {
            self.name.add(source.name.value);
            self.plan.conflict |= source.plan.conflict;
            self.plan.add(source.plan.value);
        }
    }

    pub fn labels(self, fallback: &str) -> (String, Option<String>) {
        match self.name.value {
            Some(name) if !self.name.conflict => {
                (name, self.plan.value.filter(|_| !self.plan.conflict))
            }
            _ => (fallback.to_owned(), None),
        }
    }

    // Avoid descending into messages, extension state or credentials.
    pub fn read_json(&mut self, value: &Value, display_keys: &[&str], plan_keys: &[&str]) {
        for account in [
            Some(value),
            value.get("account"),
            value.get("user"),
            value.get("profile"),
        ]
        .into_iter()
        .flatten()
        {
            let mut profile = Self::default();
            profile.name.add(display_field(account, display_keys));
            profile.plan.add(display_field(account, plan_keys));
            self.merge(profile);
        }
    }
}

pub(super) fn display_field(value: &Value, keys: &[&str]) -> Option<String> {
    let fields = value.as_object()?;
    keys.iter().find_map(|key| {
        let text = fields
            .iter()
            .find(|(field, _)| field.eq_ignore_ascii_case(key))?
            .1
            .as_str()?
            .trim();
        is_display_identifier(text).then(|| text.to_owned())
    })
}

// Editor storage can mix chat JSON with binary state and NULL entries. Skip
// non-text values, but propagate SQLite errors so a bad scan is never cached.
pub(super) fn visit_state_items(
    path: &Path,
    mut visit: impl FnMut(&str, &str),
) -> rusqlite::Result<()> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut statement = connection.prepare("select key, cast(value as text) from ItemTable")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if let (Ok(key), Ok(value)) = (row.get_ref(0)?.as_str(), row.get_ref(1)?.as_str()) {
            visit(key, value);
        }
    }
    Ok(())
}

pub(super) fn find_string_deep_ci(value: &Value, keys: &[&str]) -> Option<String> {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                if keys
                    .iter()
                    .any(|candidate| key.eq_ignore_ascii_case(candidate))
                {
                    if let Some(text) = value.as_str() {
                        let text = text.trim();
                        if is_display_identifier(text) {
                            return Some(text.to_string());
                        }
                    }
                }
            }
            object
                .values()
                .find_map(|value| find_string_deep_ci(value, keys))
        }
        Value::Array(items) => items
            .iter()
            .find_map(|value| find_string_deep_ci(value, keys)),
        _ => None,
    }
}

pub(super) fn is_display_identifier(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && value.len() <= 120
        && !value.contains('\n')
        && !value.to_lowercase().contains("token")
        && !value.starts_with("eyJ")
}

pub(super) fn format_plan_label(provider_name: &str, raw: Option<&str>) -> String {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return provider_name.to_string();
    };

    let normalized = raw
        .replace(provider_name, "")
        .replace("github", "")
        .replace("copilot", "")
        .replace(['_', '-', '.'], " ");
    let words = normalized
        .split_whitespace()
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();

    if words.is_empty() {
        provider_name.to_string()
    } else {
        format!("{provider_name} {}", words.join(" "))
    }
}

pub(super) fn parse_json_value(value: &str) -> Option<Value> {
    serde_json::from_str::<Value>(value).ok()
}

pub(super) fn parse_json_or_nested_value(value: &str) -> Option<Value> {
    let parsed = parse_json_value(value)?;
    if let Value::String(text) = &parsed {
        let trimmed = text.trim();
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            if let Some(nested) = parse_json_value(trimmed) {
                return Some(nested);
            }
        }
    }
    Some(parsed)
}

pub(super) fn plain_display_value(value: &str) -> Option<String> {
    let parsed = parse_json_value(value);
    let text = match parsed.as_ref() {
        Some(Value::String(text)) => text.trim(),
        Some(_) => return None,
        None => value.trim(),
    };
    // Nested or malformed JSON must never become the visible account label.
    (is_display_identifier(text) && !text.starts_with(['{', '[', '"'])).then(|| text.to_string())
}

pub(super) fn key_contains_ci(key_lower: &str, candidates: &[&str]) -> bool {
    candidates
        .iter()
        .any(|candidate| key_lower.contains(&candidate.to_lowercase()))
}

pub(super) fn scan_candidate_files(
    root: &Path,
    is_candidate: fn(&Path) -> bool,
) -> Result<Vec<PathBuf>, usize> {
    scan_candidate_files_with_limits(
        root,
        is_candidate,
        Some(DEFAULT_SCAN_MAX_DEPTH),
        Some(DEFAULT_SCAN_MAX_FILES),
    )
}

pub(super) fn scan_all_candidate_files(
    root: &Path,
    is_candidate: fn(&Path) -> bool,
) -> Result<Vec<PathBuf>, usize> {
    scan_candidate_files_with_limits(root, is_candidate, None, None)
}

fn scan_candidate_files_with_limits(
    root: &Path,
    is_candidate: fn(&Path) -> bool,
    max_depth: Option<usize>,
    max_files: Option<usize>,
) -> Result<Vec<PathBuf>, usize> {
    if root.is_file() {
        return Ok(is_candidate(root)
            .then(|| root.to_path_buf())
            .into_iter()
            .collect());
    }

    let mut visited_files = 0_usize;
    let mut files = Vec::new();
    let mut failures = 0_usize;
    let walker = max_depth
        .map(|max_depth| WalkDir::new(root).max_depth(max_depth))
        .unwrap_or_else(|| WalkDir::new(root));
    for entry in walker {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                failures += 1;
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }

        visited_files += 1;
        if max_files.is_some_and(|max_files| visited_files > max_files) {
            failures += 1;
            break;
        }

        let path = entry.path();
        if is_candidate(path) {
            files.push(path.to_path_buf());
        }
    }

    if failures == 0 {
        Ok(files)
    } else {
        Err(failures)
    }
}

pub(super) fn scan_enumeration_error(provider: &str, failures: usize) -> String {
    eprintln!("[scan] provider={provider} enumeration_incomplete=true failed_entries={failures}");
    format!("Unable to completely enumerate {provider} data files ({failures} failures)")
}
