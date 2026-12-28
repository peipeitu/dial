use super::*;
use providers::{
    chatgpt::{
        build_chatgpt_activity_summary, read_chatgpt_account, read_chatgpt_threads_from_path,
        try_read_chatgpt_sqlite_threads,
    },
    copilot::{read_copilot_threads_from_path, try_read_copilot_sqlite_threads},
    cursor::{read_cursor_threads_from_path, try_read_cursor_sqlite_threads},
    messages::{collect_chat_events, timestamp_ms_from_value},
};
use rusqlite::Connection;

fn chat_events(messages: &Value) -> Vec<UsageEvent> {
    let mut events = Vec::new();
    collect_chat_events(messages, "id", "model", &mut events, &mut Vec::new(), false);
    events.into_iter().map(|(event, _)| event).collect()
}

#[test]
fn chat_messages_count_text_parts_once_and_prefer_explicit_usage() {
    let messages = json!({
        "messages": [
            {"role":"assistant", "content":[{"text":"abcdefgh"}], "usage":{"total_tokens":50}},
            {"role":"user", "content":{"parts":[{"text":"abcd"},{"text":"efgh"}]}},
            {"role":"assistant", "content":"  "},
            {"role":"assistant", "text":"abcd", "messages":[{"role":"user", "text":"abcdefgh"}]},
            {"role":"user", "content":["abcd", {"role":"assistant","text":"x","usage":{"totalTokens":42}}]}
        ]
    });
    let events = chat_events(&messages);
    let totals: Vec<_> = events.iter().map(|event| event.total_tokens).collect();
    assert_eq!(totals, [50, 2, 1, 2, 1, 42]);
}

#[test]
fn chat_export_preserves_fractional_event_times() {
    let messages = json!([
        {"create_time":1700000000.125, "content":"abcd"},
        {"create_time":"1700000000.125", "content":"abcd"},
        {"timestamp":1700000000125.0, "content":"abcd"},
        {"timestamp":1700000000125_i64, "content":"abcd"},
        {"timestamp":"2023-11-14T22:13:20.125Z", "content":"abcd"}
    ]);
    let events = chat_events(&messages);
    assert_eq!(events.len(), 5);
    for event in events {
        assert_eq!(event.timestamp_ms, 1_700_000_000_125);
    }
    for value in [json!("NaN"), json!("inf"), json!(i64::MIN), json!(1e100)] {
        assert_eq!(timestamp_ms_from_value(&value), None);
    }
}

