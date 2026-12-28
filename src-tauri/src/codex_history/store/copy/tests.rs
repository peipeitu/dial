use super::*;
use crate::tests::temp_jsonl_path;
use serde_json::json;
use std::{env, process};

const KEY: &str = "dir::team::subject";
const PEER: &str = "dir::team::other";

fn home() -> &'static Path {
    Path::new("dir")
}

fn switch_to(path: &Path, target: &str) -> Result<(), String> {
    let revision = preview(path, home()).unwrap().1.revision;
    switch(path, home(), target, &revision, || Ok(()))
}

fn fixture(active_v2: bool) -> PathBuf {
    let path = temp_jsonl_path("usage-history.json");
    let sample = json!({"fetchedAt":"2025-01-01T00:00:00Z","dailyTokens":{"2025-01-01":123}});
    fs::write(
        &path,
        json!({
            "codex":{"dir":{"dailyTokens":{"2025-01-01":99}}},
            "codexAccounts":{(KEY):sample,(PEER):sample,"other::team::subject":sample}
        })
        .to_string(),
    )
    .unwrap();
    switch_to(&path, "v2").unwrap();
    if !active_v2 {
        switch_to(&path, "legacy").unwrap();
    }
    path
}

fn run(path: &Path, validate: impl Fn() -> Result<(), String>) -> Result<(), String> {
    let _lock = lock_file(path).unwrap();
    let ticket = Ticket::new(path);
    let view = inspect(path, home()).map_err(|_| INVALID)?;
    clean(path, &ticket, view, KEY, validate)
}

