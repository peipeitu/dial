use super::*;
use crate::codex_history::UsageHistory;
use crate::tests::temp_jsonl_path;
use serde_json::{json, Value};
use std::fs;

fn read(path: &Path, dir: &str, details: bool) -> Value {
    let inventory = read_inventory(path, Path::new(dir), details).unwrap();
    let mut value = serde_json::to_value(inventory).unwrap();
    let mut storage = value.as_object_mut().unwrap().remove("storage").unwrap();
    assert_eq!(
        storage
            .as_object_mut()
            .unwrap()
            .remove("revision")
            .unwrap()
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert_eq!(
        storage,
        json!({"mode":"legacy","shared":false,"canMigrate":path.is_file(),"canRollback":false,"canReviewRestore":false,"pathBlocked":false,"collection":"normal"})
    );
    value
}

fn session(date: &str) -> Value {
    json!({"createdDate":date,"model":"private-model","source":"private-source",
        "workspace":"private-project","tokensUsed":98989898})
}

#[test]
fn overview_exposes_only_anonymous_coverage_and_counts() {
    let path = temp_jsonl_path("usage-history.json");
    let data = json!({
        "codex": {
            "/private/home": {
                "dailyTokens":{"2024-02-29":7,"2024-03-01":0,"private-day":99999999},
                "sessions":{"private-thread":session("2024-02-29"),"other":session("2024-03-02"),
                    "invalid":session("2025-02-29"),"no-date":session("private-date")},
                "rateLimitHistory":[{"id":"private-id","label":"private-label","windowMinutes":300,
                    "points":[{"timestamp":"private-timestamp","usedPercent":31.2,"remainingPercent":68.8}]}]
            },
            "/private/home2":{"sessions":{"other":session("2024-02-29")},"dailyTokens":{"2024-02-29":800}},
            "/empty":{}
        },
        "codexAccounts":{
            "private-account-a":{"fetchedAt":"private-a","dailyTokens":{"2024-01-04":12345,"2024-01-30":23456,
                "2024-01-05":0,"2024-01-00":9,"private-data":9999999},"lifetimeTokens":123456789},
            "private-account-b":{"fetchedAt":"private-b","dailyTokens":{"2025-02-28":9988}},
            "private-account-c":{"fetchedAt":"private-c","dailyTokens":{"2024-1-003":8,"2024-02-31":7}},
            "private-account-d":{"fetchedAt":"private-d","dailyTokens":{"2024-01-10":456,"2024-01-30":9}}
        }
    }).to_string();
    fs::write(&path, &data).unwrap();
    let mut expected = json!({
        "accountSnapshots":4,"localDirectories":2,"sessions":5,"quotaSamples":1,"local":null,
        "accounts":[
            {"days":1,"firstDate":"2025-02-28","lastDate":"2025-02-28"},
            {"days":2,"firstDate":"2024-01-10","lastDate":"2024-01-30"},
            {"days":3,"firstDate":"2024-01-04","lastDate":"2024-01-30"},
            {"days":0,"firstDate":null,"lastDate":null}
        ]
    });
    assert_eq!(read(&path, "/private/home", false), expected);
    expected["local"] = json!({"sessions":4,"undatedSessions":2,"quotaSamples":1,"days":[
        {"date":"2024-03-02","tokens":null,"sessions":1},
        {"date":"2024-03-01","tokens":0,"sessions":0},
        {"date":"2024-02-29","tokens":7,"sessions":1}
    ]});
    assert_eq!(read(&path, "/private/home", true), expected);
    expected["local"] = json!({"sessions":0,"undatedSessions":0,"quotaSamples":0,"days":[]});
    assert_eq!(read(&path, "/private", true), expected);
    assert_eq!(fs::read_to_string(&path).unwrap(), data);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn missing_legacy_and_unreadable_inventory_never_creates_or_rewrites_files() {
    let path = temp_jsonl_path("history.json");
    let root = path.parent().unwrap();
    let missing = root.join("absent/history.json");
    assert_eq!(
        read(&missing, "home", false),
        json!({
            "accountSnapshots":0,"localDirectories":0,"sessions":0,"quotaSamples":0,"accounts":[],"local":null
        })
    );
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    fs::write(
        &path,
        r#"{"codex":{"home":{"dailyTokens":{"2020-02-29":300}}}}"#,
    )
    .unwrap();
    let result = read(&path, "home", true);
    assert_eq!(result["localDirectories"], 1);
    assert_eq!(
        result["local"]["days"],
        json!([{"date":"2020-02-29","tokens":300,"sessions":0}])
    );
    for invalid in [
        "{",
        r#"{"codex":{"home":{"privateKey":1}}}"#,
        r#"{"futureVersion":3}"#,
    ] {
        fs::write(&path, invalid).unwrap();
        assert_eq!(
            read_inventory(&path, Path::new("home"), true)
                .err()
                .as_deref(),
            Some("historyReadFailed")
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    }
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn arrays_and_duplicate_map_keys_cannot_authorize_history_replacement() {
    let path = temp_jsonl_path("history.json");
    let invalid = [
        "[]",
        r#"{"codex":{"saved":[]}}"#,
        r#"{"codex":{"saved":{"sessions":{"a":["2026-01-01","model","source","dir",1]}}}}"#,
        r#"{"codexAccounts":{"saved":["now",null,{}]}}"#,
        r#"{"codex":{"saved":{"rateLimitHistory":[["id","label",300,[]]]}}}"#,
        r#"{"codex":{"saved":{"rateLimitHistory":[{"id":"w","label":"l","windowMinutes":300,"points":[["time",1,99]]}]}}}"#,
        r#"{"codex":{"a":{},"a":{}}}"#,
        r#"{"codex":{"home":{"sessions":{"a":{"createdDate":"","model":"","source":"","workspace":"","tokensUsed":1},"a":{"createdDate":"","model":"","source":"","workspace":"","tokensUsed":2}}}}}"#,
        r#"{"codexAccounts":{"a":{"fetchedAt":"now","dailyTokens":{}},"a":{"fetchedAt":"then","dailyTokens":{}}}}"#,
        r#"{"codex":{"a":{"dailyTokens":{"2020-01-01":20,"2020-01-01":10}}}}"#,
        r#"{"codexAccounts":{"a":{"fetchedAt":"now","dailyTokens":{"2020-01-01":20,"2020-01-01":10}}}}"#,
    ];
    let mut accepted = Vec::new();
    for (case, bytes) in invalid.iter().enumerate() {
        fs::write(&path, bytes).unwrap();
        if UsageHistory::load(&path).is_ok()
            || read_inventory(&path, Path::new("home"), true).is_ok()
        {
            accepted.push(case);
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), *bytes);
    }
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
    assert!(
        accepted.is_empty(),
        "accepted invalid fixtures {accepted:?}"
    );
}

#[test]
fn three_year_inventory_counts_all_directories_but_returns_daily_values_only_for_selected_home() {
    let path = temp_jsonl_path("history.json");
    let start = NaiveDate::from_ymd_opt(2022, 1, 1).unwrap();
    let mut days = serde_json::Map::new();
    let mut sessions = serde_json::Map::new();
    for i in 0..1095 {
        let date = (start + chrono::Duration::days(i)).to_string();
        days.insert(date.clone(), json!(i));
        for n in 0..4 {
            sessions.insert(format!("private-id-{i}-{n}"), session(&date));
        }
    }
    let mut accounts = serde_json::Map::new();
    for n in 0..4 {
        accounts.insert(
            format!("dir::team::subject-{n}"),
            json!({"fetchedAt":"private","dailyTokens":days}),
        );
    }
    let input = json!({"codex":{"dir":{"dailyTokens":days,"sessions":sessions},"other":{"sessions":sessions}},
        "codexAccounts":accounts}).to_string();
    fs::write(&path, &input).unwrap();
    let overview = read(&path, "dir", false);
    assert_eq!(overview["accountSnapshots"], 4);
    assert_eq!(overview["accounts"][0]["days"], 1095);
    assert_eq!(overview["sessions"], 8760);
    assert_eq!(overview["local"], Value::Null);
    let result = read(&path, "dir", true);
    assert_eq!(result["local"]["sessions"], 4380);
    let series = result["local"]["days"].as_array().unwrap();
    assert_eq!(series.len(), 1095);
    for (i, row) in series.iter().rev().enumerate() {
        assert_eq!(row["tokens"], i);
        assert_eq!(row["sessions"], 4);
    }
    assert!(!result.to_string().contains("private"));
    assert_eq!(fs::read_to_string(&path).unwrap(), input);
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}
