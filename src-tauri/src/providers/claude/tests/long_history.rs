use super::*;
use chrono::{Days, NaiveDate, TimeZone};
use std::io::BufWriter;

const DAYS: usize = 420;
const WINDOW: u32 = 90;
const SESSION_SIZES: [usize; 6] = [8, 16, 24, 36, 56, 100];
const OVERLAP: usize = 10;
const TOKENS_PER_EVENT: u64 = 1_000;

struct History(PathBuf);

impl Drop for History {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn local_time(day: usize, hour: u32) -> DateTime<Local> {
    let date = NaiveDate::from_ymd_opt(2025, 1, 1).unwrap() + Days::new(day as u64);
    Local
        .from_local_datetime(&date.and_hms_opt(hour, 0, 0).unwrap())
        .single()
        .unwrap()
}

mod recovery;
mod shards;

impl History {
    fn generate() -> Self {
        let history = History(temp_jsonl_path("projects").parent().unwrap().to_owned());
        for day in 0..DAYS {
            for (slot, size) in SESSION_SIZES.into_iter().enumerate() {
                if slot == SESSION_SIZES.len() - 1 {
                    history.write_part(day, slot, 0..size / 2 + OVERLAP);
                    history.write_part(day, slot, size / 2..size);
                } else {
                    history.write_part(day, slot, 0..size);
                }
            }
        }

        history
    }

    fn change(&self) {
        // Delete 8 events, extend another file by 4, add a new session with 12.
        fs::remove_file(self.path(DAYS - 1, 0, 0)).unwrap();
        self.write_part(DAYS - 1, 1, 0..20);
        self.write_part(DAYS - 1, 6, 0..12);
    }

    fn path(&self, day: usize, slot: usize, start: usize) -> PathBuf {
        self.0
            .join("projects")
            .join(format!("project-{slot}"))
            .join(format!("{day}-{start}.jsonl"))
    }

    fn write_part(&self, day: usize, slot: usize, range: std::ops::Range<usize>) {
        let path = self.path(day, slot, range.start);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = BufWriter::new(File::create(path).unwrap());
        let time = local_time(day, 12 + slot as u32);
        for index in range {
            let row = json!({
                "type": "assistant", "sessionId": format!("{day}-{slot}"),
                "cwd": format!("/synthetic/project-{slot}"),
                "entrypoint": if slot < 4 { "cli" } else { "vscode" },
                "timestamp": (time + chrono::Duration::seconds(30 * index as i64)).to_rfc3339(),
                "message": {
                    "model": format!("model-{}", slot % 3), "id": format!("msg-{day}-{slot}-{index}"),
                    "usage": { "input_tokens": 250, "cache_read_input_tokens": 600, "output_tokens": 150 }
                }
            });
            writeln!(file, "{row}").unwrap();
        }
        file.flush().unwrap();
    }

    fn request(&self, force: bool) -> ScanRequest {
        let projects = self.0.join("projects");
        let files = scan_all_candidate_files(&projects, is_claude_session_file).unwrap();
        ScanRequest {
            provider: "claude".into(),
            parser_version: PARSER_VERSION.into(),
            source_key: crate::scan_cache::cache_source_key(&[projects]),
            cache_path: self.0.join("cache.json"),
            files,
            force,
        }
    }

