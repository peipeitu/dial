use super::*;
use crate::providers;
use crate::tests::temp_jsonl_path;
use std::{fs::File, io::Write};

#[test]
fn chatgpt_sqlite_candidates_require_chatgpt_context() {
    assert!(!is_chatgpt_data_file(Path::new("/tmp/random/cache.db")));
    assert!(is_chatgpt_data_file(Path::new(
        "/tmp/com.openai.chat/workspace/conversations.db"
    )));
}

#[test]
fn read_chatgpt_json_export_uses_content_parts() {
    let file_path = temp_jsonl_path("conversations.json");
    let conversation = json!([
      {
        "id": "chatgpt-one",
        "title": "ChatGPT session",
        "create_time": 1782813600,
        "update_time": 1782817200,
        "mapping": {
          "user-message": {
            "message": {
              "author": { "role": "user" },
              "create_time": 1782813600,
              "content": { "content_type": "text", "parts": ["Please summarize this repo."] }
            }
          },
          "assistant-message": {
            "message": {
              "author": { "role": "assistant" },
              "create_time": 1782817200,
              "metadata": { "model_slug": "gpt-5.5" },
              "content": { "content_type": "text", "parts": ["Here is a concise summary."] }
            }
          }
        }
      }
    ]);
    let mut file = File::create(&file_path).expect("chatgpt export should be created");
    write!(file, "{conversation}").expect("chatgpt export should be written");

    let sessions = providers::messages::merge_chat_records(
        read_chatgpt_threads_from_path(&file_path).unwrap(),
    );

    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, "chatgpt-one");
    assert_eq!(sessions[0].title, "ChatGPT session");
    assert_eq!(sessions[0].source, "ChatGPT");
    assert!(sessions[0].tokens_used > 0);
    assert_eq!(sessions[0].usage_events.len(), 2);

    let _ = fs::remove_dir_all(file_path.parent().unwrap());
}

#[test]
fn read_chatgpt_data_file_uses_desktop_cache_metadata() {
    let file_path = temp_jsonl_path("conversation.data");
    let conversations_dir = file_path
        .parent()
        .unwrap()
        .join("conversations-v3-user")
        .join("chatgpt-cache-one.data");
    fs::create_dir_all(conversations_dir.parent().unwrap())
        .expect("conversation cache dir should be created");
    let mut file = File::create(&conversations_dir).expect("chatgpt data file should exist");
    file.write_all(&[42_u8; 128])
        .expect("chatgpt data should be written");

    let session =
        read_chatgpt_data_file(&conversations_dir).expect("chatgpt data session should parse");

    assert_eq!(session.id, "chatgpt-cache-one");
    assert_eq!(session.source, "ChatGPT Desktop");
    assert_eq!(session.model, "ChatGPT");
    assert_eq!(session.tokens_used, 32);
    assert_eq!(session.usage_events.len(), 1);
    assert!(is_chatgpt_data_file(&conversations_dir));

    let _ = fs::remove_dir_all(file_path.parent().unwrap());
}

#[test]
fn read_chatgpt_account_uses_user_scoped_directory() {
    let root = temp_jsonl_path("root");
    fs::create_dir_all(root.join("workspace-data").join("user-local123__workspace"))
        .expect("chatgpt user-scoped directory should be created");

    let account = read_chatgpt_account(std::slice::from_ref(&root));

    assert_eq!(account.display_name, "ChatGPT user local123");
    assert_eq!(account.initials, "CG");
    assert_eq!(account.plan_label, "ChatGPT");

    let _ = fs::remove_dir_all(root.parent().unwrap());
}

#[test]
fn build_chatgpt_activity_summary_counts_recent_activity() {
    let now = DateTime::parse_from_rfc3339("2026-06-30T12:00:00.000Z")
        .unwrap()
        .with_timezone(&Local);
    let recent_ms = DateTime::parse_from_rfc3339("2026-06-30T11:00:00.000Z")
        .unwrap()
        .timestamp_millis();
    let older_ms = DateTime::parse_from_rfc3339("2026-06-29T11:00:00.000Z")
        .unwrap()
        .timestamp_millis();
    let threads = vec![
        Thread {
            id: "chatgpt-one".to_string(),
            title: "Recent".to_string(),
            source: "ChatGPT Desktop".to_string(),
            model: "ChatGPT".to_string(),
            cwd: String::new(),
            archived: false,
            tokens_used: 32,
            created_at_ms: recent_ms,
            updated_at_ms: recent_ms,
            rollout_path: String::new(),
            usage_events: vec![UsageEvent {
                thread_id: "chatgpt-one".to_string(),
                timestamp_ms: recent_ms,
                model: "ChatGPT".to_string(),
                total_tokens: 32,
                plan_type: None,
                rate_limits: None,
            }],
        },
        Thread {
            id: "chatgpt-two".to_string(),
            title: "Older".to_string(),
            source: "ChatGPT Desktop".to_string(),
            model: "ChatGPT".to_string(),
            cwd: String::new(),
            archived: false,
            tokens_used: 12,
            created_at_ms: older_ms,
            updated_at_ms: older_ms,
            rollout_path: String::new(),
            usage_events: vec![UsageEvent {
                thread_id: "chatgpt-two".to_string(),
                timestamp_ms: older_ms,
                model: "ChatGPT".to_string(),
                total_tokens: 12,
                plan_type: None,
                rate_limits: None,
            }],
        },
    ];

    let activity = build_chatgpt_activity_summary(&threads, now).expect("activity should exist");

    assert_eq!(activity.windows.len(), 2);
    assert_eq!(activity.windows[0].window_minutes, 180);
    assert_eq!(activity.windows[0].count, 1);
    assert_eq!(activity.windows[1].window_minutes, 10080);
    assert_eq!(activity.windows[1].count, 2);
}

#[test]
fn separate_profiles_and_similarly_named_user_folders_are_not_one_account() {
    let path = temp_jsonl_path("profile.json");
    let dir = path.parent().unwrap();
    fs::write(&path, r#"{"email":"a@example.test"}"#).unwrap();
    fs::write(
        dir.join("user.json"),
        r#"{"email":"b@example.test","plan":"pro"}"#,
    )
    .unwrap();
    let account = read_chatgpt_account(&[dir.into()]);
    assert_eq!(account.display_name, "ChatGPT");
    assert!(account.plan_type.is_none());
    let root = dir.join("storage");
    for id in ["abcdefgh1", "abcdefgh2"] {
        fs::create_dir_all(root.join(format!("user-{id}__workspace"))).unwrap();
    }
    let account = read_chatgpt_account(&[root]);
    assert_eq!(account.display_name, "ChatGPT");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn account_reader_ignores_session_participants_and_unassociated_plans() {
    let path = temp_jsonl_path("user-session.json");
    let dir = path.parent().unwrap();
    fs::write(
        &path,
        r#"{"messages":[{"name":"participant","plan":"pro"}]}"#,
    )
    .unwrap();
    let account = read_chatgpt_account(&[dir.into()]);
    assert_eq!(account.display_name, "ChatGPT");
    assert!(account.plan_type.is_none());
    fs::write(dir.join("user.json"), r#"{"email":"a@example.test"}"#).unwrap();
    fs::write(dir.join("settings.json"), r#"{"plan":"pro"}"#).unwrap();
    let account = read_chatgpt_account(&[dir.into()]);
    assert_eq!(account.display_name, "a@example.test");
    assert!(account.plan_type.is_none());
    fs::remove_dir_all(dir).unwrap();
}
