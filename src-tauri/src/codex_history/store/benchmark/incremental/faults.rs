use super::*;
use std::{env, process};

fn fixture() -> Result<PathBuf> {
    let file = temp_jsonl_path("prototype.db");
    let home = file.parent().unwrap();
    let mut history = UsageHistory::default();
    history
        .codex_accounts
        .insert(format!("{}::fixture::demo", home.display()), snapshot(0));
    history
        .codex_accounts
        .insert("peer::fixture::demo".into(), snapshot(1));
    let mut state = State {
        schema_version: 1,
        ..State::default()
    };
    state.mark(Path::new("peer"));
    create(&file, &state, &history, false)?;
    Ok(file)
}

const CHILD: &str = "DIAL_SYNTHETIC_INCREMENTAL_CRASH";

#[test]
fn transaction_exit() -> Result<()> {
    if let Some(folder) = env::var_os(CHILD) {
        let home = PathBuf::from(folder);
        assert_eq!(home.parent(), Some(env::temp_dir().as_path()));
        assert!(home
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("ai-usage-test-"));
        let phase = fs::read(home.join("crash.fixture"))?;
        assert!(phase == b"before" || phase == b"after");
        let mut db = open(&home.join("prototype.db"))?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (mut state, _) = load(&tx)?;
        let key = format!("{}::fixture::demo", home.display());
        state.set_rule(&home, &key, Collection::Paused, true)?;
        state.advance()?;
        assert_eq!(
            tx.execute("DELETE FROM bodies WHERE kind=1 AND name=?1", [key])?,
            1
        );
        seal(&tx, &state)?;
        tx.cache_flush()?;
        if phase == b"before" {
            process::exit(83)
        }
        tx.commit()?;
        process::exit(84)
    }
    let file = fixture()?;
    interrupt_and_verify(&file, false)?;
    fs::remove_dir_all(file.parent().unwrap())?;
    Ok(())
}

pub(super) fn interrupt_and_verify(file: &Path, report: bool) -> Result<()> {
    let home = file.parent().unwrap();
    let key = format!("{}::fixture::demo", home.display());
    let (old, mut expected) = read_db(&mut open(file)?)?;
    let test = format!(
        "{}::transaction_exit",
        module_path!().split_once("::").unwrap().1
    );
    for (phase, exit) in [("before", 83), ("after", 84)] {
        fs::write(home.join("crash.fixture"), phase)?;
        let status = process::Command::new(env::current_exe()?)
            .args(["--exact", &test])
            .env(CHILD, home)
            .output()?
            .status;
        assert_eq!(status.code(), Some(exit));
        let journal = file.with_extension("db-journal");
        let bytes = fs::metadata(&journal).map_or(0, |m| m.len());
        let committed = phase == "after";
        if !committed {
            assert!(bytes > 512);
        }
        let start = Instant::now();
        let mut db = open(file)?;
        let (state, history) = read_db(&mut db)?;
        let elapsed = start.elapsed();
        assert!(!journal.exists());
        assert_eq!(
            db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?,
            "ok"
        );
        assert_eq!(state.revision, old.revision + u64::from(committed));
        assert_eq!(state.shared_homes, old.shared_homes);
        if committed {
            expected.codex_accounts.remove(&key).unwrap();
        }
        assert!(history == expected);
        let access = state.access(home, Some(&key));
        assert_eq!(
            access.collection,
            if committed {
                Collection::Paused
            } else {
                Collection::Normal
            }
        );
        assert_eq!(access.protected, committed);
        if report {
            println!(
                "exit={phase} journal_bytes={bytes} reopen_and_validate_us={}",
                elapsed.as_micros()
            );
        }
    }
    Ok(())
}

#[test]
fn competing_writer_stale_revision_and_full_database_cannot_publish_partial_changes() -> Result<()>
{
    let path = fixture()?;
    let mut first = open(&path)?;
    let mut second = open(&path)?;
    let (_, initial) = read_db(&mut first)?;
    let tx = first.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let busy = update(&mut second, 0, |_, _, _| panic!("second writer ran")).unwrap_err();
    assert_eq!(
        busy.downcast_ref::<rusqlite::Error>()
            .unwrap()
            .sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy)
    );
    tx.commit()?;
    update(&mut first, 0, |_, state, _| {
        state.mark(Path::new("shared"));
        Ok(0)
    })?;
    assert_eq!(
        update(&mut second, 0, |_, _, _| panic!("stale writer ran"))
            .unwrap_err()
            .to_string(),
        CHANGED
    );
    let pages: i64 = second.pragma_query_value(None, "page_count", |r| r.get(0))?;
    second.pragma_update(None, "max_page_count", pages)?;
    let err = update(&mut second, 1, |tx, _, _| {
        tx.execute(
            "DELETE FROM bodies WHERE kind=1 AND name='peer::fixture::demo'",
            [],
        )?;
        put(tx, LOCAL, "extra", &"x".repeat(512 * 1024))
    })
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<rusqlite::Error>()
            .unwrap()
            .sqlite_error_code(),
        Some(rusqlite::ErrorCode::DiskFull)
    );
    drop(first);
    drop(second);
    let (state, after) = read_db(&mut open(&path)?)?;
    assert!(state.shared(Path::new("shared")) && state.revision == 1 && after == initial);
    fs::remove_dir_all(path.parent().unwrap())?;
    Ok(())
}

#[test]
fn missing_row_changed_payload_and_unknown_header_block_writes() -> Result<()> {
    for sql in [
        "DELETE FROM bodies WHERE name='peer::fixture::demo'",
        "UPDATE bodies SET payload=x'7b7d'",
        "UPDATE head SET manifest=x'7b7d'",
        "PRAGMA user_version=99",
    ] {
        let path = fixture()?;
        let mut db = open(&path)?;
        db.execute_batch(sql)?;
        let before = fs::read(&path)?;
        assert!(read_db(&mut db).is_err());
        assert!(update(&mut db, 0, |_, _, _| panic!("unverified write")).is_err());
        drop(db);
        assert_eq!(fs::read(&path)?, before);
        fs::remove_dir_all(path.parent().unwrap())?;
    }
    Ok(())
}
