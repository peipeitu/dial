use super::*;
use crate::tests::temp_jsonl_path;

fn fixture() -> std::path::PathBuf {
    let path = temp_jsonl_path("usage-history.json");
    fs::write(
        &path,
        br#"{"codex":{"dir":{"dailyTokens":{"2025-01-01":11}}}}"#,
    )
    .unwrap();
    path
}

fn select(path: &Path, target: &str) -> Result<(), String> {
    let home = Path::new("dir");
    let token = preview(path, home).unwrap().1.revision;
    switch(path, home, target, &token, || Ok(()))
}

#[test]
fn a_shared_marker_can_precede_history_but_a_rollback_requires_its_source() {
    let path = temp_jsonl_path("usage-history.json");
    let home = Path::new("dir");
    remember_shared(&path, home).unwrap();
    assert!(read(&path).unwrap().0.shared(home));
    assert!(!path.exists());
    fs::write(&path, b"{}").unwrap();
    select(&path, "v2").unwrap();
    select(&path, "legacy").unwrap();
    fs::remove_file(recovery::file(&path)).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(Ticket::for_scan(&path, home).is_err());
    assert!(remember_shared(&path, Path::new("other")).is_err());
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn active_copy_or_original_drift_never_falls_back_to_stale_history() {
    let path = fixture();
    let original = fs::read(&path).unwrap();
    select(&path, "v2").unwrap();
    let second = data_path(&path);
    let saved = fs::read(&second).unwrap();
    fs::remove_file(&second).unwrap();
    assert!(read(&path).is_err());
    for invalid in [
        "{}",
        "[]",
        r#"{"version":99,"history":{}}"#,
        r#"{"version":2,"history":[]}"#,
    ] {
        fs::write(&second, invalid).unwrap();
        assert!(read(&path).is_err());
    }
    fs::write(&second, &saved).unwrap();
    fs::write(&path, b"{}").unwrap();
    assert!(read(&path).is_err());
    assert_eq!(fs::read(&second).unwrap(), saved);
    fs::write(&path, original).unwrap();
    assert!(read(&path).is_ok());
    let state = state_path(&path);
    fs::remove_file(&state).unwrap();
    assert!(read(&path).is_err());
    for invalid in ["{", "[]", r#"{"schemaVersion":99}"#] {
        fs::write(&state, invalid).unwrap();
        assert!(read(&path).is_err());
        assert!(remember_shared(&path, Path::new("dir")).is_err());
        assert_eq!(fs::read_to_string(&state).unwrap(), invalid);
    }
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn interrupted_switch_leaves_original_selected_and_retryable() {
    let path = fixture();
    let home = Path::new("dir");
    let original = fs::read(&path).unwrap();
    let (history, info) = preview(&path, home).unwrap();
    let failed = switch(&path, home, "v2", &info.revision, || {
        if data_path(&path).exists() {
            return Err("cancelled".into());
        }
        Ok(())
    });
    assert!(failed.is_err());
    assert!(data_path(&path).exists());
    assert_eq!(read(&path).unwrap().1, history);
    assert!(preview(&path, home).unwrap().1.can_migrate);
    select(&path, "v2").unwrap();
    assert!(preview(&path, home).unwrap().1.can_rollback);
    select(&path, "legacy").unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(switch(&path, home, "v2", &info.revision, || Ok(())).is_err());
    select(&path, "v2").unwrap();
    assert_eq!(read(&path).unwrap().1, history);
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn changed_source_unknown_candidate_and_lock_contention_cannot_publish() {
    let path = fixture();
    let home = Path::new("dir");
    let info = preview(&path, home).unwrap().1;
    let held = crate::persistence::lock_file(&path).unwrap();
    assert!(select(&path, "v2").is_err());
    drop(held);
    assert!(!state_path(&path).exists());
    fs::write(&path, b"{}").unwrap();
    assert!(switch(&path, home, "v2", &info.revision, || Ok(())).is_err());
    assert!(!data_path(&path).exists());
    fs::write(data_path(&path), b"private").unwrap();
    assert!(switch(&path, home, "v2", &info.revision, || Ok(())).is_err());
    assert_eq!(fs::read(data_path(&path)).unwrap(), b"private");
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn abrupt_process_exit_during_staging_and_data_commit_preserves_last_selection() {
    use std::{env, process};
    const CHILD: &str = "DIAL_STORAGE_CRASH_FIXTURE";
    let home = Path::new("dir");
    if let Some(folder) = env::var_os(CHILD) {
        let folder = std::path::PathBuf::from(folder);
        assert_eq!(folder.parent(), Some(env::temp_dir().as_path()));
        assert!(folder.join("synthetic.fixture").is_file());
        let path = folder.join("usage-history.json");
        if !data_path(&path).exists() {
            let token = preview(&path, home).unwrap().1.revision;
            switch(&path, home, "v2", &token, || {
                if data_path(&path).is_file() {
                    process::exit(81)
                }
                Ok(())
            })
            .unwrap();
        } else {
            let _lock = lock_file(&path).unwrap();
            let ticket = Ticket::new(&path);
            let (mut state, mut history) = read(&path).unwrap();
            let old_revision = state.revision;
            history.codex.clear();
            commit(&path, &ticket, &mut state, None, Some(&history), || {
                if State::load(&path).unwrap().revision > old_revision {
                    process::exit(82)
                }
                Ok(())
            })
            .unwrap();
        }
        panic!("failed to reach interruption");
    }
    let path = fixture();
    let folder = path.parent().unwrap();
    fs::write(folder.join("synthetic.fixture"), []).unwrap();
    let original = fs::read(&path).unwrap();
    let before = read(&path).unwrap().1;
    let crash = || {
        let name = format!(
            "{}::abrupt_process_exit_during_staging_and_data_commit_preserves_last_selection",
            module_path!().split_once("::").unwrap().1
        );
        process::Command::new(env::current_exe().unwrap())
            .arg("--exact")
            .arg(name)
            .env(CHILD, folder)
            .output()
            .unwrap()
            .status
            .code()
    };
    assert_eq!(crash(), Some(81));
    assert_eq!(preview(&path, home).unwrap().1.mode, "legacy");
    assert_eq!(read(&path).unwrap().1, before);
    select(&path, "v2").unwrap();
    let ticket = Ticket::new(&path);
    assert_eq!(crash(), Some(82));
    assert!(ticket.check(&path).is_err());
    assert_eq!(read(&path).unwrap().1, before);
    assert!(preview(&path, home).unwrap().1.can_rollback);
    select(&path, "legacy").unwrap();
    assert_eq!(original, fs::read(&path).unwrap());
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn revision_exhaustion_and_a_stale_ticket_cannot_replace_a_newer_document() {
    let path = fixture();
    let old = Ticket::new(&path);
    let (mut state, history) = read(&path).unwrap();
    remember_shared(&path, Path::new("home")).unwrap();
    let source = fs::read(&path).unwrap();
    let _held = lock_file(&path).unwrap();
    assert_eq!(
        commit(&path, &old, &mut state, None, Some(&history), || Ok(())).unwrap_err(),
        CHANGED
    );
    let mut state = State::load(&path).unwrap();
    assert!(state.shared(Path::new("home")));
    state.revision = u64::MAX;
    write_json_file(&state_path(&path), &state).unwrap();
    let ticket = Ticket::new(&path);
    assert!(commit(&path, &ticket, &mut state, None, Some(&history), || Ok(())).is_err());
    assert_eq!(fs::read(&path).unwrap(), source);
    drop(_held);
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn interrupted_candidate_can_be_rebuilt_after_the_source_advances_but_not_if_tampered() {
    let path = fixture();
    let home = Path::new("dir");
    let token = preview(&path, home).unwrap().1.revision;
    let stop = || {
        if data_path(&path).exists() {
            Err("stopped".into())
        } else {
            Ok(())
        }
    };
    assert!(switch(&path, home, "v2", &token, stop).is_err());
    let candidate = fs::read(data_path(&path)).unwrap();
    fs::write(&path, b"{}").unwrap();
    assert!(preview(&path, home).unwrap().1.can_migrate);
    fs::write(data_path(&path), b"unrelated").unwrap();
    assert!(!preview(&path, home).unwrap().1.can_migrate);
    assert!(select(&path, "v2").is_err());
    assert_eq!(fs::read(data_path(&path)).unwrap(), b"unrelated");
    fs::write(data_path(&path), candidate).unwrap();
    select(&path, "v2").unwrap();
    assert!(read(&path).unwrap().1.codex.is_empty());
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}
