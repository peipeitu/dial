mod database;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Instant, UNIX_EPOCH},
};

use serde::{de::DeserializeOwned, Deserialize, Serialize};

const CACHE_SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScanDiagnostics {
    pub provider: String,
    pub elapsed_ms: u64,
    pub total_files: usize,
    pub cache_hits: usize,
    pub parsed_files: usize,
    pub deleted_files: usize,
    pub failed_files: usize,
    pub missing_files: usize,
    pub cache_hit_rate: f64,
    pub cache_status: String,
    pub forced: bool,
    pub cache_write_succeeded: bool,
    pub cache_write_skipped: bool,
}

impl ScanDiagnostics {
    pub(crate) fn empty(provider: &str, forced: bool) -> Self {
        Self {
            provider: provider.to_string(),
            cache_status: if forced { "forced" } else { "not-used" }.to_string(),
            forced,
            cache_write_succeeded: true,
            ..Self::default()
        }
    }

    pub(crate) fn record(&self) {
        eprintln!(
            "[scan] provider={} elapsed_ms={} total_files={} cache_hits={} parsed_files={} deleted_files={} failed_files={} missing_files={} hit_rate={:.1}% cache_status={} forced={} cache_write_succeeded={} cache_write_skipped={}",
            self.provider,
            self.elapsed_ms,
            self.total_files,
            self.cache_hits,
            self.parsed_files,
            self.deleted_files,
            self.failed_files,
            self.missing_files,
            self.cache_hit_rate,
            self.cache_status,
            self.forced,
            self.cache_write_succeeded,
            self.cache_write_skipped,
        );
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ScanRequest {
    pub provider: String,
    pub parser_version: String,
    pub source_key: String,
    pub cache_path: PathBuf,
    pub files: Vec<PathBuf>,
    pub force: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ScannedFile<T> {
    pub path: PathBuf,
    pub values: Vec<T>,
}

#[derive(Clone, Debug)]
pub(crate) struct ScanOutcome<T> {
    pub files: Vec<ScannedFile<T>>,
    pub diagnostics: ScanDiagnostics,
}

impl<T> ScanOutcome<T> {
    pub(crate) fn into_values(self) -> Vec<T> {
        self.files
            .into_iter()
            .flat_map(|file| file.values)
            .collect()
    }
}

type ProviderLocks = Mutex<BTreeMap<String, Arc<Mutex<()>>>>;

#[derive(Default)]
pub(crate) struct ScanCacheStore {
    provider_locks: Arc<ProviderLocks>,
    pub(crate) cancelled: Arc<AtomicBool>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct FileFingerprint {
    normalized_path: String,
    main: FileStamp,
    auxiliary_files: Vec<(String, FileStamp)>,
}

// Preserve size and mtime checks and detect replacements that copy both.
// File identity comes from the existing metadata syscall, without reading payloads.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileStamp {
    size: u64,
    modified_secs: u64,
    modified_nanos: u32,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(windows)]
    creation_time: u64,
}

impl FileStamp {
    pub(crate) fn read(path: &Path) -> Option<Self> {
        Self::from_metadata(&fs::metadata(path).ok()?).ok()
    }

    fn from_metadata(metadata: &fs::Metadata) -> Result<Self, String> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        if !metadata.is_file() {
            return Err("scan candidate is not a regular file".to_string());
        }
        let modified = metadata.modified().map_err(|error| error.to_string())?;
        let duration = modified.duration_since(UNIX_EPOCH).unwrap_or_default();
        Ok(Self {
            size: metadata.len(),
            modified_secs: duration.as_secs(),
            modified_nanos: duration.subsec_nanos(),
            #[cfg(unix)]
            identity: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
            #[cfg(windows)]
            creation_time: metadata.creation_time(),
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct CacheEntry<T> {
    fingerprint: FileFingerprint,
    values: Vec<T>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct CacheFile<T> {
    schema_version: u32,
    parser_version: String,
    provider: String,
    source_key: String,
    files: BTreeMap<String, CacheEntry<T>>,
}

enum CacheLoad<T> {
    Valid(BTreeMap<String, CacheEntry<T>>),
    Legacy(BTreeMap<String, CacheEntry<T>>),
    Unavailable,
    Missing,
    Corrupt,
    Incompatible,
    Forced,
}

impl ScanCacheStore {
    pub(crate) fn for_job(&self, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            provider_locks: self.provider_locks.clone(),
            cancelled,
        }
    }

    pub(crate) fn check_cancelled(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Relaxed) {
            Err("Usage scan was cancelled.".into())
        } else {
            Ok(())
        }
    }

    pub(crate) fn scan<T, F>(&self, mut request: ScanRequest, mut parse_file: F) -> ScanOutcome<T>
    where
        T: DeserializeOwned + Serialize + Send + Sync,
        F: FnMut(&Path) -> Result<Vec<T>, String>,
    {
        let started_at = Instant::now();
        // Never hold the registry mutex while waiting on a provider or parsing files.
        let provider_lock = self
            .provider_locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(request.provider.clone())
            .or_default()
            .clone();
        let _transaction = provider_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // If another instance is busy, the last atomically published cache is
        // still readable, but this scan must not publish a competing result.
        let writer = crate::persistence::lock_file(&request.cache_path);
        let (mut db, loaded) = match database::load(&request, writer.is_ok(), &self.cancelled) {
            Ok((db, loaded)) => (Some(db), loaded),
            Err(_) => (None, CacheLoad::Unavailable),
        };
        let replace = !matches!(loaded, CacheLoad::Valid(_));
        let (mut old_files, cache_status) = match loaded {
            CacheLoad::Valid(files) => (files, "hit"),
            CacheLoad::Legacy(files) => (files, "legacy"),
            CacheLoad::Unavailable => (BTreeMap::new(), "unavailable"),
            CacheLoad::Missing => (BTreeMap::new(), "cold"),
            CacheLoad::Corrupt => (BTreeMap::new(), "corrupt-rebuilt"),
            CacheLoad::Incompatible => (BTreeMap::new(), "incompatible-rebuilt"),
            CacheLoad::Forced => (BTreeMap::new(), "forced"),
        };

        let mut diagnostics = ScanDiagnostics {
            provider: request.provider.clone(),
            cache_status: cache_status.to_string(),
            forced: request.force,
            ..ScanDiagnostics::default()
        };
        let mut current_paths = BTreeMap::new();
        let mut observed_paths = BTreeSet::new();
        for path in std::mem::take(&mut request.files) {
            if self.cancelled.load(Ordering::Relaxed) {
                break;
            }
            match fingerprint(&path) {
                Ok(fingerprint) => {
                    observed_paths.insert(fingerprint.normalized_path.clone());
                    current_paths
                        .entry(fingerprint.normalized_path.clone())
                        .or_insert((path, fingerprint));
                }
                Err(_) => {
                    observed_paths.insert(normalize_existing_path(&path));
                    diagnostics.failed_files += 1;
                }
            }
        }
        diagnostics.total_files = observed_paths.len();
        diagnostics.deleted_files = old_files
            .keys()
            .filter(|path| !observed_paths.contains(*path))
            .count();

        let mut next_files = BTreeMap::new();
        let mut updated = BTreeSet::new();
        // Both BTreeMaps iterate in normalized path order. Keep the original
        // spellings for callers and move each parsed payload only after writing.
        let mut output_paths = Vec::with_capacity(current_paths.len());
        for (normalized_path, (path, initial_fingerprint)) in current_paths {
            if self.cancelled.load(Ordering::Relaxed) {
                break;
            }
            let entry = if let Some(entry) = old_files
                .remove(&normalized_path)
                .filter(|entry| entry.fingerprint == initial_fingerprint)
            {
                diagnostics.cache_hits += 1;
                entry
            } else {
                diagnostics.parsed_files += 1;
                let Ok((fingerprint, values)) =
                    parse_stable_file(&path, initial_fingerprint, &mut parse_file)
                else {
                    diagnostics.failed_files += 1;
                    continue;
                };
                if !replace {
                    updated.insert(normalized_path.clone());
                }
                CacheEntry {
                    fingerprint,
                    values,
                }
            };
            next_files.insert(normalized_path, entry);
            output_paths.push(path);
        }

        // A cancelled directory scan is not a deletion. Discard its partial
        // entries and leave the previously published cache untouched.
        if self.cancelled.load(Ordering::Relaxed) {
            diagnostics.cache_write_skipped = true;
            return ScanOutcome {
                files: Vec::new(),
                diagnostics,
            };
        }

        diagnostics.cache_hit_rate = if diagnostics.total_files == 0 {
            0.0
        } else {
            diagnostics.cache_hits as f64 / diagnostics.total_files as f64 * 100.0
        };
        // Entries still in old_files are absent from this scan. Never delete
        // them when enumeration, fingerprinting, or parsing was incomplete.
        let should_write = replace || !updated.is_empty() || !old_files.is_empty();
        diagnostics.cache_write_skipped = diagnostics.failed_files > 0;
        diagnostics.cache_write_succeeded = if !should_write || diagnostics.cache_write_skipped {
            true
        } else if writer
            .as_ref()
            .is_err_and(|err| err.kind() == std::io::ErrorKind::WouldBlock)
        {
            diagnostics.cache_status = "busy".into();
            false
        } else if let (Ok(_), Some(db)) = (&writer, db.as_mut()) {
            let changes = database::Changes {
                files: &next_files,
                updated: &updated,
                removed: &old_files,
                replace,
            };
            database::publish(db, &request, changes, &self.cancelled).is_ok()
        } else {
            false
        };
        drop(db);
        drop(writer);
        if self.cancelled.load(Ordering::Relaxed) {
            diagnostics.cache_write_skipped = true;
            return ScanOutcome {
                files: Vec::new(),
                diagnostics,
            };
        }
        diagnostics.elapsed_ms = started_at
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX);

        ScanOutcome {
            files: output_paths
                .into_iter()
                .zip(next_files.into_values())
                .map(|(path, entry)| ScannedFile {
                    path,
                    values: entry.values,
                })
                .collect(),
            diagnostics,
        }
    }
}

fn load_legacy<T>(request: &ScanRequest) -> CacheLoad<T>
where
    T: DeserializeOwned,
{
    if request.force {
        return CacheLoad::Forced;
    }
    let content = match fs::read_to_string(&request.cache_path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return CacheLoad::Missing,
        Err(_) => return CacheLoad::Corrupt,
    };
    let cache = match serde_json::from_str::<CacheFile<T>>(&content) {
        Ok(cache) => cache,
        Err(_) => {
            // A parser upgrade may change the payload type. Inspect the header
            // only on decode failure to keep the hot path single-pass.
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Version {
                schema_version: u32,
                parser_version: String,
            }
            return match serde_json::from_str::<Version>(&content) {
                Ok(version)
                    if version.schema_version != CACHE_SCHEMA_VERSION
                        || version.parser_version != request.parser_version =>
                {
                    CacheLoad::Incompatible
                }
                _ => CacheLoad::Corrupt,
            };
        }
    };
    if cache.schema_version != CACHE_SCHEMA_VERSION
        || cache.parser_version != request.parser_version
        || cache.provider != request.provider
        || cache.source_key != request.source_key
    {
        return CacheLoad::Incompatible;
    }
    CacheLoad::Legacy(cache.files)
}

fn parse_stable_file<T, F>(
    path: &Path,
    mut before: FileFingerprint,
    parse_file: &mut F,
) -> Result<(FileFingerprint, Vec<T>), String>
where
    F: FnMut(&Path) -> Result<Vec<T>, String>,
{
    for _ in 0..2 {
        let values = parse_file(path)?;
        let after = fingerprint(path)?;
        if before == after {
            return Ok((after, values));
        }
        before = after;
    }
    Err("file changed while it was being parsed".to_string())
}

fn fingerprint(path: &Path) -> Result<FileFingerprint, String> {
    let metadata = fs::metadata(path).map_err(|error| error.to_string())?;
    let main = FileStamp::from_metadata(&metadata)?;
    let mut auxiliary_files = Vec::new();
    if is_sqlite_path(path) {
        // SQLite readers can create or update the shared-memory index (-shm)
        // without changing database content. Only inspect data-bearing sidecars.
        for suffix in ["-wal", "-journal"] {
            let mut sidecar_name = path.as_os_str().to_os_string();
            sidecar_name.push(suffix);
            let sidecar_path = PathBuf::from(sidecar_name);
            match fs::metadata(&sidecar_path) {
                Ok(sidecar_metadata) => {
                    auxiliary_files.push((
                        suffix.to_owned(),
                        FileStamp::from_metadata(&sidecar_metadata)?,
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    Ok(FileFingerprint {
        normalized_path: normalize_existing_path(path),
        main,
        auxiliary_files,
    })
}

fn is_sqlite_path(path: &Path) -> bool {
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.eq_ignore_ascii_case("state.vscdb"))
        .unwrap_or(false)
    {
        return true;
    }
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            ["sqlite", "sqlite3", "db"].contains(&extension.to_ascii_lowercase().as_str())
        })
        .unwrap_or(false)
}

pub(crate) fn cache_source_key(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| normalize_existing_path(path))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn normalize_existing_path(path: &Path) -> String {
    let path = fs::canonicalize(path)
        .or_else(|_| {
            let parent = path.parent().ok_or(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "scan path has no parent",
            ))?;
            let file_name = path.file_name().ok_or(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "scan path has no file name",
            ))?;
            fs::canonicalize(parent).map(|parent| parent.join(file_name))
        })
        .unwrap_or_else(|_| path.to_path_buf());
    normalize_platform_path(&path)
}

fn normalize_platform_path(path: &Path) -> String {
    #[cfg(target_os = "windows")]
    {
        normalize_windows_path_text(&path.to_string_lossy())
    }

    #[cfg(not(target_os = "windows"))]
    {
        let mut output = PathBuf::new();
        for component in path.components() {
            match component {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    output.pop();
                }
                component => output.push(component.as_os_str()),
            }
        }
        output.to_string_lossy().to_string()
    }
}

#[cfg(any(test, target_os = "windows"))]
pub(crate) fn normalize_windows_path_text(value: &str) -> String {
    let mut replaced = value.replace('\\', "/");
    let lowercase = replaced.to_ascii_lowercase();
    if lowercase.starts_with("//?/unc/") {
        replaced = format!("//{}", &replaced[8..]);
    } else if lowercase.starts_with("//?/") {
        replaced = replaced[4..].to_string();
    }
    let is_unc = replaced.starts_with("//");
    let mut prefix = String::new();
    let mut rest = replaced.as_str();
    if is_unc {
        prefix.push_str("//");
        rest = rest.trim_start_matches('/');
    } else if replaced.as_bytes().get(1) == Some(&b':') {
        prefix.push_str(&replaced[..2].to_ascii_lowercase());
        rest = replaced[2..].trim_start_matches('/');
        prefix.push('/');
    }

    let mut parts = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part.to_ascii_lowercase()),
        }
    }
    format!("{prefix}{}", parts.join("/"))
}

