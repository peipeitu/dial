use super::*;
use crate::persistence::fault::{inject, Fault};
use std::{env, process};

fn staged(home: &Path) -> Vec<PathBuf> {
    fs::read_dir(home)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "tmp"))
        .collect()
}

#[test]
fn failed_backup_never_occupies_the_final_name_or_blocks_a_retry() {
    for failure in [Fault::Space, Fault::Sync, Fault::Publish] {
        let path = paused(true);
        let home = path.parent().unwrap();
        let primary = state_path(&path);
        let original = fs::read(&primary).unwrap();
        let broken = b"{bad\x00\xff";
        fs::write(&primary, broken).unwrap();
        let saved = path.with_extension(format!("damaged-{}.json", digest(broken)));
        let revision = diagnose(&path).revision;
        let result = inject(&saved, 0, failure, || recover(&path, &revision, || Ok(())));
        assert_eq!(result.unwrap_err(), "historyBackupFailed");
        assert!(!saved.exists() && staged(home).is_empty());
        assert_eq!(fs::read(&primary).unwrap(), broken);
        assert!(Ticket::for_scan(&path, home).is_err());

        // The staged backup succeeds, but publishing the restored primary fails.
        // The next attempt must reuse the complete backup verbatim.
        assert!(inject(&primary, 0, failure, || recover(
            &path,
            &revision,
            || Ok(())
        ))
        .is_err());
        assert_eq!(fs::read(&primary).unwrap(), broken);
        assert_eq!(fs::read(&saved).unwrap(), broken);
        assert!(staged(home).is_empty());
        let stamp = FileStamp::read(&saved).unwrap();
        recover(&path, &revision, || Ok(())).unwrap();
        assert_eq!(FileStamp::read(&saved), Some(stamp));
        assert_eq!(fs::read(&primary).unwrap(), original);
        assert_eq!(Ticket::for_scan(&path, home).unwrap().1, Collection::Paused);
        fs::remove_dir_all(home).unwrap();
    }
}

