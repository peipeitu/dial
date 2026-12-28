use super::*;
use crate::tests::temp_jsonl_path;
use serde_json::{json, Value};

fn fixture() -> Snapshot {
    Snapshot {
        fetched_at: "2026-01-02T03:04:05.123+08:00".into(),
        daily_tokens: [("2024-02-29".into(), 0), ("2026-01-01".into(), 123)]
            .into_iter()
            .collect(),
        lifetime_tokens: Some(321),
    }
}

fn only_file(directory: &Path) -> std::path::PathBuf {
    let mut files = fs::read_dir(directory).unwrap();
    let path = files.next().unwrap().unwrap().path();
    assert!(files.next().is_none());
    path
}

#[test]
fn exports_only_canonical_usage_fields_and_a_private_file() {
    for lifetime in [None, Some(321)] {
        let path = temp_jsonl_path("private-account");
        let folder = path.parent().unwrap();
        let mut snapshot = fixture();
        snapshot.lifetime_tokens = lifetime;
        save(folder, &snapshot, || Ok(())).unwrap();
        let file = only_file(folder);
        let name = file.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("dial-usage-") && name.ends_with(".json"));
        let mut expected = json!({"fetchedAt":"2026-01-01T19:04:05.123Z",
            "dailyTokens":{"2024-02-29":0, "2026-01-01":123}});
        if let Some(value) = lifetime {
            expected["lifetimeTokens"] = json!(value);
        }
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap(),
            expected
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        fs::remove_dir_all(folder).unwrap();
    }
}

#[test]
fn rejects_invalid_dates_overflows_and_bad_destinations_without_leaking_paths() {
    let path = temp_jsonl_path("private-name");
    let folder = path.parent().unwrap();
    let error = Err("exportFailed".to_string());
    for fetched in [
        "private-email",
        "2026-01-01",
        "2026-01-01T01:00:00Z/private",
    ] {
        let mut snapshot = fixture();
        snapshot.fetched_at = fetched.into();
        assert_eq!(save(folder, &snapshot, || Ok(())), error);
    }
    for (date, count) in [
        ("private-session", 0),
        ("2025-02-29", 1),
        ("2024-03-01", u64::MAX),
    ] {
        let mut snapshot = fixture();
        snapshot.daily_tokens.insert(date.into(), count);
        assert_eq!(save(folder, &snapshot, || Ok(())), error);
    }
    assert_eq!(save(&path, &fixture(), || Ok(())), error);
    assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
    fs::write(&path, b"preserve").unwrap();
    assert_eq!(save(&path, &fixture(), || Ok(())), error);
    assert_eq!(fs::read(&path).unwrap(), b"preserve");
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn changed_identity_after_sync_or_concurrent_filename_collision_never_publishes() {
    let path = temp_jsonl_path("fixture");
    let folder = path.parent().unwrap();
    let result = save(folder, &fixture(), || {
        let temp = only_file(folder);
        assert!(temp.extension().unwrap() == "tmp");
        assert!(serde_json::from_slice::<Value>(&fs::read(temp).unwrap()).is_ok());
        Err("historyChanged".into())
    });
    assert_eq!(result, Err("historyChanged".into()));
    assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
    let result = save(folder, &fixture(), || {
        let temp = only_file(folder);
        let filename = temp.file_name().unwrap().to_str().unwrap();
        let target = filename
            .strip_prefix('.')
            .unwrap()
            .strip_suffix(".tmp")
            .unwrap();
        fs::write(folder.join(target), b"other writer").unwrap();
        Ok(())
    });
    assert_eq!(result, Err("exportFailed".into()));
    assert_eq!(fs::read(only_file(folder)).unwrap(), b"other writer");
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn concurrent_exports_are_distinct_complete_files() {
    let path = temp_jsonl_path("fixture");
    let folder = path.parent().unwrap();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| save(folder, &fixture(), || Ok(())).unwrap());
        }
    });
    assert_eq!(fs::read_dir(folder).unwrap().count(), 8);
    for item in fs::read_dir(folder).unwrap() {
        let path = item.unwrap().path();
        assert_eq!(path.extension().unwrap(), "json");
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap()["lifetimeTokens"],
            321
        );
    }
    fs::remove_dir_all(folder).unwrap();
}

#[cfg(unix)]
#[test]
fn replacement_temporary_file_is_neither_linked_nor_removed() {
    let path = temp_jsonl_path("fixture");
    let folder = path.parent().unwrap();
    let result = save(folder, &fixture(), || {
        let temp = only_file(folder);
        fs::remove_file(&temp).unwrap();
        fs::write(temp, b"unrelated").unwrap();
        Ok(())
    });
    assert_eq!(result, Err("exportFailed".into()));
    assert_eq!(fs::read(only_file(folder)).unwrap(), b"unrelated");
    fs::remove_dir_all(folder).unwrap();
}
