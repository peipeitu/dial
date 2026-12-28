use crate::providers::storage::{scan_candidate_files, DEFAULT_SCAN_MAX_DEPTH};
use std::io::Write;

use super::*;
use crate::tests::temp_jsonl_path;

fn row(id: &str, tokens: u64, second: u32) -> Value {
    json!({
        "type":"assistant","sessionId":"session","cwd":"/project",
        "timestamp":format!("2026-03-09T12:00:{second:02}Z"),
        "message":{"model":"x","id":id,"usage":{"output_tokens":tokens}}
    })
}

fn write(path: &Path, rows: &[Value]) {
    fs::write(
        path,
        rows.iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
}

fn scan(dir: &Path, force: bool) -> (Vec<Thread>, ScanDiagnostics) {
    let mut request = scan_request(
        "claude",
        PARSER_VERSION,
        &[dir.to_owned()],
        scan_all_candidate_files(dir, is_claude_session_file).unwrap(),
        force,
    );
    request.cache_path = dir.join("cache.json");
    scan_claude_files(&ScanCacheStore::default(), request)
}

#[test]
fn claude_overlapping_files_stay_consistent_after_cache_hits_updates_and_deletion() {
    let first = temp_jsonl_path("a.jsonl");
    let dir = first.parent().unwrap();
    let second = dir.join("b.jsonl");
    write(&first, &[row("one", 10, 1), row("two", 20, 2)]);
    write(&second, &[row("two", 20, 2), row("three", 30, 3)]);
    for (force, hits) in [(false, 0), (false, 2), (true, 0)] {
        let (threads, diagnostics) = scan(dir, force);
        assert_eq!(diagnostics.cache_hits, hits);
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].usage_events.len(), 3);
        assert_eq!(threads[0].tokens_used, 60);
        let now = DateTime::parse_from_rfc3339("2026-03-09T12:01:00Z")
            .unwrap()
            .with_timezone(&Local);
        let limits = build_claude_estimated_rate_limits(&threads, now).unwrap();
        let limit = claude_estimated_token_limit(
            "AI_USAGE_CLAUDE_5H_TOKEN_LIMIT",
            CLAUDE_ESTIMATED_5H_TOKEN_LIMIT,
        );
        assert_eq!(
            limits.windows[0].used_percent,
            (60.0 / limit as f64 * 100.0).min(100.0)
        );
        let stats = build_stats_from_threads(
            threads,
            now,
            7,
            read_claude_account(&dir.join("profile")),
            None,
            None,
            false,
            json!({}),
        );
        assert_eq!(stats.totals.total_tokens, 60);
        assert_eq!(stats.featured.today_tokens, 60);
        assert_eq!(stats.latest_threads[0].tokens_used, 60);
        assert_eq!(stats.workspaces[0].value, 60);
    }
    write(&second, &[row("two", 7, 4), row("three", 3000, 3)]);
    let (updated, diagnostics) = scan(dir, false);
    assert_eq!(diagnostics.cache_hits, 1);
    assert_eq!(updated[0].tokens_used, 3017);
    fs::remove_file(&second).unwrap();
    let (restored, diagnostics) = scan(dir, false);
    assert_eq!(diagnostics.cache_hits, 1);
    assert_eq!(diagnostics.deleted_files, 1);
    assert_eq!(restored[0].tokens_used, 30);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_copies_require_unambiguous_session_and_agent_identity() {
    let path = temp_jsonl_path("source.jsonl");
    let dir = path.parent().unwrap();
    let mut separate = Vec::new();
    for (key, value) in [
        ("sessionId", json!("other")),
        ("sessionId", Value::Null),
        ("cwd", json!("/other")),
        ("isSidechain", json!(true)),
        ("agentId", json!("another")),
    ] {
        let mut other = row("a", 1, 1);
        other[key] = value;
        separate.push(other);
    }
    let mut agent = row("a", 1, 1);
    agent["isSidechain"] = json!(true);
    agent["agentId"] = json!("worker");
    // Session ID from filename alone, or sidechain with no agent, is insufficient.
    separate.push(separate[1].clone());
    separate.push(separate[3].clone());
    for (index, item) in separate.iter().enumerate() {
        let file = dir.join(index.to_string());
        fs::create_dir(&file).unwrap();
        write(&file.join("session.jsonl"), std::slice::from_ref(item));
    }
    for (name, item) in [("main", row("a", 1, 1)), ("agent", agent)] {
        let first = dir.join(format!("{name}.jsonl"));
        write(&first, &[item]);
        fs::copy(first, dir.join(format!("{name}-copy.jsonl"))).unwrap();
    }
    let (threads, _) = scan(dir, false);
    assert_eq!(threads.len(), separate.len() + 2);
    assert!(threads.iter().all(|thread| thread.tokens_used == 1));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_copies_preserve_anonymous_messages_and_conflicting_evidence() {
    let first = temp_jsonl_path("a.jsonl");
    let dir = first.parent().unwrap();
    let second = dir.join("b.jsonl");
    let mut by_uuid = row("", 2, 1);
    by_uuid["uuid"] = json!("same");
    let mut req_a = row("req", 4, 1);
    req_a["requestId"] = json!("a");
    let mut req_b = req_a.clone();
    req_b["requestId"] = json!("b");
    let mut no_timestamp = row("missing-time", 7, 1);
    no_timestamp["timestamp"] = Value::Null;
    let mut model_b = row("other-model", 8, 1);
    model_b["message"]["model"] = json!("y");
    write(
        &first,
        &[
            row("same", 1, 1),
            by_uuid.clone(),
            row("", 3, 1),
            req_a,
            row("other-model", 8, 1),
            row("tie", 10, 1),
            no_timestamp,
        ],
    );
    write(
        &second,
        &[
            row("same", 1, 1),
            by_uuid,
            row("", 3, 1),
            req_b,
            model_b,
            row("tie", 11, 1),
            row("missing-time", 9, 2),
        ],
    );
    let (threads, _) = scan(dir, false);
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].usage_events.len(), 12);
    let undated = threads[0]
        .usage_events
        .iter()
        .find(|event| event.total_tokens == 7)
        .unwrap();
    assert_eq!(undated.timestamp_ms, 0);
    assert_eq!(
        threads[0].tokens_used,
        1 + 2 + 3 + 3 + 4 + 4 + 8 + 8 + 10 + 11 + 7 + 9
    );
    assert_eq!(threads[0].model, "x");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unbounded_candidate_scan_keeps_deep_claude_sessions() {
    let root = temp_jsonl_path("claude-projects");
    fs::create_dir_all(&root).expect("scan root should be created");
    let mut nested = root.clone();
    for depth in 0..DEFAULT_SCAN_MAX_DEPTH {
        nested = nested.join(format!("level-{depth}"));
    }
    fs::create_dir_all(&nested).expect("nested fixture should be created");
    let session = nested.join("session.jsonl");
    fs::write(&session, "{}").expect("deep Claude session should exist");

    let limited = scan_candidate_files(&root, is_claude_session_file)
        .expect("depth limiting is not an enumeration failure");
    let unbounded = scan_all_candidate_files(&root, is_claude_session_file)
        .expect("fixture enumeration should be complete");

    assert!(limited.is_empty());
    assert_eq!(unbounded, vec![session]);

    let _ = fs::remove_dir_all(root.parent().unwrap());
}