#[test]
fn chatgpt_account_ignores_conversations_under_users_directory() {
    let dir = env::temp_dir().join(format!("dial-account-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let home = dir.join("Users/example/chatgpt-export");
    fs::create_dir_all(&home).unwrap();
    let export = home.join("conversations.json");
    fs::write(&export, r#"[{"name":"Participant","plan":"pro"}]"#).unwrap();
    for root in [&home, &export] {
        let account = read_chatgpt_account(std::slice::from_ref(root));
        assert_eq!(account.display_name, "ChatGPT");
        assert_eq!(account.plan_type, None);
    }
    fs::write(
        home.join("user.json"),
        r#"{"name":"Example","plan":"plus"}"#,
    )
    .unwrap();
    let account = read_chatgpt_account(&[home]);
    assert_eq!(account.display_name, "Example");
    assert_eq!(account.plan_type.as_deref(), Some("plus"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn editor_sqlite_skips_non_text_rows_without_losing_valid_chat() {
    let path = tests::temp_jsonl_path("state.vscdb");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE ItemTable (key TEXT, value BLOB);
        INSERT INTO ItemTable VALUES ('unrelated', NULL), ('binary', X'FF');",
    )
    .unwrap();
    let chat = json!({"role":"assistant","usage":{"total_tokens":50},"text":"sample"});
    db.execute(
        "INSERT INTO ItemTable VALUES ('chat', ?1)",
        [chat.to_string()],
    )
    .unwrap();
    drop(db);
    for parse in [
        try_read_copilot_sqlite_threads,
        try_read_cursor_sqlite_threads,
    ] {
        let threads = parse(&path).unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].thread.tokens_used, 50);
    }
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn chatgpt_sqlite_keeps_message_beside_numeric_id_and_fractional_time() {
    let path = tests::temp_jsonl_path("chat.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE messages (conversation_id TEXT, message TEXT, create_time REAL);
        INSERT INTO messages VALUES ('123', 'abcdefgh', 1700000000.125);",
    )
    .unwrap();
    drop(db);
    let threads = try_read_chatgpt_sqlite_threads(&path).unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].thread.tokens_used, 2);
    assert_eq!(
        threads[0].thread.usage_events[0].timestamp_ms,
        1_700_000_000_125
    );
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn overlapping_exports_are_merged_after_cache_lookup_and_before_activity_counts() {
    let a = tests::temp_jsonl_path("conversations-a.json");
    let dir = a.parent().unwrap();
    let b = dir.join("conversations-b.json");
    let message = |id: &str, tokens: u64| {
        json!({"message": {
            "author":{"role":"assistant"}, "id":id, "create_time":1700000000.125,
            "content":{"parts":["private-text-fixture"]}, "usage":{"total_tokens":tokens}
        }})
    };
    let write = |file: &Path, mapping: Value| {
        fs::write(
            file,
            json!([{"id":"session", "mapping":mapping}]).to_string(),
        )
        .unwrap();
    };
    write(&a, json!({"a":message("one",10),"b":message("two",20)}));
    write(&b, json!({"b":message("two",20),"c":message("three",30)}));
    let cache = ScanCacheStore::default();
    let run = |files: Vec<PathBuf>, force, hits, count, tokens| {
        let (threads, diagnostics) = providers::messages::scan_chat_files(
            &cache,
            ScanRequest {
                force,
                files,
                provider: "chatgpt".into(),
                source_key: "sample".into(),
                cache_path: dir.join("test-cache.json"),
                parser_version: "sample-v1".into(),
            },
            read_chatgpt_threads_from_path,
        );
        assert_eq!(diagnostics.cache_hits, hits);
        assert!(diagnostics.cache_write_succeeded);
        let db = Connection::open(dir.join("test-cache.dial-cache")).unwrap();
        let (rows, leaks): (i64, i64) = db
            .query_row(
                "SELECT count(*),total(instr(data,?1)>0) > 0 FROM entries",
                ["private-text-fixture"],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(rows > 0);
        assert_eq!(leaks, 0);
        drop(db);
        let now = Local.timestamp_millis_opt(1_700_000_001_000).unwrap();
        assert_eq!(
            threads
                .iter()
                .map(|thread| thread_usage_total(thread, now.timestamp_millis()))
                .sum::<u64>(),
            tokens
        );
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].tokens_used, tokens);
        let activity = build_chatgpt_activity_summary(&threads, now).unwrap();
        assert_eq!(activity.windows[0].count, count);
        let stats = build_stats_from_threads(
            threads,
            now,
            7,
            tests::test_account(),
            None,
            None,
            false,
            json!({}),
        );
        assert_eq!(stats.featured.today_tokens, tokens);
        assert_eq!(stats.latest_threads[0].tokens_used, tokens);
        assert_eq!(stats.models[0].value, tokens);
    };
    run(vec![a.clone(), b.clone()], false, 0, 3, 60);
    run(vec![b.clone(), a.clone()], false, 2, 3, 60);
    run(vec![a.clone(), b.clone()], true, 0, 3, 60);
    fs::remove_file(&a).unwrap();
    run(vec![b.clone()], false, 1, 2, 50);
    write(&a, json!({"a":message("one",10),"b":message("two",20)}));
    run(vec![a.clone(), b.clone()], false, 1, 3, 60);
    fs::remove_file(&b).unwrap();
    run(vec![a.clone()], false, 1, 2, 30);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn editor_sqlite_respects_provider_specific_keys_in_shared_storage() {
    let path = tests::temp_jsonl_path("state.vscdb");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE ItemTable (key TEXT, value TEXT)")
        .unwrap();
    for (key, count) in [
        ("workbench.panel.aichat.view.aichat.chatdata", 10),
        ("GitHub.copilot-chat", 20),
    ] {
        let chat = json!({"sessionId":"shared","messages":[{"role":"assistant","id":"m","timestamp":1700000000,"usage":{"total_tokens":count}}]});
        db.execute(
            "INSERT INTO ItemTable VALUES (?1, ?2)",
            [key, &chat.to_string()],
        )
        .unwrap();
    }
    drop(db);
    for (parse, expected) in [
        (read_cursor_threads_from_path as fn(&Path) -> _, 10),
        (read_copilot_threads_from_path, 20),
    ] {
        let records = parse(&path).unwrap();
        assert_eq!(
            records.iter().map(|r| r.thread.tokens_used).sum::<u64>(),
            expected
        );
    }
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn editor_copies_require_stable_session_message_and_consistent_measurements() {
    let a = tests::temp_jsonl_path("chat-a.json");
    let dir = a.parent().unwrap();
    let b = dir.join("chat-b.json");
    let chat = json!({"conversationId":"s","cwd":"one","messages":[{"role":"assistant","id":"m","timestamp":1700000000,"text":"abcdefgh","usage":{"total_tokens":2}}]});
    for parse in [
        read_cursor_threads_from_path,
        read_copilot_threads_from_path,
    ] {
        let run = |left: &Value, right: &Value, same_file: bool| {
            fs::write(&a, left.to_string()).unwrap();
            fs::write(&b, right.to_string()).unwrap();
            let mut records = parse(&a).unwrap();
            records.extend(parse(if same_file { &a } else { &b }).unwrap());
            providers::messages::merge_chat_records(records).len()
        };
        assert_eq!(run(&chat, &chat, false), 1);
        assert_eq!(run(&chat, &chat, true), 2);
        for ptr in ["/conversationId", "/messages/0/id", "/messages/0/timestamp"] {
            let mut missing = chat.clone();
            *missing.pointer_mut(ptr).unwrap() = Value::Null;
            assert_eq!(run(&missing, &missing, false), 2, "{ptr}");
        }
        for (ptr, v) in [
            ("/conversationId", json!("s2")),
            ("/cwd", json!("two")),
            ("/messages/0/id", json!("m2")),
            ("/messages/0/timestamp", json!(1700000001)),
            ("/messages/0/role", json!("user")),
            ("/messages/0/usage", Value::Null),
            ("/messages/0/usage/total_tokens", json!(10)),
            ("/messages/0/model", json!("another")),
        ] {
            let mut different = chat.clone();
            if ptr.ends_with("/model") {
                different["messages"][0]["model"] = v;
            } else {
                *different.pointer_mut(ptr).unwrap() = v;
            }
            assert_eq!(run(&chat, &different, false), 2, "{ptr}");
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cursor_duplicate_composer_headers_are_separate_from_message_details() {
    let a = tests::temp_jsonl_path("state.vscdb");
    let dir = a.parent().unwrap();
    fs::create_dir(dir.join("other")).unwrap();
    let b = dir.join("other/state.vscdb");
    let db = Connection::open(&a).unwrap();
    db.execute_batch("CREATE TABLE ItemTable (key TEXT,value TEXT)")
        .unwrap();
    let header = json!({"allComposers":[{"composerId":"s","createdAt":1700000000,"lastUpdatedAt":1700000500,"totalTokens":45}]});
    db.execute(
        "INSERT INTO ItemTable VALUES ('composer.composerHeaders',?1)",
        [header.to_string()],
    )
    .unwrap();
    drop(db);
    fs::copy(&a, &b).unwrap();
    let detail = dir.join("chat.json");
    fs::write(&detail,json!({"composerId":"s","messages":[{"id":"m","role":"assistant","timestamp":1700000500,"usage":{"total_tokens":45}}]}).to_string()).unwrap();
    let records = [a.clone(), b, detail]
        .iter()
        .flat_map(|file| read_cursor_threads_from_path(file).unwrap())
        .collect();
    let threads = providers::messages::merge_chat_records(records);
    assert_eq!(threads.len(), 2);
    assert_eq!(
        threads
            .iter()
            .filter(|t| t.source == "Cursor Composer")
            .count(),
        1
    );
    fs::remove_dir_all(dir).unwrap();
}
