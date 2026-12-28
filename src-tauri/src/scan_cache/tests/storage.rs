use super::*;
use rusqlite::Connection;

#[test]
fn failed_import_retries_legacy_and_never_resurrects_it_after_publication() {
    let dir = fixture_dir("import");
    let first = dir.join("first");
    let second = dir.join("second");
    fs::write(&first, "1").unwrap();
    fs::write(&second, "2").unwrap();
    let req = request(&dir, vec![first.clone(), second.clone()]);
    seed_legacy(&req, parse_number);
    let legacy = fs::read(&req.cache_path).unwrap();

    fs::write(&second, "partial").unwrap();
    let store = ScanCacheStore::default();
    let partial = store.scan(req.clone(), parse_number);
    assert!(partial.diagnostics.cache_write_skipped);
    assert_eq!(partial.into_values(), [1]);
    fs::write(&second, "22").unwrap();
    let imported = store.scan(req.clone(), parse_number);
    assert_eq!(imported.diagnostics.cache_status, "legacy");
    assert_eq!(imported.diagnostics.cache_hits, 1);
    assert_eq!(imported.into_values(), [1, 22]);
    assert_eq!(fs::read(&req.cache_path).unwrap(), legacy);

    // A legacy client updates its own file after the import. Neither that file
    // nor an obsolete parser/source is a fallback for the published database.
    fs::write(&req.cache_path, b"{broken").unwrap();
    assert_eq!(
        store.scan(req.clone(), parse_number).diagnostics.cache_hits,
        2
    );
    let mut switched = req.clone();
    switched.source_key = "another-root".into();
    switched.files = vec![second];
    let result = store.scan(switched, parse_number);
    assert_eq!(result.diagnostics.cache_status, "incompatible-rebuilt");
    assert_eq!(result.diagnostics.parsed_files, 1);
    let back = store.scan(req, parse_number);
    assert_eq!(back.diagnostics.parsed_files, 2);
    assert_eq!(back.into_values(), [1, 22]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn sql_failure_rolls_back_deletes_and_metadata_without_losing_scan_results() {
    let dir = fixture_dir("sql-failure");
    let first = dir.join("first");
    let second = dir.join("second");
    fs::write(&first, "1").unwrap();
    fs::write(&second, "2").unwrap();
    let original = request(&dir, vec![first.clone(), second]);
    let store = ScanCacheStore::default();
    store.scan(original.clone(), parse_number);
    let db = Connection::open(original.cache_path.with_extension("dial-cache")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_entry BEFORE INSERT ON entries
        BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
    )
    .unwrap();
    let mut next = request(&dir, vec![first]);
    next.parser_version = "upgraded".into();
    let failed = store.scan(next, |_| Ok(vec![999_u64]));
    assert!(!failed.diagnostics.cache_write_succeeded);
    assert!(!failed.diagnostics.cache_write_skipped);
    assert_eq!(failed.into_values(), [999]);
    drop(db);
    let previous = store.scan(original, parse_number);
    assert_eq!(previous.diagnostics.cache_hits, 2);
    assert_eq!(previous.into_values(), [1, 2]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cancellation_during_encoding_rolls_back_the_pending_delete() {
    #[derive(Deserialize)]
    #[serde(transparent)]
    struct StopOnSave(u64, #[serde(skip)] Arc<AtomicBool>);
    impl Serialize for StopOnSave {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            self.1.store(true, Ordering::Relaxed);
            serializer.serialize_u64(self.0)
        }
    }
    let dir = fixture_dir("cancel-save");
    let a = dir.join("a");
    let b = dir.join("b");
    fs::write(&a, "7").unwrap();
    fs::write(&b, "8").unwrap();
    let store = ScanCacheStore::default();
    let original = request(&dir, vec![a]);
    store.scan(original.clone(), parse_number);
    let stop = Arc::new(AtomicBool::new(false));
    let result = store
        .for_job(stop.clone())
        .scan(request(&dir, vec![b]), |_| {
            Ok(vec![StopOnSave(8, stop.clone())])
        });
    assert!(result.diagnostics.cache_write_skipped);
    assert!(result.files.is_empty());
    let previous = store.scan(original, parse_number);
    assert_eq!(previous.diagnostics.cache_hits, 1);
    assert_eq!(previous.into_values(), [7]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unknown_database_or_newer_schema_is_not_overwritten_even_on_force() {
    let dir = fixture_dir("foreign");
    let file = dir.join("input");
    fs::write(&file, "6").unwrap();
    let mut req = request(&dir, vec![file]);
    let store = ScanCacheStore::default();
    store.scan(req.clone(), parse_number);
    let path = req.cache_path.with_extension("dial-cache");
    req.force = true;
    for pragma in [
        "PRAGMA user_version=999",
        "PRAGMA user_version=1; PRAGMA application_id=123",
    ] {
        Connection::open(&path)
            .unwrap()
            .execute_batch(pragma)
            .unwrap();
        let original = fs::read(&path).unwrap();
        let result = store.scan(req.clone(), parse_number);
        assert_eq!(result.diagnostics.cache_status, "unavailable");
        assert!(!result.diagnostics.cache_write_succeeded);
        assert_eq!(result.into_values(), [6]);
        assert_eq!(original, fs::read(&path).unwrap());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn truncated_legacy_json_rebuilds_from_inputs_and_keeps_the_original() {
    let dir = fixture_dir("truncated-legacy");
    let file = dir.join("input");
    fs::write(&file, "6").unwrap();
    let req = request(&dir, vec![file]);
    fs::write(&req.cache_path, b"{broken").unwrap();
    let store = ScanCacheStore::default();
    let result = store.scan(req.clone(), parse_number);
    assert_eq!(result.diagnostics.cache_status, "corrupt-rebuilt");
    assert_eq!(result.into_values(), [6]);
    assert_eq!(fs::read(&req.cache_path).unwrap(), b"{broken");
    assert_eq!(store.scan(req, parse_number).diagnostics.cache_hits, 1);
    fs::remove_dir_all(dir).unwrap();
}