#[test]
fn read_claude_session_deduplicates_repeated_assistant_updates() {
    let file_path = temp_jsonl_path("session-one.jsonl");
    let rows = [
        json!({
          "type": "custom-title",
          "customTitle": "Dedup session",
          "sessionId": "session-one"
        }),
        json!({
          "type": "user",
          "timestamp": "2026-06-30T10:00:00.000Z",
          "sessionId": "session-one",
          "cwd": "/work/app",
          "entrypoint": "cli",
          "message": { "role": "user", "content": "hello" }
        }),
        json!({
          "type": "assistant",
          "timestamp": "2026-06-30T10:00:10.000Z",
          "sessionId": "session-one",
          "cwd": "/work/app",
          "message": {
            "id": "msg-one",
            "model": "claude-opus-4-8",
            "usage": {
              "input_tokens": 10,
              "cache_creation_input_tokens": 20,
              "cache_read_input_tokens": 30,
              "output_tokens": 40
            }
          }
        }),
        json!({
          "type": "assistant",
          "timestamp": "2026-06-30T10:00:12.000Z",
          "sessionId": "session-one",
          "cwd": "/work/app",
          "message": {
            "id": "msg-one",
            "model": "claude-opus-4-8",
            "usage": {
              "input_tokens": 10,
              "cache_creation_input_tokens": 20,
              "cache_read_input_tokens": 30,
              "output_tokens": 40
            }
          }
        }),
    ];
    let mut file = File::create(&file_path).expect("test jsonl should be created");
    for row in rows {
        writeln!(file, "{row}").expect("test jsonl row should be written");
    }

    let session = read_claude_session(&file_path).expect("session should parse");

    assert_eq!(session.id, "session-one");
    assert_eq!(session.title, "Dedup session");
    assert_eq!(session.source, "CLI");
    assert_eq!(session.tokens_used, 100);
    assert_eq!(session.usage_events.len(), 1);

    let _ = fs::remove_dir_all(file_path.parent().unwrap());
}

