use super::*;
use crate::providers::storage::scan_candidate_files;
use crate::tests::temp_jsonl_path;
use rusqlite::Connection;
use std::{
    fs::{self, File},
    io::Write,
};

#[test]
fn scan_candidate_files_limits_visited_files_before_matching() {
    let root = temp_jsonl_path("scan-root");
    fs::create_dir_all(&root).expect("scan root should be created");
    fs::write(root.join("notes.txt"), "not a data file").expect("non-candidate should exist");
    fs::write(root.join("copilot-chat.jsonl"), "{}").expect("candidate should exist");

    let files = scan_candidate_files(&root, is_copilot_data_file)
        .expect("fixture enumeration should be complete");

    assert_eq!(files.len(), 1);
    assert_eq!(
        files[0].file_name().and_then(|name| name.to_str()),
        Some("copilot-chat.jsonl")
    );

    let _ = fs::remove_dir_all(root.parent().unwrap());
}

#[test]
fn read_copilot_threads_from_path_uses_usage_and_text_estimates() {
    let file_path = temp_jsonl_path("copilot-chat.jsonl");
    let rows = [
        json!({
          "sessionId": "copilot-one",
          "title": "Copilot session",
          "workspaceFolder": "/work/copilot-app"
        }),
        json!({
          "role": "assistant",
          "timestamp": "2026-06-30T10:00:00.000Z",
          "model": "gpt-4.1",
          "content": "Here is the answer.",
          "usage": {
            "prompt_tokens": 10,
            "completion_tokens": 5
          }
        }),
        json!({
          "role": "user",
          "timestamp": "2026-06-30T10:00:05.000Z",
          "content": "hello world"
        }),
    ];
    let mut file = File::create(&file_path).expect("test jsonl should be created");
    for row in rows {
        writeln!(file, "{row}").expect("test jsonl row should be written");
    }

    let session = read_copilot_threads_from_path(&file_path)
        .unwrap()
        .pop()
        .expect("copilot session should parse")
        .thread;

    assert_eq!(session.id, "copilot-one");
    assert_eq!(session.title, "Copilot session");
    assert_eq!(session.source, "VS Code");
    assert_eq!(session.model, "gpt-4.1");
    assert_eq!(session.cwd, "/work/copilot-app");
    assert_eq!(session.tokens_used, 18);
    assert_eq!(session.usage_events.len(), 2);

    let _ = fs::remove_dir_all(file_path.parent().unwrap());
}

#[test]
fn read_github_copilot_account_uses_vscode_state() {
    let db_path = temp_jsonl_path("state.vscdb");
    let global_storage = db_path.parent().unwrap().to_path_buf();
    let copilot_storage = global_storage.join("github.copilot-chat");
    fs::create_dir_all(&copilot_storage).expect("copilot storage should be created");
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
                "github-octocat",
                r#"[{"id":"vscode.github","allowed":true}]"#
            ],
        )
        .expect("github account row should be inserted");
    connection
        .execute(
            "insert into ItemTable (key, value) values (?1, ?2)",
            rusqlite::params![
                "GitHub.copilot-chat",
                r#"{"exp.github.copilot.sku":"free_limited_copilot"}"#
            ],
        )
        .expect("copilot sku row should be inserted");

    let account = read_github_copilot_account(&[copilot_storage]);

    assert_eq!(account.display_name, "octocat");
    assert_eq!(account.initials, "O");
    assert_eq!(account.plan_type.as_deref(), Some("free_limited_copilot"));
    assert_eq!(account.plan_label, "GitHub Copilot Free Limited");

    let _ = fs::remove_dir_all(global_storage);
}

#[test]
fn unrelated_editor_state_does_not_supply_a_copilot_account_or_plan() {
    let file = temp_jsonl_path("state.vscdb");
    let db = Connection::open(&file).unwrap();
    db.execute_batch("CREATE TABLE ItemTable (key TEXT, value TEXT)")
        .unwrap();
    for key in [
        "cursor.account",
        "some.extension",
        "github-secret",
        "github-token",
    ] {
        let value = json!({"plan":"unrelated","accountId":"foreign"});
        db.execute(
            "INSERT INTO ItemTable VALUES (?1,?2)",
            [key, &value.to_string()],
        )
        .unwrap();
    }
    drop(db);
    let account = read_github_copilot_account(std::slice::from_ref(&file));
    assert_eq!(account.display_name, "GitHub Copilot");
    assert_eq!(account.plan_type, None);
    fs::remove_dir_all(file.parent().unwrap()).unwrap();
}

#[test]
fn multiple_github_logins_do_not_inherit_a_shared_sku() {
    let db = temp_jsonl_path("state.vscdb");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE ItemTable (key TEXT, value TEXT);
        INSERT INTO ItemTable VALUES ('github-first','[]'),('github-second','[]'),
        ('exp.github.copilot.sku','pro');",
    )
    .unwrap();
    drop(conn);
    let account = read_github_copilot_account(std::slice::from_ref(&db));
    assert_eq!(account.display_name, "GitHub Copilot");
    assert!(account.plan_type.is_none());
    fs::remove_dir_all(db.parent().unwrap()).unwrap();
}

#[test]
fn editor_identity_lookup_stays_inside_the_selected_profile() {
    let user = temp_jsonl_path("User");
    let workspace = user.join("workspaceStorage");
    let export = user.join("export");
    let global = user.join("globalStorage");
    for dir in [&workspace, &export, &global] {
        fs::create_dir_all(dir).unwrap();
    }
    for (db, name) in [
        (user.join("state.vscdb"), "unrelated"),
        (global.join("state.vscdb"), "inside"),
    ] {
        let conn = Connection::open(db).unwrap();
        conn.execute("CREATE TABLE ItemTable (key TEXT, value TEXT)", [])
            .unwrap();
        conn.execute(
            "INSERT INTO ItemTable VALUES (?1,'[]')",
            [format!("github-{name}")],
        )
        .unwrap();
    }
    assert_eq!(
        read_github_copilot_account(&[workspace]).display_name,
        "inside"
    );
    assert_eq!(
        read_github_copilot_account(&[export]).display_name,
        "GitHub Copilot"
    );
    fs::remove_dir_all(user.parent().unwrap()).unwrap();
}
