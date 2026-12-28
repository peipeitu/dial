use super::*;
use crate::tests::temp_jsonl_path;
use rusqlite::Connection;
use std::{fs::File, io::Write};

#[test]
fn read_cursor_account_uses_state_identity() {
    let db_path = temp_jsonl_path("state.vscdb");
    let storage = db_path.parent().unwrap().to_path_buf();
    let connection = Connection::open(&db_path).expect("state db should be created");
    connection
        .execute(
            "create table ItemTable (key text primary key, value text)",
            [],
        )
        .expect("item table should be created");
    connection
        .execute(
            "insert into ItemTable (key, value) values (?1, ?2)",
            rusqlite::params![
                "cursor.account",
                r#"{"email":"cursor@example.com","membershipType":"pro"}"#
            ],
        )
        .expect("cursor account row should be inserted");

    let account = read_cursor_account(std::slice::from_ref(&storage));

    assert_eq!(account.display_name, "cursor@example.com");
    assert_eq!(account.initials, "C");
    assert_eq!(account.plan_type.as_deref(), Some("pro"));
    assert_eq!(account.plan_label, "Cursor Pro");

    let _ = fs::remove_dir_all(storage);
}

#[test]
fn cursor_scan_roots_include_workspace_sibling_for_configured_global_storage() {
    let user_root = temp_jsonl_path("User");
    let global_storage = user_root.join("globalStorage");
    let workspace_storage = user_root.join("workspaceStorage");

    let roots = cursor_scan_roots_for_home(&global_storage);

    assert!(roots.contains(&global_storage));
    assert!(roots.contains(&workspace_storage));

    let _ = fs::remove_dir_all(user_root.parent().unwrap());
}

#[test]
fn read_cursor_account_uses_plain_state_identity() {
    let db_path = temp_jsonl_path("state.vscdb");
    let storage = db_path.parent().unwrap().to_path_buf();
    let connection = Connection::open(&db_path).expect("state db should be created");
    connection
        .execute(
            "create table ItemTable (key text primary key, value text)",
            [],
        )
        .expect("item table should be created");
    connection
        .execute(
            "insert into ItemTable (key, value) values (?1, ?2)",
            rusqlite::params!["cursorAuth/cachedEmail", "cursor-user@example.com"],
        )
        .expect("cursor email row should be inserted");
    connection
        .execute(
            "insert into ItemTable (key, value) values (?1, ?2)",
            rusqlite::params!["cursorMembershipType", "pro"],
        )
        .expect("cursor plan row should be inserted");

    let account = read_cursor_account(std::slice::from_ref(&storage));

    assert_eq!(account.display_name, "cursor-user@example.com");
    assert_eq!(account.initials, "C");
    assert_eq!(account.plan_type.as_deref(), Some("pro"));
    assert_eq!(account.plan_label, "Cursor Pro");

    let _ = fs::remove_dir_all(storage);
}

#[test]
fn read_cursor_sqlite_threads_parses_nested_json_string_values() {
    let db_path = temp_jsonl_path("state.vscdb");
    let storage = db_path.parent().unwrap().to_path_buf();
    let connection = Connection::open(&db_path).expect("state db should be created");
    connection
        .execute(
            "create table ItemTable (key text primary key, value text)",
            [],
        )
        .expect("item table should be created");
    let chat_value = json!({
      "conversationId": "cursor-state-one",
      "title": "Cursor state chat",
      "workspacePath": "/work/cursor-state",
      "messages": [
        {
          "role": "assistant",
          "timestamp": "2026-06-30T10:00:00.000Z",
          "text": "Cursor response from state storage."
        }
      ]
    });
    connection
        .execute(
            "insert into ItemTable (key, value) values (?1, ?2)",
            rusqlite::params![
                "workbench.panel.aichat.view.aichat.chatdata",
                serde_json::to_string(&serde_json::to_string(&chat_value).unwrap()).unwrap()
            ],
        )
        .expect("cursor chat row should be inserted");

    let threads = read_cursor_sqlite_threads(&db_path);

    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].id, "cursor-state-one");
    assert_eq!(threads[0].title, "Cursor state chat");
    assert_eq!(threads[0].tokens_used, 8);

    let _ = fs::remove_dir_all(storage);
}