#[test]
fn read_claude_account_uses_latest_telemetry_identity() {
    let telemetry_file = temp_jsonl_path("events.json");
    let home = telemetry_file.parent().unwrap().to_path_buf();
    let telemetry_dir = home.join("telemetry");
    fs::create_dir_all(&telemetry_dir).expect("telemetry dir should be created");
    let telemetry_file = telemetry_dir.join("events.json");
    let rows = [
        json!({
          "event_data": {
            "client_timestamp": "2026-06-30T09:00:00.000Z",
            "email": "old@example.com",
            "user_type": "external",
            "env": { "is_claude_ai_auth": true }
          }
        }),
        json!({
          "event_data": {
            "client_timestamp": "2026-06-30T10:00:00.000Z",
            "email": "new@example.com",
            "user_type": "external",
            "env": { "is_claude_ai_auth": true }
          }
        }),
    ];
    let mut file = File::create(&telemetry_file).expect("telemetry file should be created");
    for row in rows {
        writeln!(file, "{row}").expect("telemetry row should be written");
    }

    let account = read_claude_account(&home);

    assert_eq!(account.display_name, "new@example.com");
    assert_eq!(account.initials, "N");
    assert_eq!(account.plan_type.as_deref(), Some("external"));
    assert_eq!(account.plan_label, "Claude.ai account");

    let _ = fs::remove_dir_all(home);
}

#[test]
fn read_claude_account_prefers_subscription_plan_over_user_type() {
    let telemetry_file = temp_jsonl_path("events.json");
    let home = telemetry_file.parent().unwrap().to_path_buf();
    let telemetry_dir = home.join("telemetry");
    fs::create_dir_all(&telemetry_dir).expect("telemetry dir should be created");
    let telemetry_file = telemetry_dir.join("events.json");
    let row = json!({
      "event_data": {
        "client_timestamp": "2026-06-30T10:00:00.000Z",
        "email": "paid@example.com",
        "user_type": "external",
        "subscription_type": "max",
        "env": { "is_claude_ai_auth": true }
      }
    });
    let mut file = File::create(&telemetry_file).expect("telemetry file should be created");
    writeln!(file, "{row}").expect("telemetry row should be written");

    let account = read_claude_account(&home);

    assert_eq!(account.display_name, "paid@example.com");
    assert_eq!(account.plan_type.as_deref(), Some("max"));
    assert_eq!(account.plan_label, "Claude Max");

    let _ = fs::remove_dir_all(home);
}

#[test]
fn read_claude_account_keeps_older_plan_for_same_email() {
    let telemetry_file = temp_jsonl_path("events.json");
    let home = telemetry_file.parent().unwrap().to_path_buf();
    let telemetry_dir = home.join("telemetry");
    fs::create_dir_all(&telemetry_dir).expect("telemetry dir should be created");
    let telemetry_file = telemetry_dir.join("events.json");
    let rows = [
        json!({
          "event_data": {
            "client_timestamp": "2026-06-30T09:00:00.000Z",
            "email": "latest@example.com",
            "user_type": "external",
            "organizationRateLimitTier": "default_claude_max_5x",
            "env": { "is_claude_ai_auth": true }
          }
        }),
        json!({
          "event_data": {
            "client_timestamp": "2026-06-30T10:00:00.000Z",
            "email": "latest@example.com",
            "user_type": "external",
            "env": { "is_claude_ai_auth": true }
          }
        }),
    ];
    let mut file = File::create(&telemetry_file).expect("telemetry file should be created");
    for row in rows {
        writeln!(file, "{row}").expect("telemetry row should be written");
    }

    let account = read_claude_account(&home);

    assert_eq!(account.display_name, "latest@example.com");
    assert_eq!(account.plan_type.as_deref(), Some("default_claude_max_5x"));
    assert_eq!(account.plan_label, "Claude Max 5x");

    let _ = fs::remove_dir_all(home);
}