#[cfg(test)]
pub(crate) mod tests {
    pub(crate) mod process;
    mod storage;
    use super::*;
    use std::{
        fs::File,
        io::Write,
        sync::atomic::{AtomicU64, AtomicUsize, Ordering},
        thread,
    };

    static FIXTURE_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn fixture_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ai-usage-cache-{name}-{}-{}",
            std::process::id(),
            FIXTURE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn request(dir: &Path, files: Vec<PathBuf>) -> ScanRequest {
        ScanRequest {
            provider: "fixture".to_string(),
            parser_version: "fixture-v1".to_string(),
            source_key: cache_source_key(&[dir.to_path_buf()]),
            cache_path: dir.join("cache.json"),
            files,
            force: false,
        }
    }

    fn legacy_fixture<T>(
        request: &ScanRequest,
        parse: impl Fn(&Path) -> Result<Vec<T>, String>,
    ) -> CacheFile<T> {
        CacheFile {
            schema_version: CACHE_SCHEMA_VERSION,
            provider: request.provider.clone(),
            source_key: request.source_key.clone(),
            parser_version: request.parser_version.clone(),
            files: request
                .files
                .iter()
                .map(|path| {
                    let fingerprint = fingerprint(path).unwrap();
                    let values = parse(path).unwrap();
                    (
                        fingerprint.normalized_path.clone(),
                        CacheEntry {
                            fingerprint,
                            values,
                        },
                    )
                })
                .collect(),
        }
    }

