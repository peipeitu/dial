//! The benchmark changes exactly one known session. Include the full cost
//! of discovering other members of its bucket in the reconstructed history.
use super::*;
use std::collections::BTreeMap;

fn kind(id: &str) -> i64 {
    2 + i64::from(Sha256::digest(id.as_bytes())[0] % 32)
}

#[derive(Default, Serialize)]
struct Group<'a> {
    sessions: BTreeMap<&'a str, &'a HistoricalSession>,
}

pub(super) fn save(
    tx: &Transaction,
    home: &str,
    local: &CodexUsageHistory,
    changed: Option<&str>,
) -> Result<usize> {
    let header = CodexUsageHistory {
        daily_tokens: local.daily_tokens.clone(),
        rate_limit_history: local.rate_limit_history.clone(),
        ..Default::default()
    };
    let mut count = put(tx, LOCAL, home, &header)?;
    let mut groups = BTreeMap::<i64, Group>::new();
    let selected = changed.map(kind);
    if let Some(k) = selected {
        // A deletion can empty the final slot. Never resurrect its old bytes.
        groups.entry(k).or_default();
    }
    for (id, session) in &local.sessions {
        let k = kind(id);
        if selected.is_none_or(|target| target == k) {
            groups.entry(k).or_default().sessions.insert(id, session);
        }
    }
    for (k, group) in groups {
        count += put(tx, k, home, &group)?;
    }
    Ok(count)
}

pub(super) fn merge(history: &mut UsageHistory, home: &str, k: i64, bytes: &[u8]) -> Result<()> {
    let local = history.codex.get_mut(home).ok_or("missing directory")?;
    let group = serde_json::from_slice::<Object<CodexUsageHistory>>(bytes)?.0;
    if !group.daily_tokens.is_empty() || !group.rate_limit_history.is_empty() {
        return Err("unexpected bucket metadata".into());
    }
    for (id, session) in group.sessions {
        if kind(&id) != k || local.sessions.insert(id, session).is_some() {
            return Err("misplaced or duplicate session".into());
        }
    }
    Ok(())
}

#[test]
fn deletion_of_last_member_and_date_correction_survive_reopen() -> Result<()> {
    let file = temp_jsonl_path("prototype.db");
    let mut expected = UsageHistory::default();
    let local = expected.codex.entry("dir".into()).or_default();
    let session = HistoricalSession {
        created_date: "2024-01-01".into(),
        model: "fixture".into(),
        source: "cli".into(),
        workspace: "sample".into(),
        tokens_used: 1,
    };
    local.sessions.insert("first".into(), session.clone());
    local.sessions.insert("second".into(), session);
    assert_ne!(kind("first"), kind("second"));
    let state = State {
        schema_version: 1,
        ..State::default()
    };
    let mut db = create(&file, &state, &expected, true)?;
    let local = expected.codex.get_mut("dir").unwrap();
    local.sessions.remove("first");
    local.sessions.get_mut("second").unwrap().created_date = "2024-01-03".into();
    update(&mut db, 0, |tx, _, _| {
        Ok(save(tx, "dir", local, Some("first"))? + save(tx, "dir", local, Some("second"))?)
    })?;
    drop(db);
    assert_eq!(read_db(&mut open(&file)?)?.1, expected);
    fs::remove_dir_all(file.parent().unwrap())?;
    Ok(())
}