#[test]
fn copy_cleanup_keeps_active_bytes_peers_local_history_and_evidence() {
    for v2 in [true, false] {
        let path = fixture(v2);
        let view = inspect(&path, home()).unwrap();
        let selected = view.state.selected_path(&path);
        let bytes = fs::read(&selected).unwrap();
        let before = Ticket::new(&path);
        let mut expected = view.copy_history().unwrap();
        assert_eq!(expected.codex_accounts.remove(KEY), view.copy_snapshot(KEY));
        assert_eq!(expected.codex_accounts.len(), 2);
        run(&path, || Ok(())).unwrap();
        assert!(before.check(&path).is_err());
        let after = inspect(&path, home()).unwrap();
        assert!(after.state.shared(home()));
        assert_eq!(after.history, view.history);
        assert_eq!(fs::read(&selected).unwrap(), bytes);
        assert_eq!(after.copy_history().unwrap(), expected);
        assert!(after.copy_snapshot(KEY).is_none());
        assert!(run(&path, || Ok(())).is_err());
        if v2 {
            assert!(!after.info.can_rollback);
            assert!(switch_to(&path, "legacy").is_err());
        } else {
            assert!(after.info.can_migrate);
            switch_to(&path, "v2").unwrap();
            assert_eq!(read(&path).unwrap().1, view.history);
        }
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}

#[test]
fn unknown_replaced_and_stale_copies_cannot_be_cleaned() {
    for v2 in [true, false] {
        let path = fixture(v2);
        let before = inspect(&path, home()).unwrap();
        let inactive = before.state.copy_path(&path);
        let saved = before.inactive.unwrap().bytes;
        let foreign = [saved.as_slice(), b" "].concat();
        fs::write(&inactive, &foreign).unwrap();
        assert!(run(&path, || Ok(())).is_err());
        assert_eq!(fs::read(&inactive).unwrap(), foreign);
        fs::write(&inactive, &saved).unwrap();
        let stale = Ticket::new(&path);
        let view = inspect(&path, home()).unwrap();
        run(&path, || Ok(())).unwrap();
        assert!(clean(&path, &stale, view, KEY, || Ok(())).is_err());
        fs::write(&inactive, &saved).unwrap();
        assert!(run(&path, || Ok(())).is_err());
        assert_eq!(fs::read(&inactive).unwrap(), saved);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}

#[test]
fn interrupted_copy_replacement_recovers_only_the_two_bound_digests() {
    const CHILD: &str = "DIAL_COPY_CLEAN_SYNTHETIC";
    if let Some(folder) = env::var_os(CHILD) {
        let folder = PathBuf::from(folder);
        assert_eq!(folder.parent(), Some(env::temp_dir().as_path()));
        let stop_after = fs::read(folder.join("synthetic.fixture")).unwrap() == b"after";
        let path = folder.join("usage-history.json");
        let original = inspect(&path, home()).unwrap();
        let inactive = original.state.copy_path(&path);
        run(&path, || {
            let raw = fs::read(state_path(&path)).unwrap();
            let state = serde_json::from_slice::<State>(&raw).unwrap();
            let replaced =
                fs::read(&inactive).unwrap() != original.inactive.as_ref().unwrap().bytes;
            if !state.pending_copy.is_empty() && replaced == stop_after {
                process::exit(89)
            }
            Ok(())
        })
        .unwrap();
        panic!("did not reach requested interruption");
    }
    for v2 in [true, false] {
        for stage in ["before", "after"] {
            let path = fixture(v2);
            let folder = path.parent().unwrap();
            fs::write(folder.join("synthetic.fixture"), stage).unwrap();
            let view = inspect(&path, home()).unwrap();
            let ticket = Ticket::new(&path);
            let name = format!(
                "{}::interrupted_copy_replacement_recovers_only_the_two_bound_digests",
                module_path!().split_once("::").unwrap().1
            );
            let status = process::Command::new(env::current_exe().unwrap())
                .arg("--exact")
                .arg(name)
                .env(CHILD, folder)
                .output()
                .unwrap()
                .status;
            assert_eq!(status.code(), Some(89));
            assert!(ticket.check(&path).is_err());
            let recovered = inspect(&path, home()).unwrap();
            assert_eq!(view.history, recovered.history);
            assert_eq!(recovered.copy_snapshot(KEY).is_some(), stage == "before");
            assert_eq!(recovered.info.can_rollback, v2 && stage == "before");
            let target = view.state.copy_path(&path);
            fs::write(&target, b"{}").unwrap();
            assert!(read(&path).is_err());
            fs::write(&target, recovered.inactive.unwrap().bytes).unwrap();
            if stage == "before" {
                run(&path, || Ok(())).unwrap();
            } else {
                remember_shared(&path, Path::new("different")).unwrap();
            }
            let state: State =
                serde_json::from_slice(&fs::read(state_path(&path)).unwrap()).unwrap();
            assert!(state.pending_copy.is_empty());
            assert!(inspect(&path, home()).unwrap().copy_snapshot(KEY).is_none());
            fs::remove_dir_all(folder).unwrap();
        }
    }
}

#[test]
fn late_identity_change_after_reservation_does_not_replace_the_copy() {
    for v2 in [true, false] {
        let path = fixture(v2);
        let original = inspect(&path, home()).unwrap();
        let result = run(&path, || {
            if State::load(&path).unwrap().revision > original.state.revision {
                return Err(CHANGED.into());
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err(), CHANGED);
        let after = inspect(&path, home()).unwrap();
        assert_eq!(after.history, original.history);
        assert_eq!(
            after.inactive.unwrap().bytes,
            original.inactive.unwrap().bytes
        );
        assert_eq!(after.info.can_rollback, v2);
        run(&path, || Ok(())).unwrap();
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}

#[test]
fn an_interrupted_migration_candidate_is_cleanable_only_with_a_present_source() {
    let path = fixture(false);
    let revision = preview(&path, home()).unwrap().1.revision;
    let old = fs::read(data_path(&path)).unwrap();
    assert!(switch(&path, home(), "v2", &revision, || {
        if fs::read(data_path(&path)).unwrap() != old {
            return Err(CHANGED.into());
        }
        Ok(())
    })
    .is_err());
    let sample = fs::read(data_path(&path)).unwrap();
    assert_eq!(State::load(&path).unwrap().prepared, digest(&sample));
    let active = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(run(&path, || Ok(())).is_err());
    assert_eq!(fs::read(data_path(&path)).unwrap(), sample);
    fs::write(&path, active).unwrap();
    run(&path, || Ok(())).unwrap();
    let view = inspect(&path, home()).unwrap();
    assert!(view.copy_snapshot(KEY).is_none());
    assert!(view.copy_snapshot(PEER).is_some());
    assert!(view.info.can_migrate);
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}
