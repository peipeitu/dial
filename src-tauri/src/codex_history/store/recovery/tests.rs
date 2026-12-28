use super::*;
use crate::{
    codex_history::store::account::{Action, Request},
    tests::temp_jsonl_path,
};
use serde_json::json;

fn paused(versioned: bool) -> PathBuf {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    fs::write(
        &path,
        br#"{"codex":{"test":{"dailyTokens":{"2026-11-01":999888777}}}}"#,
    )
    .unwrap();
    if versioned {
        let token = preview(&path, home).unwrap().1.revision;
        switch(&path, home, "v2", &token, || Ok(())).unwrap();
    }
    let key = format!("{}::workspace::fixture", home.display());
    let request = Request {
        path: &path,
        home,
        key: &key,
        action: Action::Pause,
    };
    let token = request
        .preview(chrono::Utc::now().date_naive())
        .unwrap()
        .revision;
    request.apply(&token, None, || Ok(())).unwrap();
    path
}

#[test]
fn loss_and_damage_stop_queries_and_only_restore_matching_metadata() {
    for versioned in [true, false] {
        let path = paused(versioned);
        let home = path.parent().unwrap();
        let primary = state_path(&path);
        let raw = fs::read(&primary).unwrap();
        let old = optional(&path).unwrap();
        let v2 = optional(&data_path(&path)).unwrap();
        let saved = fs::read_to_string(file(&path)).unwrap();
        for private in ["fixture", "workspace", "999888777", home.to_str().unwrap()] {
            assert!(!saved.contains(private));
        }
        for damaged in [false, true] {
            if damaged {
                fs::write(&primary, b"{").unwrap();
            } else {
                fs::remove_file(&primary).unwrap();
            }
            assert!(Ticket::for_scan(&path, home).is_err());
            let plan = diagnose(&path);
            assert!(plan.can_recover);
            assert_eq!(
                plan.issue,
                if damaged {
                    "damagedState"
                } else {
                    "missingState"
                }
            );
            assert_eq!(primary.exists(), damaged);
            assert!(recover(&path, "wrong", || Ok(())).is_err());
            recover(&path, &plan.revision, || Ok(())).unwrap();
            assert_eq!(fs::read(&primary).unwrap(), raw);
            assert_eq!(optional(&path).unwrap(), old);
            assert_eq!(optional(&data_path(&path)).unwrap(), v2);
            if damaged {
                assert_eq!(
                    fs::read(path.with_extension(format!("damaged-{}.json", digest(b"{"))))
                        .unwrap(),
                    b"{"
                );
            }
            assert_eq!(Ticket::for_scan(&path, home).unwrap().1, Collection::Paused);
            assert!(recover(&path, &plan.revision, || Ok(())).is_err());
        }
        fs::remove_dir_all(home).unwrap();
    }
}