    pub(crate) fn seed_legacy<T: Serialize>(
        req: &ScanRequest,
        parse: impl Fn(&Path) -> Result<Vec<T>, String>,
    ) {
        crate::persistence::write_compact_json_file(&req.cache_path, &legacy_fixture(req, parse))
            .unwrap();
    }

    fn parse_number(path: &Path) -> Result<Vec<u64>, String> {
        fs::read_to_string(path)
            .map_err(|error| error.to_string())?
            .trim()
            .parse::<u64>()
            .map(|value| vec![value])
            .map_err(|error| error.to_string())
    }

    fn semantic_stats(threads: Vec<crate::Thread>) -> serde_json::Value {
        let now = chrono::DateTime::parse_from_rfc3339("2026-07-17T12:00:00.000+08:00")
            .unwrap()
            .with_timezone(&chrono::Local);
        let stats = crate::build_stats_from_threads(
            threads,
            now,
            30,
            crate::Account {
                display_name: "Fixture".to_string(),
                initials: "FX".to_string(),
                plan_type: None,
                plan_label: "Fixture".to_string(),
                plan_monthly_usd: None,
            },
            None,
            None,
            false,
            serde_json::json!({}),
        );
        let mut value = serde_json::to_value(stats).unwrap();
        value["generatedAt"] = serde_json::Value::Null;
        value
    }

