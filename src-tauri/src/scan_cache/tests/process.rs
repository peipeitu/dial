//! Exercise the real cache writer across process boundaries. A normal panic or
//! dropped transaction would roll back cleanly and never test a hot journal.
use super::{fixture_dir, parse_number, request, CacheEntry, ScanCacheStore, ScanRequest};
use std::{
    cell::Cell,
    env, fs,
    path::{Path, PathBuf},
    process::{self, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const TEST: &str = "scan_cache::tests::process::recover_interrupted_transaction";
const CHILD: &str = "DIAL_CACHE_PROCESS_FIXTURE";
const CRASH: i32 = 71;
const DONE: i32 = 72;

thread_local! {
    static CRASH_BEFORE_COMMIT: Cell<bool> = const { Cell::new(false) };
}

pub(in crate::scan_cache) fn before_commit(tx: &rusqlite::Transaction<'_>) {
    if CRASH_BEFORE_COMMIT.get() {
        // Spill dirty pages into the main file before skipping every destructor.
        tx.cache_flush().unwrap();
        process::exit(CRASH);
    }
}

fn next_generation(dir: &Path) -> ScanRequest {
    request(dir, vec![dir.join("a"), dir.join("b"), dir.join("d")])
}

fn prepare() -> PathBuf {
    let dir = fixture_dir("process").canonicalize().unwrap();
    for (name, value) in [("a", "1"), ("b", "2"), ("c", "3")] {
        fs::write(dir.join(name), value).unwrap();
    }
    let initial = request(&dir, vec![dir.join("a"), dir.join("b"), dir.join("c")]);
    let result = ScanCacheStore::default().scan(initial, parse_number);
    assert!(result.diagnostics.cache_write_succeeded);
    assert_eq!(result.into_values(), [1, 2, 3]);
    fs::write(dir.join("a"), "111").unwrap();
    fs::remove_file(dir.join("c")).unwrap();
    fs::write(dir.join("d"), "4").unwrap();
    dir
}

pub(crate) fn run_child(dir: &Path, test: &str, mode: &str) {
    let expected = if mode == "interrupt" { CRASH } else { DONE };
    let mut child = Command::new(env::current_exe().unwrap())
        .current_dir(dir)
        .args(["--exact", test, "--include-ignored", "--nocapture"])
        .env(CHILD, mode)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            // A filter that accidentally ran zero tests would exit with code 0.
            assert_eq!(status.code(), Some(expected), "{mode}");
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("cache subprocess timed out: {mode}");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

pub(crate) fn as_child(prefix: &str, scan: impl FnOnce(PathBuf, &str)) {
    let Ok(mode) = env::var(CHILD) else { return };
    let dir = env::current_dir().unwrap().canonicalize().unwrap();
    assert_eq!(
        dir.parent().unwrap(),
        env::temp_dir().canonicalize().unwrap()
    );
    assert!(dir
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with(prefix));
    assert!(matches!(mode.as_str(), "interrupt" | "commit" | "busy"));
    CRASH_BEFORE_COMMIT.set(mode == "interrupt");
    scan(dir, &mode);
    process::exit(DONE);
}

fn child_scan(dir: PathBuf, mode: &str) {
    let result = ScanCacheStore::default().scan(next_generation(&dir), parse_number);
    assert_eq!(result.diagnostics.cache_hits, 1);
    assert_eq!(result.diagnostics.parsed_files, 2);
    assert_eq!(result.diagnostics.deleted_files, 1);
    assert!(!result.diagnostics.cache_write_skipped);
    assert_eq!(result.diagnostics.cache_write_succeeded, mode == "commit");
    assert_eq!(result.into_values(), [111, 2, 4]);
}

fn persisted_values(db: &Path) -> Vec<u64> {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let mut stmt = conn
        .prepare("SELECT data FROM entries ORDER BY path")
        .unwrap();
    stmt.query_map([], |row| row.get::<_, Vec<u8>>(0))
        .unwrap()
        .flat_map(|row| {
            serde_json::from_slice::<CacheEntry<u64>>(&row.unwrap())
                .unwrap()
                .values
        })
        .collect()
}

#[test]
fn recover_interrupted_transaction() {
    as_child("ai-usage-cache-process-", child_scan);

    let dir = prepare();
    let req = next_generation(&dir);
    let db = req.cache_path.with_extension("dial-cache");
    let before = fs::read(&db).unwrap();
    run_child(&dir, TEST, "interrupt");
    let journal = db.with_extension("dial-cache-journal");
    let metadata = fs::metadata(&journal).unwrap();
    assert!(metadata.len() > 512);
    assert_ne!(
        fs::read(&db).unwrap(),
        before,
        "no dirty pages were spilled"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in [fs::metadata(&db).unwrap(), metadata] {
            assert_eq!(file.permissions().mode() & 0o077, 0);
        }
    }

    // Let production code reopen the hot journal first. A failed source read
    // prevents the scan itself from replacing the recovered generation.
    let recovered = ScanCacheStore::default().scan(req.clone(), |_| {
        Err::<Vec<u64>, _>("synthetic read error".to_string())
    });
    assert!(recovered.diagnostics.cache_write_skipped);
    assert_eq!(recovered.diagnostics.cache_hits, 1);
    assert_eq!(recovered.diagnostics.deleted_files, 1);
    assert_eq!(recovered.into_values(), [2]);
    assert!(!journal.exists());
    assert_eq!(persisted_values(&db), [1, 2, 3]);

    run_child(&dir, TEST, "commit");
    assert!(!journal.exists());
    assert_eq!(persisted_values(&db), [111, 2, 4]);
    let hot = ScanCacheStore::default().scan(req, parse_number);
    assert_eq!(hot.diagnostics.cache_hits, 3);
    assert_eq!(hot.into_values(), [111, 2, 4]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn contending_process_returns_new_values_without_publishing() {
    let dir = prepare();
    let req = next_generation(&dir);
    let db = req.cache_path.with_extension("dial-cache");
    let mut launched = false;
    let result = ScanCacheStore::default().scan(req, |path| {
        if !launched {
            launched = true;
            // The parent owns the normal scan lock for this entire callback.
            run_child(&dir, TEST, "busy");
            assert_eq!(persisted_values(&db), [1, 2, 3]);
        }
        parse_number(path)
    });
    assert!(launched && result.diagnostics.cache_write_succeeded);
    assert_eq!(result.into_values(), [111, 2, 4]);
    assert_eq!(persisted_values(&db), [111, 2, 4]);
    fs::remove_dir_all(dir).unwrap();
}
