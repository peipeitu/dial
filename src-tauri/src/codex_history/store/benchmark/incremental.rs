//! Test-only comparison with a full legacy history rewrite. Split per login
//! and directory, optionally subdividing sessions. No app migration hook.
use super::*;
use crate::codex_history::CodexUsageHistory;
use rusqlite::{params, Connection, OpenFlags, Transaction, TransactionBehavior};
use std::time::Duration;

mod buckets;
mod faults;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const LOCAL: i64 = 0;
const ACCOUNT: i64 = 1;
const CHANGED_SESSION: &str = "synthetic-session-2020-01-01-0";
const SCHEMA: &str = "
    CREATE TABLE head (id INTEGER PRIMARY KEY CHECK(id=1), manifest BLOB NOT NULL, seal TEXT NOT NULL);
    CREATE TABLE bodies (kind INTEGER NOT NULL CHECK(kind BETWEEN 0 AND 33), name TEXT NOT NULL,
        payload BLOB NOT NULL, hash TEXT NOT NULL, PRIMARY KEY(kind,name));
    PRAGMA user_version=1;";

fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;",
    )?;
    Ok(db)
}

fn create(
    path: &Path,
    state: &State,
    history: &UsageHistory,
    bucketed: bool,
) -> Result<Connection> {
    // Only seed a brand-new isolated database. Never fall back to reimport
    // on an invalid header or a lost table.
    if state.schema_version != 1
        || state.active()
        || !state.baseline.is_empty()
        || !state.prepared.is_empty()
    {
        return Err("only standalone legacy fixtures are supported".into());
    }
    fs::File::create_new(path)?;
    let mut db = open(path)?;
    db.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA page_size=4096;")?;
    let tx = db.transaction()?;
    tx.execute_batch(SCHEMA)?;
    for (key, local) in &history.codex {
        if bucketed {
            buckets::save(&tx, key, local, None)?;
        } else {
            put(&tx, LOCAL, key, local)?;
        }
    }
    for (key, account) in &history.codex_accounts {
        put(&tx, ACCOUNT, key, account)?;
    }
    seal(&tx, state)?;
    tx.commit()?;
    Ok(db)
}

fn put(tx: &Transaction, kind: i64, key: &str, value: &impl Serialize) -> Result<usize> {
    let bytes = serde_json::to_vec(value)?;
    tx.execute(
        "INSERT INTO bodies VALUES(?1,?2,?3,?4) ON CONFLICT(kind,name)
         DO UPDATE SET payload=excluded.payload,hash=excluded.hash",
        params![kind, key, bytes, digest(&bytes)],
    )?;
    Ok(bytes.len())
}

// Bind the whole key set and its digests to the policy, including deletions.
// Hashes here detect accidental corruption, not malicious database changes.
fn checksum(tx: &Transaction, manifest: &[u8]) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(digest(manifest));
    let mut query = tx.prepare("SELECT kind,name,hash FROM bodies ORDER BY kind,name")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        hasher.update(serde_json::to_vec(&(
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))?);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn seal(tx: &Transaction, state: &State) -> Result<usize> {
    let manifest = serde_json::to_vec(state)?;
    tx.execute(
        "INSERT OR REPLACE INTO head VALUES(1,?1,?2)",
        params![manifest, checksum(tx, &manifest)?],
    )?;
    Ok(manifest.len())
}

fn load(tx: &Transaction) -> Result<(State, UsageHistory)> {
    if tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? != 1 {
        return Err("unknown schema".into());
    }
    let (manifest, saved) =
        tx.query_row("SELECT manifest,seal FROM head WHERE id=1", [], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
        })?;
    if saved != checksum(tx, &manifest)? {
        return Err("header or record set changed".into());
    }
    let state = State::parse(&manifest)?;
    let mut history = UsageHistory::default();
    let mut query = tx.prepare("SELECT kind,name,payload,hash FROM bodies ORDER BY kind,name")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let key = row.get::<_, String>(1)?;
        let bytes = row.get_ref(2)?.as_blob()?;
        if digest(bytes) != row.get_ref(3)?.as_str()? {
            return Err("corrupt history record".into());
        }
        match row.get::<_, i64>(0)? {
            LOCAL => {
                history.codex.insert(
                    key,
                    serde_json::from_slice::<Object<CodexUsageHistory>>(bytes)?.0,
                );
            }
            ACCOUNT => {
                history
                    .codex_accounts
                    .insert(key, serde_json::from_slice::<Object<Snapshot>>(bytes)?.0);
            }
            kind @ 2..=33 => buckets::merge(&mut history, &key, kind, bytes)?,
            _ => return Err("unknown row".into()),
        }
    }
    Ok((state, history))
}

fn read_db(db: &mut Connection) -> Result<(State, UsageHistory)> {
    let tx = db.transaction()?;
    let result = load(&tx)?;
    tx.commit()?;
    Ok(result)
}

// Retain full-history reads and validation. Change just the write granularity.
fn update(
    db: &mut Connection,
    expected: u64,
    change: impl FnOnce(&Transaction, &mut State, &mut UsageHistory) -> Result<usize>,
) -> Result<(usize, u64)> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (mut state, mut history) = load(&tx)?;
    if state.revision != expected {
        return Err(CHANGED.into());
    }
    let bytes = change(&tx, &mut state, &mut history)?;
    state.advance()?;
    let bytes = bytes + seal(&tx, &state)?;
    // Count journal length separately: it is removed by a successful commit.
    let journal = fs::metadata(format!("{}-journal", tx.path().ok_or("missing file path")?))?.len();
    tx.commit()?;
    Ok((bytes, journal))
}