    fn measure(&self, stage: &str, force: bool, extra_events: usize) -> (Value, ScanDiagnostics) {
        let cache_path = self.0.join("cache.json");
        let now = local_time(DAYS - 1, 19);
        let started = Instant::now();
        let request = self.request(force);
        let enumeration = started.elapsed();
        let (threads, diagnostics) = scan_claude_files(&ScanCacheStore::default(), request);
        let scanned = started.elapsed();
        let limits = build_claude_estimated_rate_limits(&threads, now);
        let estimated = started.elapsed();
        let mut stats = build_stats_from_threads(
            threads,
            now,
            WINDOW,
            crate::tests::test_account(),
            None,
            None,
            false,
            json!({}),
        );
        let total = started.elapsed();
        stats.rate_limits = limits;

        // Count bytes separately so the benchmark does not warm metadata before a cold scan.
        let input_bytes: u64 =
            scan_all_candidate_files(&self.0.join("projects"), is_claude_session_file)
                .unwrap()
                .iter()
                .map(|path| fs::metadata(path).unwrap().len())
                .sum();
        let cache_bytes = fs::metadata(cache_path.with_extension("dial-cache"))
            .unwrap()
            .len();
        let expected_events =
            |days: usize| days * SESSION_SIZES.iter().sum::<usize>() + extra_events;
        let unique = expected_events(DAYS);
        let raw = unique + DAYS * OVERLAP;
        eprintln!(
            "claude stage={stage} days={DAYS} window={WINDOW} files={} sessions={} raw_rows={raw} unique_events={unique} input_bytes={input_bytes} cache_bytes={cache_bytes} enumerate_ms={} scan_including_merge_ms={} cache_scan_ms={} quota_ms={} aggregate_ms={} total_ms={} hits={} parsed={} deleted={}",
            diagnostics.total_files, stats.totals.threads, enumeration.as_millis(),
            (scanned - enumeration).as_millis(), diagnostics.elapsed_ms,
            (estimated - scanned).as_millis(), (total - estimated).as_millis(), total.as_millis(),
            diagnostics.cache_hits, diagnostics.parsed_files, diagnostics.deleted_files,
        );
        assert_eq!(diagnostics.failed_files, 0);
        assert!(diagnostics.cache_write_succeeded && !diagnostics.cache_write_skipped);
        assert_eq!(diagnostics.total_files, DAYS * (SESSION_SIZES.len() + 1));
        assert_eq!(
            diagnostics.cache_hits + diagnostics.parsed_files,
            diagnostics.total_files
        );
        assert_eq!(stats.totals.threads, DAYS * SESSION_SIZES.len());
        assert_eq!(stats.totals.total_tokens, unique as u64 * TOKENS_PER_EVENT);
        assert_eq!(stats.daily_series.len(), WINDOW as usize);
        assert_eq!(
            stats.featured.period_tokens,
            expected_events(WINDOW as usize) as u64 * TOKENS_PER_EVENT
        );
        assert_eq!(
            stats.featured.today_tokens,
            expected_events(1) as u64 * TOKENS_PER_EVENT
        );

        // Keep all semantic fields, including quota resets. Only the wall clock changes.
        let mut value = serde_json::to_value(stats).unwrap();
        value["generatedAt"] = Value::Null;
        value["rateLimits"]["updatedAt"] = Value::Null;
        (value, diagnostics)
    }
}

#[test]
#[ignore = "synthetic 420-day Claude scan benchmark"]
fn long_history_scan() {
    let history = History::generate();
    let (cold, initial) = history.measure("cold", false, 0);
    assert_eq!(initial.cache_hits, 0);
    // Test-only triggers independently count actual entry changes. Cache hits
    // alone do not prove that a writer avoided rewriting unchanged payloads.
    let db = rusqlite::Connection::open(history.0.join("cache.dial-cache")).unwrap();
    db.execute_batch(
        "
        CREATE TABLE writes(op TEXT, bytes INTEGER);
        CREATE TRIGGER added AFTER INSERT ON entries BEGIN
            INSERT INTO writes VALUES('insert', length(new.data)); END;
        CREATE TRIGGER modified AFTER UPDATE ON entries BEGIN
            INSERT INTO writes VALUES('update', length(new.data)); END;
        CREATE TRIGGER removed AFTER DELETE ON entries BEGIN
            INSERT INTO writes VALUES('delete', 0); END;
    ",
    )
    .unwrap();
    let (hot, unchanged) = history.measure("hot", false, 0);
    assert_eq!(unchanged.parsed_files, 0);
    assert_eq!(cold, hot);
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM writes", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );

    history.change();
    let (incremental, changed) = history.measure("incremental", false, 8);
    assert_eq!((changed.parsed_files, changed.deleted_files), (2, 1));
    let rows: (i64, i64, i64, i64) = db
        .query_row(
            "SELECT sum(op='insert'),sum(op='update'),sum(op='delete'),sum(bytes) FROM writes",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!((rows.0, rows.1, rows.2), (1, 1, 1));
    eprintln!(
        "sqlite hot_changes=0 inserted=1 updated=1 deleted=1 encoded_entry_bytes={}",
        rows.3
    );
    db.execute_batch(
        "DROP TRIGGER added; DROP TRIGGER modified; DROP TRIGGER removed; DROP TABLE writes;",
    )
    .unwrap();
    drop(db);
    let (rebuilt, forced) = history.measure("forced", true, 8);
    assert_eq!(forced.cache_hits, 0);
    assert_eq!(incremental, rebuilt);
}
