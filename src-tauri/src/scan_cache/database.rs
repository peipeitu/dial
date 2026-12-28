//! One database per provider. The existing sibling lock spans the full scan,
//! while SQLite holds a write transaction only while publishing complete results.
use super::{load_legacy, CacheEntry, CacheLoad, ScanRequest};
use rusqlite::{params, Connection, OpenFlags};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const APPLICATION_ID: i64 = 0x4449414c; // DIAL
const VERSION: i64 = 1;
const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS identity (
        id INTEGER PRIMARY KEY CHECK (id=1),
        provider TEXT NOT NULL, parser TEXT NOT NULL, source TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS entries (
        path TEXT PRIMARY KEY NOT NULL, data BLOB NOT NULL
    );";

fn open(request: &ScanRequest, writable: bool) -> Result<Connection> {
    let path = request.cache_path.with_extension("dial-cache");
    if writable {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        if let Err(err) = options.open(&path) {
            if err.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(err.into());
            }
        }
    }
    let info = fs::symlink_metadata(&path)?;
    if !info.is_file() {
        return Err("Unexpected cache file type".into());
    }
    #[cfg(unix)]
    if writable {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o077 != 0 {
            return Err("Non-private cache file".into());
        }
    }
    let flags = if writable {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::from_millis(200))?;
    db.pragma_update(None, "trusted_schema", false)?;
    if writable {
        db.pragma_update(None, "synchronous", "FULL")?;
        // Erase discarded session metadata from the database's free pages.
        db.pragma_update(None, "secure_delete", true)?;
        // Keep wasted tail space small for thousands of variable-size payloads.
        db.pragma_update(None, "page_size", 1024)?;
    }
    Ok(db)
}

// Read the identity and rows in one snapshot even when another instance owns
// the scan lock. Only the writer may recover a hot journal or create the schema.
pub(super) fn load<T: DeserializeOwned + Send>(
    request: &ScanRequest,
    writable: bool,
    cancelled: &AtomicBool,
) -> Result<(Connection, CacheLoad<T>)> {
    let mut db = open(request, writable)?;
    let tx = db.transaction()?;
    let id: i64 = tx.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if id == 0
        && version == 0
        && !tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
            r.get::<_, bool>(0)
        })?
    {
        // An empty database can also be left by an interrupted first import.
        tx.commit()?;
        return Ok((db, load_legacy(request)));
    }
    if id != APPLICATION_ID || version != VERSION {
        return Err("Unrecognized scan cache database".into());
    }
    if request.force {
        tx.commit()?;
        return Ok((db, CacheLoad::Forced));
    }
    let matches = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM identity WHERE id=1 AND provider=? AND parser=? AND source=?)",
        params![request.provider, request.parser_version, request.source_key],
        |r| r.get::<_, bool>(0),
    )?;
    if !matches {
        tx.commit()?;
        return Ok((db, CacheLoad::Incompatible));
    }

    let mut raw = Vec::new();
    let mut size = 0;
    {
        let mut stmt = tx.prepare("SELECT path,data FROM entries")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            check_cancelled(cancelled)?;
            let data: Vec<u8> = row.get(1)?;
            size += data.len();
            raw.push((row.get::<_, String>(0)?, data));
        }
    }
    // Don't delay a competing writer while doing CPU-intensive JSON decoding.
    tx.commit()?;
    let entries = map_rows(&raw, size >= 1_048_576, |(key, data)| {
        check_cancelled(cancelled)?;
        let entry: Option<CacheEntry<T>> = std::str::from_utf8(data)
            .ok()
            .and_then(|text| serde_json::from_str(text).ok());
        Ok(entry
            .filter(|e| e.fingerprint.normalized_path == *key)
            .map(|e| (key.clone(), e)))
    })?;
    let files = entries.into_iter().collect::<Option<BTreeMap<_, _>>>();
    Ok((db, files.map_or(CacheLoad::Corrupt, CacheLoad::Valid)))
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }
    Ok(())
}

// Interleave rows so directories with many large files do not all land on
// one worker. Only the calling thread touches SQLite. Consumers use path keys.
fn map_rows<A: Sync, B: Send>(
    rows: &[A],
    parallel: bool,
    map: impl Fn(&A) -> Result<B> + Sync,
) -> Result<Vec<B>> {
    let workers = if parallel && rows.len() > 1 {
        thread::available_parallelism().map_or(1, |n| n.get().min(4).min(rows.len()))
    } else {
        1
    };
    if workers == 1 {
        return rows.iter().map(map).collect();
    }
    thread::scope(|scope| {
        let map = &map;
        let mut jobs = Vec::new();
        for i in 0..workers {
            jobs.push(thread::Builder::new().spawn_scoped(scope, move || {
                rows.iter()
                    .skip(i)
                    .step_by(workers)
                    .map(map)
                    .collect::<Result<Vec<_>>>()
            })?);
        }
        let mut output = Vec::with_capacity(rows.len());
        for job in jobs {
            output.extend(job.join().map_err(|_| "Cache worker stopped")??);
        }
        Ok(output)
    })
}

pub(super) struct Changes<'a, T> {
    pub files: &'a BTreeMap<String, CacheEntry<T>>,
    pub updated: &'a BTreeSet<String>,
    pub removed: &'a BTreeMap<String, CacheEntry<T>>,
    pub replace: bool,
}

pub(super) fn publish<T: Serialize + Sync>(
    db: &mut Connection,
    request: &ScanRequest,
    changes: Changes<'_, T>,
    cancelled: &AtomicBool,
) -> Result<()> {
    let tx = db.transaction()?;
    if changes.replace {
        tx.execute_batch(SCHEMA)?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        tx.pragma_update(None, "user_version", VERSION)?;
        tx.execute("DELETE FROM entries", [])?;
        tx.execute("DELETE FROM identity", [])?;
        tx.execute(
            "INSERT INTO identity VALUES (1, ?, ?, ?)",
            params![request.provider, request.parser_version, request.source_key],
        )?;
    } else if !changes.removed.is_empty() {
        let mut delete = tx.prepare("DELETE FROM entries WHERE path=?")?;
        for key in changes.removed.keys() {
            check_cancelled(cancelled)?;
            delete.execute([key])?;
        }
    }
    {
        let mut save = tx.prepare(
            "INSERT INTO entries(path,data) VALUES (?,?) ON CONFLICT(path) DO UPDATE SET data=excluded.data",
        )?;
        let updates = changes
            .files
            .iter()
            .filter(|(key, _)| changes.replace || changes.updated.contains(*key))
            .collect::<Vec<_>>();
        // Bound staging on large rebuilds. A typical incremental scan encodes
        // only one or two rows and never starts worker threads.
        for batch in updates.chunks(256) {
            let encoded = map_rows(batch, batch.len() >= 64, |(key, entry)| {
                check_cancelled(cancelled)?;
                Ok((*key, serde_json::to_vec(entry)?))
            })?;
            for (key, data) in encoded {
                save.execute(params![key, data])?;
            }
        }
    }
    #[cfg(test)]
    crate::scan_cache::tests::process::before_commit(&tx);
    check_cancelled(cancelled)?;
    tx.commit()?;
    Ok(())
}