#[test]
fn read_claude_account_isolates_plan_on_switch_and_return() {
    let home = temp_jsonl_path("profile");
    let telemetry = home.join("telemetry");
    fs::create_dir_all(&telemetry).unwrap();
    let sessions = home.join("projects");
    fs::create_dir_all(&sessions).unwrap();
    write(&sessions.join("local.jsonl"), &[row("local", 23, 1)]);
    let account = |hour: u32, email: &str, plan: Option<&str>| {
        json!({"event_data":{
            "client_timestamp":format!("2026-06-30T{hour:02}:00:00Z"),
            "email":email, "subscription_type":plan,
            "env":{"is_claude_ai_auth":true}
        }})
    };
    let first = "first@example.com";
    let next = "next@example.com";
    write(
        &telemetry.join("first.json"),
        &[account(8, first, Some("pro"))],
    );
    assert_eq!(read_claude_account(&home).plan_label, "Claude Pro");
    let (cold, _) = scan(&sessions, false);

    write(&telemetry.join("next.json"), &[account(9, next, None)]);
    let switched = read_claude_account(&home);
    assert_eq!(switched.display_name, next);
    assert_eq!(switched.plan_label, "Claude.ai account");
    assert!(switched.plan_type.is_none());

    write(
        &telemetry.join("more.json"),
        &[account(11, first, None), account(10, next, Some("max"))],
    );
    let returned = read_claude_account(&home);
    assert_eq!(returned.display_name, first);
    assert_eq!(returned.plan_label, "Claude Pro");
    let (warm, diagnostics) = scan(&sessions, false);
    assert_eq!(diagnostics.cache_hits, 1);
    assert_eq!(cold[0].tokens_used, 23);
    assert_eq!(warm[0].tokens_used, 23);
    fs::remove_dir_all(home.parent().unwrap()).unwrap();
}