#[test]
fn sqlite_parser_surfaces_database_errors_for_cache_retry() {
    let db_path = temp_jsonl_path("state.vscdb");
    fs::write(&db_path, "not a sqlite database").expect("invalid database should be created");

    let result = try_read_cursor_sqlite_threads(&db_path);

    assert!(result.is_err());
    let _ = fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn read_cursor_sqlite_threads_uses_composer_headers() {
    let db_path = temp_jsonl_path("state.vscdb");
    let storage = db_path.parent().unwrap().to_path_buf();
    let connection = Connection::open(&db_path).expect("state db should be created");
    connection
        .execute(
            "create table ItemTable (key text primary key, value text)",
            [],
        )
        .expect("item table should be created");
    let headers = json!({
      "allComposers": [
        {
          "type": "head",
          "composerId": "cursor-header-one",
          "name": "Project in-depth review",
          "createdAt": 1783043837156_i64,
          "lastUpdatedAt": 1783043837320_i64,
          "contextUsagePercent": 36.5,
          "unifiedMode": "agent",
          "workspaceIdentifier": {
            "uri": {
              "fsPath": "/Users/example/project",
              "path": "/Users/example/project"
            }
          }
        },
        {
          "type": "head",
          "composerId": "empty-state-draft",
          "isDraft": true,
          "createdAt": 1783043462141_i64
        }
      ]
    });
    connection
        .execute(
            "insert into ItemTable (key, value) values (?1, ?2)",
            rusqlite::params!["composer.composerHeaders", headers.to_string()],
        )
        .expect("cursor composer headers row should be inserted");

    let threads = read_cursor_sqlite_threads(&db_path);

    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].id, "cursor-header-one");
    assert_eq!(threads[0].title, "Project in-depth review");
    assert_eq!(threads[0].source, "Cursor Composer");
    assert_eq!(threads[0].model, "Cursor agent");
    assert_eq!(threads[0].cwd, "/Users/example/project");
    assert_eq!(threads[0].tokens_used, 3650);
    assert_eq!(threads[0].usage_events.len(), 1);

    let _ = fs::remove_dir_all(storage);
}

#[test]
fn read_cursor_threads_from_path_uses_cursor_labels() {
    let file_path = temp_jsonl_path("cursor-composer.jsonl");
    let rows = [
        json!({
          "conversationId": "cursor-one",
          "title": "Cursor composer",
          "workspacePath": "/work/cursor-app"
        }),
        json!({
          "role": "assistant",
          "timestamp": "2026-06-30T10:00:00.000Z",
          "content": "Cursor generated this response.",
          "usage": {
            "inputTokens": 12,
            "outputTokens": 8
          }
        }),
    ];
    let mut file = File::create(&file_path).expect("test jsonl should be created");
    for row in rows {
        writeln!(file, "{row}").expect("test jsonl row should be written");
    }

    let session = read_cursor_threads_from_path(&file_path)
        .unwrap()
        .pop()
        .expect("cursor session should parse")
        .thread;

    assert_eq!(session.id, "cursor-one");
    assert_eq!(session.title, "Cursor composer");
    assert_eq!(session.source, "Cursor");
    assert_eq!(session.model, "Cursor");
    assert_eq!(session.cwd, "/work/cursor-app");
    assert_eq!(session.tokens_used, 20);
    assert_eq!(session.usage_events.len(), 1);

    let _ = fs::remove_dir_all(file_path.parent().unwrap());
}

#[test]
fn cursor_does_not_borrow_a_plan_from_another_profile_or_echo_structured_state() {
    let db = temp_jsonl_path("state.vscdb");
    let dir = db.parent().unwrap();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(r#"CREATE TABLE ItemTable (key TEXT, value TEXT);
        INSERT INTO ItemTable VALUES ('cursorAuth/cachedEmail','{"email":"a@example.test","extra":"private"}');"#).unwrap();
    drop(conn);
    let account = read_cursor_account(&[dir.into()]);
    assert_eq!(account.display_name, "a@example.test");
    fs::write(
        dir.join("storage.json"),
        r#"{"email":"b@example.test","plan":"pro"}"#,
    )
    .unwrap();
    let mixed = read_cursor_account(&[dir.into()]);
    assert_eq!(mixed.display_name, "Cursor");
    assert!(mixed.plan_type.is_none());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cached_labels_never_render_broken_or_nested_json() {
    for value in [r#"{"email":"a""#, r#""[1,2]""#, r#"{"extra":"test"}"#] {
        assert!(plain_display_value(value).is_none());
    }
}