    fn write_claude_fixture(path: &Path, session_id: &str, tokens: u64) {
        let rows = [
            serde_json::json!({
                "sessionId": session_id,
                "timestamp": "2026-07-17T01:00:00.000Z",
                "cwd": "/fixture/project"
            }),
            serde_json::json!({
                "sessionId": session_id,
                "type": "assistant",
                "timestamp": "2026-07-17T02:00:00.000Z",
                "message": {
                    "id": format!("message-{session_id}"),
                    "model": "claude-fixture",
                    "usage": { "input_tokens": tokens }
                }
            }),
        ];
        let mut file = File::create(path).unwrap();
        for row in rows {
            writeln!(file, "{row}").unwrap();
        }
    }

    #[test]
    fn mixed_cache_hits_and_failures_keep_non_clone_values_with_original_paths() {
        #[derive(Serialize, Deserialize)]
        struct Payload(u64);
        let dir = fixture_dir("paths");
        let a = dir.join("a");
        let b = dir.join("b");
        let c = dir.join("c");
        fs::write(&a, "1").unwrap();
        fs::write(&b, "invalid").unwrap();
        fs::write(&c, "3").unwrap();
        let store = ScanCacheStore::default();
        let parse = |path: &Path| {
            parse_number(path).map(|numbers| numbers.into_iter().map(Payload).collect())
        };
        store.scan(request(&dir, vec![c.clone()]), parse);
        let result = store.scan(request(&dir, vec![c.clone(), b, a.clone()]), parse);
        assert_eq!(result.diagnostics.cache_hits, 1);
        assert_eq!(result.diagnostics.failed_files, 1);
        assert_eq!(
            result
                .files
                .into_iter()
                .map(|file| (file.path, file.values[0].0))
                .collect::<Vec<_>>(),
            vec![(a, 1), (c, 3)]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cold_hot_and_incremental_results_are_equivalent() {
        let dir = fixture_dir("equivalence");
        let first = dir.join("first.jsonl");
        let second = dir.join("second.jsonl");
        fs::write(&first, "10").unwrap();
        fs::write(&second, "20").unwrap();
        let store = ScanCacheStore::default();

        let cold = store.scan(
            request(&dir, vec![first.clone(), second.clone()]),
            parse_number,
        );
        assert_eq!(cold.clone().into_values(), vec![10, 20]);
        assert_eq!(cold.diagnostics.parsed_files, 2);
        assert_eq!(cold.diagnostics.cache_hits, 0);

        let hot = store.scan(
            request(&dir, vec![first.clone(), second.clone()]),
            parse_number,
        );
        assert_eq!(hot.clone().into_values(), vec![10, 20]);
        assert_eq!(hot.diagnostics.cache_hits, 2);
        assert_eq!(hot.diagnostics.parsed_files, 0);

        let third = dir.join("third.jsonl");
        fs::write(&third, "30").unwrap();
        fs::write(&first, "100").unwrap();
        let changed = store.scan(
            request(&dir, vec![first.clone(), second.clone(), third.clone()]),
            parse_number,
        );
        assert_eq!(changed.clone().into_values(), vec![100, 20, 30]);
        assert_eq!(changed.diagnostics.cache_hits, 1);
        assert_eq!(changed.diagnostics.parsed_files, 2);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cold_hot_incremental_and_forced_provider_stats_are_equivalent() {
        let dir = fixture_dir("provider-equivalence");
        let first = dir.join("first.jsonl");
        let second = dir.join("second.jsonl");
        write_claude_fixture(&first, "first", 10);
        write_claude_fixture(&second, "second", 20);
        let store = ScanCacheStore::default();
        let parse = |path: &Path| crate::read_claude_session(path).map(|thread| vec![thread]);

        let cold = store.scan(request(&dir, vec![first.clone(), second.clone()]), parse);
        let hot = store.scan(request(&dir, vec![first.clone(), second.clone()]), parse);
        assert_eq!(
            semantic_stats(cold.clone().into_values()),
            semantic_stats(hot.clone().into_values())
        );
        assert_eq!(hot.diagnostics.cache_hits, 2);

        write_claude_fixture(&first, "first", 100);
        let incremental = store.scan(request(&dir, vec![first.clone(), second.clone()]), parse);
        let mut forced_request = request(&dir, vec![first, second]);
        forced_request.force = true;
        let forced = store.scan(forced_request, parse);
        assert_eq!(
            semantic_stats(incremental.clone().into_values()),
            semantic_stats(forced.clone().into_values())
        );
        assert_eq!(incremental.diagnostics.cache_hits, 1);
        assert_eq!(incremental.diagnostics.parsed_files, 1);

        fs::remove_file(dir.join("second.jsonl")).unwrap();
        let remaining_file = dir.join("first.jsonl");
        let deleted = store.scan(request(&dir, vec![remaining_file.clone()]), parse);
        let mut forced_after_delete = request(&dir, vec![remaining_file]);
        forced_after_delete.force = true;
        let forced_after_delete = store.scan(forced_after_delete, parse);
        assert_eq!(
            semantic_stats(deleted.clone().into_values()),
            semantic_stats(forced_after_delete.into_values())
        );
        assert_eq!(deleted.diagnostics.deleted_files, 1);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn append_truncate_replace_and_delete_invalidate_entries() {
        let dir = fixture_dir("mutations");
        let path = dir.join("session.jsonl");
        fs::write(&path, "1").unwrap();
        let store = ScanCacheStore::default();
        store.scan(request(&dir, vec![path.clone()]), parse_number);

        fs::write(&path, "12").unwrap();
        let appended = store.scan(request(&dir, vec![path.clone()]), parse_number);
        assert_eq!(appended.clone().into_values(), vec![12]);
        assert_eq!(appended.diagnostics.parsed_files, 1);

        fs::write(&path, "2").unwrap();
        let truncated = store.scan(request(&dir, vec![path.clone()]), parse_number);
        assert_eq!(truncated.clone().into_values(), vec![2]);
        assert_eq!(truncated.diagnostics.parsed_files, 1);

        let replacement = dir.join("replacement.tmp");
        fs::write(&replacement, "300").unwrap();
        fs::rename(&replacement, &path).unwrap();
        let replaced = store.scan(request(&dir, vec![path.clone()]), parse_number);
        assert_eq!(replaced.clone().into_values(), vec![300]);
        assert_eq!(replaced.diagnostics.parsed_files, 1);

        fs::remove_file(&path).unwrap();
        let deleted = store.scan(request(&dir, Vec::new()), parse_number);
        assert!(deleted.clone().into_values().is_empty());
        assert_eq!(deleted.diagnostics.deleted_files, 1);

        fs::remove_dir_all(dir).unwrap();
    }

    fn replace_preserving_modified(path: &Path, text: &str) {
        let original = fs::metadata(path).unwrap();
        assert_eq!(original.len(), text.len() as u64);
        let replacement = path.with_extension("replacement");
        let mut file = File::create(&replacement).unwrap();
        file.write_all(text.as_bytes()).unwrap();
        file.set_modified(original.modified().unwrap()).unwrap();
        drop(file);
        fs::rename(replacement, path).unwrap();
        assert_eq!(
            fs::metadata(path).unwrap().modified().unwrap(),
            original.modified().unwrap()
        );
    }

    #[test]
    fn equal_size_replacement_invalidates_session_and_sqlite_sidecar() {
        let dir = fixture_dir("same-mtime");
        let session = dir.join("session.jsonl");
        let database = dir.join("state.vscdb");
        let wal = dir.join("state.vscdb-wal");
        fs::write(&session, "12").unwrap();
        fs::write(&database, "34").unwrap();
        fs::write(&wal, "56").unwrap();
        let store = ScanCacheStore::default();
        let scan = || {
            store.scan(
                request(&dir, vec![session.clone(), database.clone()]),
                |path| {
                    if path == database && wal.exists() {
                        parse_number(&wal)
                    } else {
                        parse_number(path)
                    }
                },
            )
        };
        assert_eq!(scan().into_values(), vec![12, 56]);
        assert_eq!(scan().diagnostics.cache_hits, 2);
        replace_preserving_modified(&session, "21");
        replace_preserving_modified(&wal, "65");
        let replaced = scan();
        assert_eq!(replaced.diagnostics.cache_hits, 0);
        assert_eq!(replaced.into_values(), vec![21, 65]);
        assert_eq!(scan().diagnostics.cache_hits, 2);
        fs::remove_file(&wal).unwrap();
        let checkpointed = scan();
        assert_eq!(checkpointed.diagnostics.cache_hits, 1);
        assert_eq!(checkpointed.into_values(), vec![21, 34]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sqlite_transient_shared_memory_does_not_invalidate_unchanged_data() {
        let dir = fixture_dir("sqlite-shm");
        let db = dir.join("state.db");
        let shm = dir.join("state.db-shm");
        let store = ScanCacheStore::default();
        fs::write(&db, "41").unwrap();
        let request = request(&dir, vec![db]);
        let mut reads = 0;
        let first = store.scan(request.clone(), |path| {
            reads += 1;
            fs::write(&shm, reads.to_string()).unwrap();
            parse_number(path)
        });
        assert_eq!(first.into_values(), vec![41]);
        assert_eq!(reads, 1);
        fs::remove_file(shm).unwrap();
        assert_eq!(
            store
                .scan(request.clone(), parse_number)
                .diagnostics
                .cache_hits,
            1
        );
        fs::write(dir.join("state.db-journal"), "pending").unwrap();
        let changed = store.scan(request, parse_number);
        assert_eq!(changed.diagnostics.parsed_files, 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn live_wal_commit_invalidates_cache_before_main_database_checkpoint() {
        use rusqlite::{Connection, OpenFlags};
        let dir = fixture_dir("sqlite-commit");
        let db = dir.join("state.vscdb");
        let writer = Connection::open(&db).unwrap();
        writer.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE events (n INTEGER); INSERT INTO events VALUES (4);").unwrap();
        let store = ScanCacheStore::default();
        let scan = || {
            store.scan(request(&dir, vec![db.clone()]), |path| {
                Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .and_then(|reader| {
                        reader.query_row("SELECT n FROM events", [], |row| row.get::<_, i64>(0))
                    })
                    .map(|n| vec![n])
                    .map_err(|error| error.to_string())
            })
        };
        assert_eq!(scan().into_values(), vec![4]);
        assert_eq!(scan().diagnostics.cache_hits, 1);
        let base = fs::read(&db).unwrap();
        writer.execute("UPDATE events SET n=9", []).unwrap();
        assert_eq!(fs::read(&db).unwrap(), base);
        let changed = scan();
        assert_eq!(changed.diagnostics.parsed_files, 1);
        assert_eq!(changed.into_values(), vec![9]);
        assert_eq!(scan().diagnostics.cache_hits, 1);
        drop(writer);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sqlite_sidecar_changes_invalidate_the_main_file_entry() {
        let dir = fixture_dir("sqlite-sidecar");
        let database = dir.join("state.db");
        let wal = dir.join("state.db-wal");
        fs::write(&database, "41").unwrap();
        fs::write(&wal, "first wal state").unwrap();
        let store = ScanCacheStore::default();
        store.scan(request(&dir, vec![database.clone()]), parse_number);

        let hot = store.scan(request(&dir, vec![database.clone()]), parse_number);
        assert_eq!(hot.diagnostics.cache_hits, 1);
        fs::write(&wal, "a newer and larger wal state").unwrap();
        let invalidated = store.scan(request(&dir, vec![database]), parse_number);
        assert_eq!(invalidated.diagnostics.cache_hits, 0);
        assert_eq!(invalidated.diagnostics.parsed_files, 1);
        assert_eq!(invalidated.into_values(), vec![41]);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_changes_during_parsing_is_retried_before_caching() {
        let dir = fixture_dir("changes-during-parse");
        let path = dir.join("session.jsonl");
        fs::write(&path, "21").unwrap();
        let store = ScanCacheStore::default();
        let mut attempts = 0_usize;

        let outcome = store.scan(request(&dir, vec![path.clone()]), |path| {
            attempts += 1;
            let values = parse_number(path)?;
            if attempts == 1 {
                fs::write(path, "222").map_err(|error| error.to_string())?;
            }
            Ok(values)
        });

        assert_eq!(attempts, 2);
        assert_eq!(outcome.into_values(), vec![222]);
        let hot = store.scan(request(&dir, vec![path]), parse_number);
        assert_eq!(hot.diagnostics.cache_hits, 1);
        assert_eq!(hot.into_values(), vec![222]);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_and_incompatible_caches_rebuild_without_old_data() {
        let dir = fixture_dir("recovery");
        let path = dir.join("session.jsonl");
        fs::write(&path, "7").unwrap();
        let store = ScanCacheStore::default();
        store.scan(request(&dir, vec![path.clone()]), parse_number);

        rusqlite::Connection::open(dir.join("cache.dial-cache"))
            .unwrap()
            .execute("UPDATE entries SET data=x'FF'", [])
            .unwrap();
        fs::write(&path, "88").unwrap();
        let corrupt = store.scan(request(&dir, vec![path.clone()]), parse_number);
        assert_eq!(corrupt.clone().into_values(), vec![88]);
        assert_eq!(corrupt.diagnostics.cache_status, "corrupt-rebuilt");
        assert_eq!(corrupt.diagnostics.cache_hits, 0);

        let mut upgraded = request(&dir, vec![path.clone()]);
        upgraded.parser_version = "fixture-v2".to_string();
        let incompatible = store.scan(upgraded, |path| Ok(vec![fs::read_to_string(path).unwrap()]));
        assert_eq!(incompatible.clone().into_values(), vec!["88"]);
        assert_eq!(
            incompatible.diagnostics.cache_status,
            "incompatible-rebuilt"
        );
        assert_eq!(incompatible.diagnostics.cache_hits, 0);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn imports_pretty_and_compact_v2_without_reparsing_or_modifying_legacy() {
        for pretty in [true, false] {
            let dir = fixture_dir("legacy");
            let path = dir.join("session.jsonl");
            fs::write(&path, "7").unwrap();
            let req = request(&dir, vec![path.clone()]);
            let legacy = legacy_fixture(&req, parse_number);
            if pretty {
                crate::persistence::write_json_file(&req.cache_path, &legacy).unwrap();
            } else {
                crate::persistence::write_compact_json_file(&req.cache_path, &legacy).unwrap();
            }
            let original = fs::read(&req.cache_path).unwrap();
            let store = ScanCacheStore::default();
            let imported = store.scan(req.clone(), parse_number);
            assert_eq!(imported.diagnostics.cache_status, "legacy");
            assert_eq!(imported.diagnostics.cache_hits, 1);
            assert_eq!(imported.into_values(), [7]);
            let hot = store.scan(req.clone(), parse_number);
            assert_eq!(hot.diagnostics.cache_status, "hit");
            assert_eq!(hot.diagnostics.cache_hits, 1);
            fs::write(&path, "88").unwrap();
            let changed = store.scan(req.clone(), parse_number);
            assert_eq!(changed.diagnostics.parsed_files, 1);
            assert!(changed.diagnostics.cache_write_succeeded);
            assert_eq!(fs::read(&req.cache_path).unwrap(), original);
            assert_eq!(store.scan(req, parse_number).into_values(), [88]);
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn legacy_fingerprints_trigger_a_single_incompatible_rebuild() {
        let dir = fixture_dir("upgrade");
        let file = dir.join("session.jsonl");
        fs::write(&file, "42").unwrap();
        let req = request(&dir, vec![file]);
        let store = ScanCacheStore::default();
        let mut cache = serde_json::to_value(legacy_fixture(&req, parse_number)).unwrap();
        cache["schemaVersion"] = serde_json::json!(1);
        for entry in cache["files"].as_object_mut().unwrap().values_mut() {
            entry["fingerprint"] = serde_json::json!({
                "normalizedPath":"legacy","size":2,
                "modifiedSecs":0,"modifiedNanos":0,"auxiliaryFiles":[]
            });
        }
        fs::write(&req.cache_path, cache.to_string()).unwrap();
        let upgraded = store.scan(req.clone(), parse_number);
        assert_eq!(upgraded.diagnostics.cache_status, "incompatible-rebuilt");
        assert_eq!(upgraded.diagnostics.parsed_files, 1);
        assert_eq!(store.scan(req, parse_number).diagnostics.cache_hits, 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parse_failures_do_not_reuse_or_permanently_cache_old_results() {
        let dir = fixture_dir("failure");
        let path = dir.join("session.jsonl");
        fs::write(&path, "5").unwrap();
        let store = ScanCacheStore::default();
        store.scan(request(&dir, vec![path.clone()]), parse_number);
        let complete_cache = fs::read(dir.join("cache.dial-cache")).unwrap();

        fs::write(&path, "invalid").unwrap();
        let failed = store.scan(request(&dir, vec![path.clone()]), parse_number);
        assert!(failed.clone().into_values().is_empty());
        assert_eq!(failed.diagnostics.failed_files, 1);
        assert_eq!(failed.diagnostics.cache_hits, 0);
        assert!(failed.diagnostics.cache_write_skipped);
        assert_eq!(
            fs::read(dir.join("cache.dial-cache")).unwrap(),
            complete_cache
        );

        fs::write(&path, "9").unwrap();
        let recovered = store.scan(request(&dir, vec![path.clone()]), parse_number);
        assert_eq!(recovered.clone().into_values(), vec![9]);
        assert_eq!(recovered.diagnostics.parsed_files, 1);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fingerprint_failures_preserve_cache_and_are_not_reported_as_deletions() {
        let dir = fixture_dir("fingerprint-failure");
        let path = dir.join("session.jsonl");
        fs::write(&path, "5").unwrap();
        let store = ScanCacheStore::default();
        store.scan(request(&dir, vec![path.clone()]), parse_number);
        let complete_cache = fs::read(dir.join("cache.dial-cache")).unwrap();

        fs::remove_file(&path).unwrap();
        let failed = store.scan(request(&dir, vec![path]), parse_number);

        assert_eq!(failed.diagnostics.total_files, 1);
        assert_eq!(failed.diagnostics.failed_files, 1);
        assert_eq!(failed.diagnostics.deleted_files, 0);
        assert!(failed.diagnostics.cache_write_skipped);
        assert_eq!(
            fs::read(dir.join("cache.dial-cache")).unwrap(),
            complete_cache
        );

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn force_mode_reparses_all_files() {
        let dir = fixture_dir("force");
        let path = dir.join("session.jsonl");
        fs::write(&path, "11").unwrap();
        let store = ScanCacheStore::default();
        store.scan(request(&dir, vec![path.clone()]), parse_number);

        let mut forced_request = request(&dir, vec![path]);
        forced_request.force = true;
        let forced = store.scan(forced_request, parse_number);
        assert_eq!(forced.diagnostics.cache_status, "forced");
        assert_eq!(forced.diagnostics.cache_hits, 0);
        assert_eq!(forced.diagnostics.parsed_files, 1);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn busy_cache_does_not_overwrite_another_writer_or_hide_new_values() {
        let dir = fixture_dir("busy");
        let file = dir.join("session.jsonl");
        let request = request(&dir, vec![file.clone()]);
        let store = ScanCacheStore::default();
        fs::write(&file, "7").unwrap();
        store.scan(request.clone(), parse_number);
        let before = fs::read(request.cache_path.with_extension("dial-cache")).unwrap();
        let guard = crate::persistence::lock_file(&request.cache_path).unwrap();
        fs::write(&file, "88").unwrap();
        let busy = store.scan(request.clone(), parse_number);
        assert_eq!(busy.files[0].values, vec![88]);
        assert!(!busy.diagnostics.cache_write_succeeded);
        assert_eq!(busy.diagnostics.cache_status, "busy");
        assert_eq!(
            fs::read(request.cache_path.with_extension("dial-cache")).unwrap(),
            before
        );
        drop(guard);
        assert_eq!(
            store
                .scan(request.clone(), parse_number)
                .diagnostics
                .parsed_files,
            1
        );
        assert_eq!(store.scan(request, parse_number).diagnostics.cache_hits, 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn independent_providers_can_parse_concurrently() {
        use std::{sync::mpsc, time::Duration};
        let dir = fixture_dir("parallel");
        let file = dir.join("session.jsonl");
        fs::write(&file, "1").unwrap();
        let one = request(&dir, vec![file]);
        let mut two = one.clone();
        two.provider = "another".into();
        two.cache_path = dir.join("another.json");
        let store = ScanCacheStore::default();
        let (started, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        thread::scope(|scope| {
            let cache = &store;
            let first = scope.spawn(move || {
                cache.scan(one, |path| {
                    started.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(2))
                        .map_err(|err| err.to_string())?;
                    parse_number(path)
                })
            });
            ready.recv_timeout(Duration::from_secs(2)).unwrap();
            let second = store.scan(two, |path| {
                release.send(()).map_err(|err| err.to_string())?;
                parse_number(path)
            });
            assert_eq!(first.join().unwrap().into_values(), vec![1]);
            assert_eq!(second.into_values(), vec![1]);
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_scans_share_one_serialized_cache_transaction() {
        let dir = fixture_dir("concurrent");
        let path = dir.join("session.jsonl");
        fs::write(&path, "42").unwrap();
        let store = Arc::new(ScanCacheStore::default());
        let parses = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let store = store.clone();
            let parses = parses.clone();
            let dir = dir.clone();
            let path = path.clone();
            handles.push(thread::spawn(move || {
                store.scan(request(&dir, vec![path]), |path| {
                    parses.fetch_add(1, Ordering::SeqCst);
                    parse_number(path)
                })
            }));
        }
        let outcomes = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(parses.load(Ordering::SeqCst), 1);
        assert!(outcomes
            .iter()
            .all(|outcome| outcome.clone().into_values() == vec![42]));
        assert_eq!(
            outcomes
                .iter()
                .map(|outcome| outcome.diagnostics.cache_hits)
                .sum::<usize>(),
            1
        );

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn windows_paths_are_separator_and_case_stable() {
        assert_eq!(
            normalize_windows_path_text(r"C:\Users\Example\.codex\sessions\..\rollout.jsonl"),
            "c:/users/example/.codex/rollout.jsonl"
        );
        assert_eq!(
            normalize_windows_path_text(r"\\Server\Share\Logs\SESSION.JSONL"),
            "//server/share/logs/session.jsonl"
        );
        assert_eq!(
            normalize_windows_path_text(r"\\?\C:\Users\Example\Logs\session.jsonl"),
            "c:/users/example/logs/session.jsonl"
        );
        assert_eq!(
            normalize_windows_path_text(r"\\?\UNC\Server\Share\Logs\session.jsonl"),
            "//server/share/logs/session.jsonl"
        );
    }

    #[test]
    fn write_interruption_sibling_does_not_poison_valid_cache() {
        let dir = fixture_dir("interrupted");
        let path = dir.join("session.jsonl");
        fs::write(&path, "17").unwrap();
        let store = ScanCacheStore::default();
        store.scan(request(&dir, vec![path.clone()]), parse_number);
        let mut interrupted = File::create(dir.join(".cache.json.interrupted.tmp")).unwrap();
        interrupted.write_all(b"{partial").unwrap();

        let hot = store.scan(request(&dir, vec![path]), parse_number);
        assert_eq!(hot.clone().into_values(), vec![17]);
        assert_eq!(hot.diagnostics.cache_hits, 1);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "benchmark-style controlled fixture"]
    fn controlled_fixture_reports_cold_and_hot_metrics() {
        let dir = fixture_dir("metrics");
        let mut files = Vec::new();
        for index in 0..2_000_u64 {
            let path = dir.join(format!("session-{index:04}.jsonl"));
            fs::write(&path, index.to_string()).unwrap();
            files.push(path);
        }
        let store = ScanCacheStore::default();
        let cold = store.scan(request(&dir, files.clone()), parse_number);
        let hot = store.scan(request(&dir, files), parse_number);

        eprintln!(
            "controlled_fixture files={} cold_ms={} cold_parsed={} hot_ms={} hot_hits={} hot_parsed={}",
            cold.diagnostics.total_files,
            cold.diagnostics.elapsed_ms,
            cold.diagnostics.parsed_files,
            hot.diagnostics.elapsed_ms,
            hot.diagnostics.cache_hits,
            hot.diagnostics.parsed_files,
        );
        assert_eq!(cold.diagnostics.parsed_files, 2_000);
        assert_eq!(hot.diagnostics.cache_hits, 2_000);
        assert_eq!(hot.diagnostics.parsed_files, 0);
        assert_eq!(cold.into_values(), hot.into_values());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelled_scans_leave_complete_cache_and_stop_before_next_file() {
        let dir = fixture_dir("cancel");
        let files = [dir.join("a"), dir.join("b")];
        for file in &files {
            fs::write(file, "5").unwrap();
        }
        let req = request(&dir, files.to_vec());
        let store = ScanCacheStore::default();
        store.scan(req.clone(), parse_number);
        let before = fs::read(req.cache_path.with_extension("dial-cache")).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut forced = req.clone();
        forced.force = true;
        let mut calls = 0;
        let outcome = store.for_job(cancel.clone()).scan(forced, |path| {
            cancel.store(true, Ordering::Relaxed);
            calls += 1;
            parse_number(path)
        });
        assert_eq!(calls, 1);
        assert!(outcome.files.is_empty());
        assert!(outcome.diagnostics.cache_write_skipped);
        assert_eq!(
            before,
            fs::read(req.cache_path.with_extension("dial-cache")).unwrap()
        );
        assert_eq!(store.scan(req, parse_number).diagnostics.cache_hits, 2);
        fs::remove_dir_all(dir).unwrap();
    }
}