#[test]
fn invalid_checkpoint_changed_data_and_newer_primary_never_authorize_replacement() {
    let path = paused(true);
    let primary = state_path(&path);
    let current = fs::read(&primary).unwrap();
    let checkpoint = file(&path);
    let raw = fs::read(&checkpoint).unwrap();
    fs::remove_file(&primary).unwrap();
    let plan = diagnose(&path);
    for target in [&path, &data_path(&path)] {
        let content = fs::read(target).unwrap();
        fs::write(target, b"{}").unwrap();
        assert_eq!(diagnose(&path).issue, "historyMismatch");
        assert!(recover(&path, &plan.revision, || Ok(())).is_err());
        fs::write(target, content).unwrap();
    }
    let mut copy: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    copy["record"]["legacy"] = json!("");
    fs::write(&checkpoint, copy.to_string()).unwrap();
    assert_eq!(diagnose(&path).issue, "invalidCheckpoint");
    fs::write(&checkpoint, &raw).unwrap();
    let mut other: serde_json::Value = serde_json::from_slice(&current).unwrap();
    for attr in ["revision", "schemaVersion"] {
        other[attr] = json!(999);
        fs::write(&primary, other.to_string()).unwrap();
        assert_eq!(diagnose(&path).issue, "historyMismatch");
        assert!(recover(&path, &plan.revision, || Ok(())).is_err());
        assert_eq!(fs::read_to_string(&primary).unwrap(), other.to_string());
    }
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn recovery_rechecks_lock_context_and_file_after_staging() {
    let path = paused(false);
    let primary = state_path(&path);
    fs::remove_file(&primary).unwrap();
    let plan = diagnose(&path);
    let held = lock_file(&path).unwrap();
    assert!(recover(&path, &plan.revision, || Ok(())).is_err());
    drop(held);
    let n = std::cell::Cell::new(0);
    assert!(recover(&path, &plan.revision, || {
        n.set(n.get() + 1);
        if n.get() == 2 {
            fs::write(&primary, b"replaced").unwrap();
        }
        Ok(())
    })
    .is_err());
    assert_eq!(n.get(), 2);
    assert_eq!(fs::read(&primary).unwrap(), b"replaced");
    assert!(recover(&path, &plan.revision, || Ok(())).is_err());
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn unsealed_state_changes_invalidate_old_recovery_and_keep_valid_primary_readable() {
    let path = paused(false);
    let primary = state_path(&path);
    let mut state = State::load(&path).unwrap();
    let _held = lock_file(&path).unwrap();
    state.advance().unwrap();
    reserve(&path, &state, || Ok(())).unwrap();
    assert!(read(&path).is_ok());
    fs::remove_file(&primary).unwrap();
    let report = diagnose(&path);
    assert!(!report.can_recover);
    assert_eq!(report.issue, "interrupted");
    assert!(Ticket::for_scan(&path, path.parent().unwrap()).is_err());
    drop(_held);
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn unknown_checkpoint_and_damaged_file_collision_are_preserved() {
    let path = paused(false);
    let primary = state_path(&path);
    fs::write(&primary, b"{").unwrap();
    let plan = diagnose(&path);
    let target = path.with_extension(format!("damaged-{}.json", digest(b"{")));
    fs::write(&target, b"unrelated").unwrap();
    assert!(recover(&path, &plan.revision, || Ok(())).is_err());
    assert_eq!(fs::read(&primary).unwrap(), b"{");
    assert_eq!(fs::read(&target).unwrap(), b"unrelated");
    fs::write(file(&path), b"unrelated").unwrap();
    assert!(remember_shared(&path, path.parent().unwrap()).is_err());
    assert_eq!(fs::read(file(&path)).unwrap(), b"unrelated");
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn refreshed_checkpoints_bind_exact_bytes_including_inactive_copies() {
    for mode in ["legacy", "v2", "rolled-back"] {
        let path = paused(mode != "legacy");
        let home = path.parent().unwrap();
        if mode == "rolled-back" {
            let revision = preview(&path, home).unwrap().1.revision;
            switch(&path, home, "legacy", &revision, || Ok(())).unwrap();
        }
        let lock = lock_file(&path).unwrap();
        let ticket = Ticket::new(&path);
        let (mut state, mut history) = read(&path).unwrap();
        let local = history.codex.entry("跨页".repeat(4096)).or_default();
        local.daily_tokens.insert("2026-12-01".into(), 123);
        commit(&path, &ticket, &mut state, None, Some(&history), || Ok(())).unwrap();
        drop(lock);
        let bytes = fs::read(state.selected_path(&path)).unwrap();
        assert!(bytes.ends_with(b"\n"));
        assert_eq!(bytes.iter().filter(|&&c| c == b'\n').count(), 1);
        assert_eq!(read(&path).unwrap().1, history);
        fs::remove_file(state_path(&path)).unwrap();
        let diagnosis = diagnose(&path);
        assert!(diagnosis.can_recover);
        for body in [&path, &data_path(&path)] {
            if let Some(bytes) = optional(body).unwrap() {
                fs::write(body, [bytes.as_slice(), b" "].concat()).unwrap();
                assert_eq!(diagnose(&path).issue, "historyMismatch");
                assert!(recover(&path, &diagnosis.revision, || Ok(())).is_err());
                fs::write(body, bytes).unwrap();
            }
        }
        recover(&path, &diagnosis.revision, || Ok(())).unwrap();
        assert_eq!(read(&path).unwrap().1, history);
        fs::remove_dir_all(home).unwrap();
    }
}

mod faults;