// The bundled SQLite counts actual page writes even when a page's final
// bytes equal its initial contents. This excludes the rollback journal.
fn take_page_writes(db: &Connection) -> u128 {
    use rusqlite::ffi;
    let (mut current, mut high) = (0, 0);
    // SAFETY: db is live and used only by this test thread. SQLite writes
    // two integers synchronously and retains neither pointer nor handle.
    let rc = unsafe {
        ffi::sqlite3_db_status(
            db.handle(),
            ffi::SQLITE_DBSTATUS_CACHE_WRITE,
            &mut current,
            &mut high,
            1,
        )
    };
    assert_eq!(rc, ffi::SQLITE_OK);
    current.try_into().unwrap()
}

fn change(history: &mut UsageHistory, home: &str, key: &str, index: usize, mixed: bool) {
    history.codex_accounts.insert(key.into(), snapshot(index));
    if mixed {
        let local = history.codex.get_mut(home).unwrap();
        *local.daily_tokens.get_mut("2020-01-01").unwrap() += 1;
        local.sessions.get_mut(CHANGED_SESSION).unwrap().tokens_used += 1;
    }
}

fn median(samples: &mut [u128]) -> u128 {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

#[test]
#[ignore = "synthetic JSON versus transaction storage benchmark"]
fn compare_stores() -> Result<()> {
    // A directory-level delta can still contain essentially the entire
    // history for a single-login installation. Hold session count constant.
    for bucketed in [false, true] {
        compare(HOMES, 4, bucketed)?;
        compare(1, 16, bucketed)?;
    }
    Ok(())
}

fn compare(homes: usize, sessions_per_day: u64, bucketed: bool) -> Result<()> {
    let path = temp_jsonl_path("usage-history.json");
    let dir = path.parent().unwrap();
    let home = dir.to_str().unwrap();
    let key = format!("{home}::fixture::demo");
    let sql = dir.join("prototype.db");
    let seed_history = seed(dir, homes, sessions_per_day);
    let mut state = State {
        schema_version: 1,
        ..State::default()
    };
    state.mark(&dir.join("peer-1"));
    let start = Instant::now();
    let mut db = create(&sql, &state, &seed_history, bucketed)?;
    let import = start.elapsed();
    assert!(read_db(&mut db)?.1 == seed_history);
    let ticket = Ticket::new(&path);
    {
        let _lock = lock_file(&path)?;
        commit(
            &path,
            &ticket,
            &mut state,
            None,
            Some(&seed_history),
            || Ok(()),
        )?;
    }
    let page_size = db.pragma_query_value(None, "page_size", |r| r.get::<_, u32>(0))?;
    println!(
        "bucketed={bucketed} homes={homes} sessions_per_day={sessions_per_day} import_us={} db_bytes={} json_bytes={} page_size={page_size}",
        import.as_micros(),
        fs::metadata(&sql)?.len(),
        fs::metadata(&path)?.len()
    );
    let mut revision = 0;
    for mixed in [false, true] {
        let (mut json_us, mut db_us, mut page_bytes, mut json_bytes, mut payloads) =
            (vec![], vec![], vec![], vec![], vec![]);
        let mut journals = Vec::new();
        for _ in 0..RUNS {
            let index = revision as usize + 1;
            JSON_SYNCS.set((0, 0));
            let start = Instant::now();
            {
                let ticket = Ticket::new(&path);
                let _lock = lock_file(&path)?;
                let (mut state, mut history) = read(&path)?;
                change(&mut history, home, &key, index, mixed);
                commit(&path, &ticket, &mut state, None, Some(&history), || Ok(()))?;
            }
            json_us.push(start.elapsed().as_micros());
            let (syncs, bytes) = JSON_SYNCS.get();
            assert_eq!(syncs, 4);
            json_bytes.push(bytes as u128);
            take_page_writes(&db);
            let start = Instant::now();
            let (payload, journal) = update(&mut db, revision, |tx, _, history| {
                change(history, home, &key, index, mixed);
                let mut n = put(tx, ACCOUNT, &key, &history.codex_accounts[&key])?;
                if mixed {
                    n += if bucketed {
                        buckets::save(tx, home, &history.codex[home], Some(CHANGED_SESSION))?
                    } else {
                        put(tx, LOCAL, home, &history.codex[home])?
                    };
                }
                Ok(n)
            })?;
            db_us.push(start.elapsed().as_micros());
            payloads.push(payload as u128);
            revision += 1;
            journals.push(u128::from(journal));
            page_bytes.push(take_page_writes(&db) * u128::from(page_size));
            let (state, actual) = read_db(&mut db)?;
            assert_eq!(state.revision, revision);
            assert!(state.shared(&dir.join("peer-1")));
            assert!(actual == read(&path)?.1);
        }
        assert!(page_bytes.iter().all(|n| *n > 0));
        println!(
            "mixed={mixed} n={RUNS} json_us={} db_us={} json_synced_bytes={} db_payload_bytes={} db_page_writes_bytes={} precommit_journal_bytes={}",
            median(&mut json_us), median(&mut db_us), median(&mut json_bytes),
            median(&mut payloads), median(&mut page_bytes), median(&mut journals)
        );
    }
    drop(db);
    faults::interrupt_and_verify(&sql, true)?;
    fs::remove_dir_all(dir)?;
    Ok(())
}