#[test]
fn read_claude_account_rejects_unattributed_or_conflicting_fallbacks() {
    let home = temp_jsonl_path("profile");
    let telemetry = home.join("telemetry");
    fs::create_dir_all(&telemetry).unwrap();
    write(
        &telemetry.join("events.json"),
        &[
            json!({"client_timestamp":"2026-06-30T10:00:00Z","email":"new@example.com"}),
            json!({"client_timestamp":"2026-06-30T11:00:00Z","subscription_type":"max"}),
        ],
    );
    fs::write(home.join("settings.json"), r#"{"plan":"pro"}"#).unwrap();
    let config = home.parent().unwrap().join(".claude.json");
    fs::write(
        &config,
        r#"{"primaryAccount":{"email":"old@example.com","plan":"team"}}"#,
    )
    .unwrap();
    let account = read_claude_account(&home);
    assert_eq!(account.display_name, "new@example.com");
    assert!(account.plan_type.is_none());

    fs::write(
        &config,
        r#"{"primaryAccount":{"email":"new@example.com","plan":"team"}}"#,
    )
    .unwrap();
    assert_eq!(read_claude_account(&home).plan_label, "Claude Team");
    fs::remove_dir_all(home.parent().unwrap()).unwrap();
}

#[test]
fn read_claude_account_does_not_guess_between_tied_or_missing_identities() {
    let home = temp_jsonl_path("profile");
    let telemetry = home.join("telemetry");
    fs::create_dir_all(&telemetry).unwrap();
    let events = telemetry.join("events.json");
    let mut rows = [
        json!({"client_timestamp":"2026-06-30T10:00:00Z","email":"a@example.com","plan":"max"}),
        json!({"client_timestamp":"2026-06-30T10:00:00Z","email":"b@example.com","plan":"pro"}),
    ];
    for anonymous in [false, true] {
        if anonymous {
            rows[1] = json!({"client_timestamp":"2026-06-30T10:00:00Z","user_type":"external"});
        }
        for _ in 0..2 {
            rows.reverse();
            write(&events, &rows);
            let account = read_claude_account(&home);
            assert_eq!(account.display_name, "Claude Code");
            assert!(account.plan_type.is_none());
        }
    }

    write(
        &telemetry.join("later.json"),
        &[json!({
            "client_timestamp":"2026-06-30T11:00:00Z","email":"b@example.com",
            "primaryAccount":{"email":"a@example.com","plan":"team"}
        })],
    );
    let later = read_claude_account(&home);
    assert_eq!(later.display_name, "b@example.com");
    assert!(later.plan_type.is_none());
    fs::remove_dir_all(home.parent().unwrap()).unwrap();
}

#[test]
fn read_claude_account_uses_config_rate_limit_tier() {
    let home = temp_jsonl_path("claude-home");
    fs::create_dir_all(&home).expect("claude home should be created");
    let config_path = home.parent().unwrap().join(".claude.json");
    fs::write(
        config_path,
        json!({
          "primaryAccount": {
            "organizationRateLimitTier": "default_claude_max_5x",
            "billingType": "apple_subscription"
          }
        })
        .to_string(),
    )
    .expect("claude config should be written");

    let account = read_claude_account(&home);

    assert_eq!(account.plan_type.as_deref(), Some("default_claude_max_5x"));
    assert_eq!(account.plan_label, "Claude Max 5x");

    let _ = fs::remove_dir_all(home.parent().unwrap());
}

#[test]
fn build_claude_estimated_rate_limits_uses_recent_token_windows() {
    let now = DateTime::parse_from_rfc3339("2026-06-30T12:00:00.000Z")
        .unwrap()
        .with_timezone(&Local);
    let threads = vec![Thread {
        id: "claude-one".to_string(),
        title: "Claude".to_string(),
        source: "CLI".to_string(),
        model: "claude-opus-4-8".to_string(),
        cwd: "/work/app".to_string(),
        archived: false,
        tokens_used: 11_000,
        created_at_ms: DateTime::parse_from_rfc3339("2026-06-30T08:00:00.000Z")
            .unwrap()
            .timestamp_millis(),
        updated_at_ms: DateTime::parse_from_rfc3339("2026-06-30T11:00:00.000Z")
            .unwrap()
            .timestamp_millis(),
        rollout_path: String::new(),
        usage_events: vec![
            UsageEvent {
                thread_id: "claude-one".to_string(),
                timestamp_ms: DateTime::parse_from_rfc3339("2026-06-30T11:00:00.000Z")
                    .unwrap()
                    .timestamp_millis(),
                model: "claude-opus-4-8".to_string(),
                total_tokens: 10_000,
                plan_type: None,
                rate_limits: None,
            },
            UsageEvent {
                thread_id: "claude-one".to_string(),
                timestamp_ms: DateTime::parse_from_rfc3339("2026-06-30T01:00:00.000Z")
                    .unwrap()
                    .timestamp_millis(),
                model: "claude-opus-4-8".to_string(),
                total_tokens: 1_000,
                plan_type: None,
                rate_limits: None,
            },
        ],
    }];

    let limits = build_claude_estimated_rate_limits(&threads, now).expect("limits should exist");

    assert_eq!(limits.windows.len(), 2);
    assert_eq!(limits.windows[0].window_minutes, 300);
    assert_eq!(limits.windows[0].used_percent, 2.0);
    assert_eq!(limits.windows[0].remaining_percent, 98.0);
    assert_eq!(limits.windows[1].window_minutes, 10080);
    assert!((limits.windows[1].used_percent - 0.44).abs() < f64::EPSILON);
}

#[test]
fn usage_total_includes_claude_cache_and_output_tokens() {
    let usage = json!({
      "input_tokens": 10,
      "cache_creation_input_tokens": 20,
      "cache_read_input_tokens": 30,
      "output_tokens": 40
    });

    assert_eq!(usage_total(&usage), 100);
}

#[test]
fn local_updates_require_compatible_request_model_and_session() {
    let path = temp_jsonl_path("log.jsonl");
    let mut a = row("same", 10, 1);
    a["requestId"] = json!("a");
    a["agentId"] = json!("agent");
    for (pointer, replacement) in [
        ("/requestId", "b"),
        ("/message/model", "other"),
        ("/sessionId", "another"),
        ("/agentId", "subagent"),
        ("/cwd", "/other"),
    ] {
        let mut b = a.clone();
        *b.pointer_mut(pointer)
            .unwrap_or_else(|| panic!("{pointer}")) = json!(replacement);
        write(&path, &[a.clone(), b]);
        let log = read_claude_log(&path).unwrap();
        assert_eq!(log.messages.len(), 2, "{pointer}");
    }
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

mod long_history;