#[test]
fn replacing_a_backup_during_confirmation_preserves_both_foreign_and_damaged_bytes() {
    let path = paused(false);
    let primary = state_path(&path);
    let damaged = b"{";
    fs::write(&primary, damaged).unwrap();
    let saved = path.with_extension(format!("damaged-{}.json", digest(damaged)));
    let result = recover(&path, &diagnose(&path).revision, || {
        if saved.exists() {
            fs::write(&saved, b"unrelated").unwrap();
        }
        Ok(())
    });
    assert_eq!(result.unwrap_err(), "historyBackupFailed");
    assert_eq!(fs::read(&primary).unwrap(), damaged);
    assert_eq!(fs::read(&saved).unwrap(), b"unrelated");
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Published {
    None,
    Pending,
    State,
    Body,
    Ready,
}
use Published::{Body, Pending, Ready, State as Manifest};
const STAGES: [Published; 4] = [Pending, Manifest, Body, Ready];

fn fixture(versioned: bool) -> PathBuf {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let key = format!("{}::org::owner", home.display());
    let snapshot = json!({"fetchedAt":"2026-03-01T00:00:00Z","dailyTokens":{"2026-01-01":42}});
    let history = json!({"codexAccounts": {(key.clone()):snapshot, "other::org::peer":snapshot},
        "codex":{"shared":{"dailyTokens":{"2026-01-01": 100}}}});
    fs::write(&path, history.to_string()).unwrap();
    if versioned {
        let token = preview(&path, home).unwrap().1.revision;
        switch(&path, home, "v2", &token, || Ok(())).unwrap();
    }
    let req = Request {
        path: &path,
        home,
        key: &key,
        action: Action::LiveOnly,
    };
    req.apply(
        &req.preview(chrono::Utc::now().date_naive())
            .unwrap()
            .revision,
        None,
        || Ok(()),
    )
    .unwrap();
    path
}

fn delete(path: &Path, stage: Published, failure: Fault) {
    let home = path.parent().unwrap();
    let (target, skip) = match stage {
        Pending => (file(path), 0),
        Manifest => (state_path(path), 0),
        Body => (State::load(path).unwrap().selected_path(path), 0),
        Ready => (file(path), 1),
        Published::None => unreachable!(),
    };
    let key = format!("{}::org::owner", home.display());
    let req = Request {
        path,
        home,
        key: &key,
        action: Action::DeleteAndPause,
    };
    let plan = req.preview(chrono::Utc::now().date_naive()).unwrap();
    let result = inject(&target, skip, failure, || {
        req.apply(&plan.revision, None, || Ok(()))
    });
    assert_eq!(
        result.unwrap_err(),
        "historyWriteFailed",
        "{stage:?} {failure:?}"
    );
}

fn check_outcome(versioned: bool, published: Published, run: impl FnOnce(&Path)) {
    let path = fixture(versioned);
    let home = path.parent().unwrap();
    let key = format!("{}::org::owner", home.display());
    let before = Ticket::new(&path);
    let (initial, mut expected) = read(&path).unwrap();
    let old = fs::read(&path).unwrap();
    let selected = initial.selected_path(&path);
    let previous = fs::read(&selected).unwrap();
    run(&path);
    assert_eq!(before.check(&path).is_err(), published >= Pending);
    if versioned {
        assert_eq!(fs::read(&path).unwrap(), old);
    }
    if published >= Body {
        expected.codex_accounts.remove(&key).unwrap();
    } else {
        assert_eq!(fs::read(&selected).unwrap(), previous);
    }
    let (mut state, history) = read(&path).unwrap();
    assert_eq!(state.active(), versioned);
    assert_eq!(history, expected);
    let protected = published >= Manifest;
    let policy = if protected {
        Collection::Paused
    } else {
        Collection::LiveOnly
    };
    assert_eq!(state.revision, initial.revision + u64::from(protected));
    assert_eq!(state.access(home, Some(&key)).hidden, protected);
    assert_eq!(Ticket::for_scan(&path, home).unwrap().1, policy);

    // Losing the primary must never promote an intermediate checkpoint.
    let primary = state_path(&path);
    let intact = fs::read(&primary).unwrap();
    fs::remove_file(&primary).unwrap();
    assert!(Ticket::for_scan(&path, home).is_err());
    let report = diagnose(&path);
    if matches!(published, Pending | Manifest | Body) {
        assert_eq!(report.issue, "interrupted");
        assert!(recover(&path, &report.revision, || Ok(())).is_err());
        assert!(!primary.exists());
        // Restore the fixture's intact primary, then let the next ordinary
        // write bind a fresh checkpoint without undoing a published delete.
        fs::write(&primary, &intact).unwrap();
        let _lock = lock_file(&path).unwrap();
        let ticket = Ticket::new(&path);
        commit(&path, &ticket, &mut state, None, Some(&history), || Ok(())).unwrap();
        fs::remove_file(&primary).unwrap();
    } else {
        assert!(report.can_recover);
    }
    let report = diagnose(&path);
    assert!(report.can_recover);
    recover(&path, &report.revision, || Ok(())).unwrap();
    assert_eq!(read(&path).unwrap().1, expected);
    assert_eq!(Ticket::for_scan(&path, home).unwrap().1, policy);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn partial_writes_sync_and_publish_failures_preserve_committed_policy_and_data() {
    for versioned in [false, true] {
        for stage in STAGES {
            for fault in [Fault::Space, Fault::Sync, Fault::Publish] {
                // State is staged and synced before pending, but renamed after it.
                let published = match (stage, fault) {
                    (Manifest, Fault::Publish) => Pending,
                    (Body, _) => Manifest,
                    (Ready, _) => Body,
                    _ => Published::None,
                };
                check_outcome(versioned, published, |path| {
                    delete(path, stage, fault);
                    assert!(staged(path.parent().unwrap()).is_empty());
                });
            }
        }
    }
}

#[test]
fn abrupt_exit_after_each_publication_releases_lock_and_respects_privacy() {
    const CHILD: &str = "DIAL_SYNTHETIC_PUBLICATION_EXIT";
    if let Some(dir) = env::var_os(CHILD) {
        let dir = PathBuf::from(dir);
        assert_eq!(dir.parent(), Some(env::temp_dir().as_path()));
        let marker = fs::read(dir.join("synthetic.fixture")).unwrap();
        assert_eq!(marker.len(), 1);
        delete(
            &dir.join("usage-history.json"),
            STAGES[marker[0] as usize],
            Fault::ExitAfterPublish,
        );
        panic!("did not exit at the requested publication");
    }
    let name = format!(
        "{}::abrupt_exit_after_each_publication_releases_lock_and_respects_privacy",
        module_path!().split_once("::").unwrap().1
    );
    for versioned in [false, true] {
        for (index, stage) in STAGES.into_iter().enumerate() {
            check_outcome(versioned, stage, |path| {
                let dir = path.parent().unwrap();
                fs::write(dir.join("synthetic.fixture"), [index as u8]).unwrap();
                let status = process::Command::new(env::current_exe().unwrap())
                    .arg("--exact")
                    .arg(&name)
                    .env(CHILD, dir)
                    .output()
                    .unwrap()
                    .status;
                assert_eq!(status.code(), Some(88), "{stage:?}");
                let temporary = staged(dir);
                // Only the pending rename happens inside another staged write.
                assert_eq!(temporary.len(), usize::from(stage == Pending));
                if let Some(orphan) = temporary.first() {
                    assert!(orphan
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(".usage-history.state.json."));
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        assert_eq!(
                            fs::metadata(orphan).unwrap().permissions().mode() & 0o077,
                            0
                        );
                    }
                }
            });
        }
    }
}

#[test]
fn first_manifest_rename_failure_never_defaults_to_normal_collection() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    fs::write(&path, b"{}").unwrap();
    assert!(
        inject(&state_path(&path), 0, Fault::Publish, || remember_shared(
            &path, home
        ))
        .is_err()
    );
    assert!(!state_path(&path).exists());
    assert!(staged(home).is_empty());
    assert_eq!(fs::read(&path).unwrap(), b"{}");
    assert_eq!(diagnose(&path).issue, "interrupted");
    assert!(Ticket::for_scan(&path, home).is_err());
    assert!(recover(&path, "", || Ok(())).is_err());
    fs::remove_dir_all(home).unwrap();
}
