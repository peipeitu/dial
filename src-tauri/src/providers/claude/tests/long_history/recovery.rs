use super::*;
use crate::scan_cache::tests::{process, seed_legacy};

const TEST: &str = "providers::claude::tests::long_history::recovery::long_storage_recovery";

#[test]
#[ignore = "synthetic 420-day cache import, writer contention and crash recovery"]
fn long_storage_recovery() {
    process::as_child("ai-usage-test-", |dir, mode| {
        // Only the parent owns the fixture, even if a child assertion panics.
        let history = std::mem::ManuallyDrop::new(History(dir));
        let (threads, scan) = scan_claude_files(&ScanCacheStore::default(), history.request(false));
        // The interrupt child must have exited in the pre-commit hook.
        assert_eq!(mode, "busy");
        assert!(!scan.cache_write_succeeded && !scan.cache_write_skipped);
        assert_eq!(
            (scan.cache_hits, scan.parsed_files, scan.deleted_files),
            (2938, 2, 1)
        );
        assert_eq!(
            threads.iter().map(|t| t.tokens_used).sum::<u64>(),
            100_808 * TOKENS_PER_EVENT
        );
    });

    let history = History::generate();
    let req = history.request(false);
    seed_legacy(&req, |path| read_claude_log(path).map(|log| vec![log]));
    let legacy = fs::read(&req.cache_path).unwrap();
    let journal = req.cache_path.with_extension("dial-cache-journal");
    process::run_child(&history.0, TEST, "interrupt");
    assert!(journal.exists());
    assert_eq!(fs::read(&req.cache_path).unwrap(), legacy);
    eprintln!(
        "legacy-import interrupted=true legacy_bytes={}",
        legacy.len()
    );
    drop(legacy);
    let (old, imported) = history.measure("legacy-import", false, 0);
    assert_eq!(imported.cache_status, "legacy");
    assert_eq!(imported.cache_hits, 2940);
    let (hot, read) = history.measure("imported-hot", false, 0);
    assert_eq!(read.cache_status, "hit");
    assert_eq!(read.cache_hits, 2940);
    assert_eq!(hot, old);

    history.change();
    let lock = crate::persistence::lock_file(&req.cache_path).unwrap();
    process::run_child(&history.0, TEST, "busy");
    drop(lock);
    process::run_child(&history.0, TEST, "interrupt");
    assert!(fs::metadata(&journal).unwrap().len() > 512);

    // The restored old generation must need precisely the original changes.
    // A competing commit, partial publish or legacy fallback would differ.
    let (new, recovered) = history.measure("recovered", false, 8);
    assert!(!journal.exists());
    assert_eq!(recovered.cache_status, "hit");
    assert_eq!(
        (
            recovered.cache_hits,
            recovered.parsed_files,
            recovered.deleted_files
        ),
        (2938, 2, 1)
    );
    let (hot, read) = history.measure("recovered-hot", false, 8);
    assert_eq!(read.cache_hits, 2940);
    assert_eq!(hot, new);
    assert_eq!(history.measure("verified-rebuild", true, 8).0, new);
}
