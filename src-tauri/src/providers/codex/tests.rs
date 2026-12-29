use super::*;

fn rollout_thread(id: &str, file: &Path) -> Thread {
    Thread {
        id: id.into(),
        title: id.into(),
        source: "Codex".into(),
        model: format!("model-{id}"),
        cwd: String::new(),
        archived: false,
        tokens_used: 0,
        created_at_ms: 0,
        updated_at_ms: 0,
        rollout_path: file.to_string_lossy().into_owned(),
        usage_events: vec![],
    }
}

#[test]
fn codex_zstd_rollouts_match_plain_events_and_reject_truncated_frames() {
    let plain = crate::tests::temp_jsonl_path("rollout.jsonl");
    let dir = plain.parent().unwrap();
    let compressed = dir.join("rollout.jsonl.zst");
    let row = |n| {
        format!(
            "{}\n",
            json!({
                "timestamp":"2026-06-30T10:00:00Z","type":"event_msg",
                "payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":n}}}
            })
        )
    };
    let rows = [row(42), row(60)];
    fs::write(&plain, rows.concat()).unwrap();
    let mut frames = Vec::new();
    for line in rows {
        frames.extend(zstd::encode_all(line.as_bytes(), 1).unwrap());
    }
    fs::write(&compressed, &frames).unwrap();
    let tokens = |path: &Path| {
        read_codex_usage_events(path, &rollout_thread("a", path)).map(|events| {
            events
                .into_iter()
                .map(|e| e.total_tokens)
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(tokens(&plain).unwrap(), [42, 18]);
    assert_eq!(tokens(&compressed).unwrap(), tokens(&plain).unwrap());
    fs::write(&compressed, &frames[..frames.len() - 1]).unwrap();
    assert!(tokens(&compressed).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn stale_codex_rollouts_allow_cache_hits_but_read_errors_still_block_writes() {
    let file = crate::tests::temp_jsonl_path("available.jsonl");
    let dir = file.parent().unwrap();
    let missing = dir.join("removed.jsonl");
    fs::write(&file, "{}").unwrap();
    let cache = ScanCacheStore::default();
    let scan = |force| {
        let mut request = scan_request("codex", ROLLOUT_PARSER, &[dir.to_owned()], vec![], force);
        request.cache_path = dir.join("cache.json");
        let mut threads = [
            rollout_thread("a", &file),
            rollout_thread("b", &missing),
            rollout_thread("c", &missing),
        ];
        scan_codex_rollouts(&mut threads, &cache, request)
    };
    for force in [false, true] {
        let cold = scan(force);
        assert_eq!(cold.failed_files, 0);
        assert_eq!(cold.missing_files, 1);
        assert_eq!(cold.total_files, 1);
        assert!(cold.cache_write_succeeded && !cold.cache_write_skipped);
        assert_eq!(scan(false).cache_hits, 1);
    }
    fs::write(&missing, [0xff]).unwrap();
    let broken = scan(false);
    assert_eq!((broken.failed_files, broken.missing_files), (1, 0));
    assert!(broken.cache_write_skipped);
    fs::write(&missing, "{}").unwrap();
    let restored = scan(false);
    assert_eq!((restored.total_files, restored.missing_files), (2, 0));
    assert_eq!(scan(false).cache_hits, 2);
    fs::remove_file(&missing).unwrap();
    let removed = scan(false);
    assert_eq!((removed.missing_files, removed.deleted_files), (1, 1));
    assert_eq!(scan(false).cache_hits, 1);
    // A broken link and an unavailable parent are not confirmed stale rows.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("gone"), &missing).unwrap();
        assert_eq!(scan(false).failed_files, 1);
        fs::remove_file(&missing).unwrap();
    }
    let mut request = scan_request("codex", ROLLOUT_PARSER, &[dir.to_owned()], vec![], false);
    request.cache_path = dir.join("cache.json");
    let mut threads = [rollout_thread(
        "missing-parent",
        &dir.join("gone/log.jsonl"),
    )];
    let unavailable = scan_codex_rollouts(&mut threads, &cache, request);
    assert_eq!(
        (unavailable.failed_files, unavailable.missing_files),
        (1, 0)
    );
    assert!(unavailable.cache_write_skipped);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn codex_rollout_aliases_rebind_on_cold_and_hot_scans_without_merging_copies() {
    let path = crate::tests::temp_jsonl_path("rollout.jsonl");
    let dir = path.parent().unwrap();
    fs::create_dir(dir.join("nested")).unwrap();
    let alias = dir.join("nested").join("..").join("rollout.jsonl");
    let copy = dir.join("independent.jsonl");
    let row = json!({
        "timestamp":"2026-06-30T10:00:00Z","type":"event_msg",
        "payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":42}}}
    });
    fs::write(&path, row.to_string()).unwrap();
    fs::copy(&path, &copy).unwrap();
    let cache = ScanCacheStore::default();
    for hot in [false, true] {
        let mut threads = vec![
            rollout_thread("one", &path),
            rollout_thread("two", &alias),
            rollout_thread("three", &copy),
        ];
        if hot {
            threads.swap(0, 1);
            threads[1].id = "new-owner".into();
            threads[1].model = "new-model".into();
        }
        let mut request =
            scan_request("codex", ROLLOUT_PARSER, &[dir.to_path_buf()], vec![], false);
        request.cache_path = dir.join("cache.json");
        let diagnostics = scan_codex_rollouts(&mut threads, &cache, request);
        assert_eq!(diagnostics.total_files, 2);
        assert_eq!(diagnostics.parsed_files, if hot { 0 } else { 2 });
        assert_eq!(diagnostics.cache_hits, if hot { 2 } else { 0 });
        for owner in threads {
            assert_eq!(owner.usage_events.len(), 1);
            let event = &owner.usage_events[0];
            assert_eq!(event.thread_id, owner.id);
            assert_eq!(event.model, owner.model);
            assert_eq!(event.total_tokens, 42);
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn source_label_normalizes_known_sources() {
    assert_eq!(
        source_label(Some(r#"{"subagent":{"other":"guardian"}}"#)),
        "子任务"
    );
    assert_eq!(source_label(Some("vscode")), "VS Code");
    assert_eq!(source_label(Some("")), "Unknown");
    assert_eq!(source_label(None), "Unknown");
}

#[test]
fn sqlite_nonnegative_u64_handles_null_and_negative_values() {
    assert_eq!(sqlite_nonnegative_u64(None), 0);
    assert_eq!(sqlite_nonnegative_u64(Some(-1)), 0);
    assert_eq!(sqlite_nonnegative_u64(Some(42)), 42);
}

#[test]
fn normalize_rate_limits_keeps_only_available_periods() {
    let weekly_only = normalize_rate_limits(
        Some(&json!({
            "limit_id": "codex",
            "limit_name": "Codex",
            "plan_type": "prolite",
            "primary": {
                "used_percent": 52.0,
                "window_minutes": 10080,
                "resets_at": 1784509607
            },
            "secondary": null
        })),
        1784019200000,
    )
    .expect("weekly rate limit should be available");

    assert_eq!(weekly_only.limit_id.as_deref(), Some("codex"));
    assert_eq!(weekly_only.limit_name.as_deref(), Some("Codex"));
    assert_eq!(weekly_only.windows.len(), 1);
    assert_eq!(weekly_only.windows[0].label, "1 周");
    assert_eq!(weekly_only.windows[0].remaining_percent, 48.0);

    assert!(normalize_rate_limits(
        Some(&json!({
            "primary": { "used_percent": 12.0 },
            "secondary": null
        })),
        1784019200000,
    )
    .is_none());
}

#[test]
fn bind_codex_usage_events_keeps_threads_that_share_a_rollout() {
    let rollout_path = PathBuf::from("shared-rollout.jsonl");
    let thread = |id: &str, model: &str| Thread {
        id: id.to_string(),
        title: id.to_string(),
        source: "Codex".to_string(),
        model: model.to_string(),
        cwd: "/work/app".to_string(),
        archived: false,
        tokens_used: 10,
        created_at_ms: 1,
        updated_at_ms: 2,
        rollout_path: rollout_path.to_string_lossy().to_string(),
        usage_events: Vec::new(),
    };
    let mut threads = vec![thread("one", "gpt-one"), thread("two", "gpt-two")];
    let rollout_threads = HashMap::from([(rollout_path.clone(), vec![0, 1])]);
    let scanned_files = vec![ScannedFile {
        path: rollout_path,
        values: vec![UsageEvent {
            thread_id: "cached".to_string(),
            timestamp_ms: 3,
            model: "cached-model".to_string(),
            total_tokens: 10,
            plan_type: None,
            rate_limits: None,
        }],
    }];

    bind_codex_usage_events(scanned_files, &rollout_threads, &mut threads);
    let events = threads
        .into_iter()
        .flat_map(|thread| thread.usage_events)
        .collect::<Vec<_>>();

    assert_eq!(events.len(), 2);
    assert_eq!(events[0].thread_id, "one");
    assert_eq!(events[0].model, "gpt-one");
    assert_eq!(events[1].thread_id, "two");
    assert_eq!(events[1].model, "gpt-two");
}

#[test]
fn build_stats_from_threads_aggregates_codex_usage_events() {
    let now = DateTime::parse_from_rfc3339("2026-06-30T12:00:00.000Z")
        .unwrap()
        .with_timezone(&Local);
    let rate_limits = normalize_rate_limits(
        Some(&json!({
          "plan_type": "prolite",
          "primary": { "used_percent": 8, "window_minutes": 10080, "resets_at": 1783478400 },
          "secondary": null
        })),
        DateTime::parse_from_rfc3339("2026-06-30T11:00:00.000Z")
            .unwrap()
            .timestamp_millis(),
    );
    let threads = vec![
        Thread {
            id: "one".to_string(),
            title: "First".to_string(),
            source: source_label(Some("vscode")),
            model: "gpt-5.5".to_string(),
            cwd: "/work/app-one".to_string(),
            archived: false,
            tokens_used: 1200,
            created_at_ms: DateTime::parse_from_rfc3339("2026-06-29T10:00:00.000Z")
                .unwrap()
                .timestamp_millis(),
            updated_at_ms: DateTime::parse_from_rfc3339("2026-06-30T09:00:00.000Z")
                .unwrap()
                .timestamp_millis(),
            rollout_path: String::new(),
            usage_events: vec![UsageEvent {
                thread_id: "one".to_string(),
                timestamp_ms: DateTime::parse_from_rfc3339("2026-06-30T11:00:00.000Z")
                    .unwrap()
                    .timestamp_millis(),
                model: "gpt-5.5".to_string(),
                total_tokens: 1500,
                plan_type: Some("prolite".to_string()),
                rate_limits,
            }],
        },
        Thread {
            id: "two".to_string(),
            title: "Second".to_string(),
            source: source_label(Some(r#"{"subagent":{"other":"guardian"}}"#)),
            model: "codex-auto-review".to_string(),
            cwd: "/work/app-two".to_string(),
            archived: true,
            tokens_used: 300,
            created_at_ms: DateTime::parse_from_rfc3339("2026-06-20T10:00:00.000Z")
                .unwrap()
                .timestamp_millis(),
            updated_at_ms: DateTime::parse_from_rfc3339("2026-06-21T09:00:00.000Z")
                .unwrap()
                .timestamp_millis(),
            rollout_path: String::new(),
            usage_events: vec![UsageEvent {
                thread_id: "two".to_string(),
                timestamp_ms: DateTime::parse_from_rfc3339("2026-06-20T11:00:00.000Z")
                    .unwrap()
                    .timestamp_millis(),
                model: "codex-auto-review".to_string(),
                total_tokens: 200,
                plan_type: None,
                rate_limits: None,
            }],
        },
    ];

    let stats = build_stats_from_threads(
        threads,
        now,
        30,
        crate::tests::test_account(),
        None,
        Some(CODEX_USD_PER_MILLION_TOKENS),
        true,
        json!({ "test": true }),
    );

    assert_eq!(stats.totals.threads, 2);
    assert_eq!(stats.totals.active_threads, 1);
    assert_eq!(stats.totals.archived_threads, 1);
    assert_eq!(stats.totals.total_tokens, 1700);
    assert_eq!(stats.featured.period_tokens, 1700);
    assert_eq!(stats.featured.period_cost, 0.0017);
    assert_eq!(stats.featured.latest_token_usage, 1500);
    assert!(stats.featured.cost_estimated_from_token_events);
    assert_eq!(stats.rate_limits.as_ref().unwrap().windows[0].label, "1 周");
    assert_eq!(
        stats.rate_limits.as_ref().unwrap().windows[0].remaining_percent,
        92.0
    );
    assert_eq!(stats.models[0].name, "gpt-5.5");
    assert!(stats
        .sources
        .iter()
        .any(|source| source.name == "VS Code" && source.value == 1));
    assert!(stats
        .sources
        .iter()
        .any(|source| source.name == "子任务" && source.value == 1));
    assert_eq!(stats.daily_series.len(), 30);
    assert_eq!(stats.daily_series[28].threads, 1);
    assert_eq!(stats.latest_threads[0].id, "one");
    assert_eq!(stats.latest_threads[0].tokens_used, 1500);
}

#[test]
fn thread_metadata_does_not_require_preview_or_millisecond_columns() {
    let file = crate::tests::temp_jsonl_path("state_5.sqlite");
    let db = Connection::open(&file).unwrap();
    db.execute_batch("CREATE TABLE threads(id,title,source,model,cwd,archived,tokens_used,rollout_path,created_at,updated_at);
                       INSERT INTO threads VALUES('a','sample','cli','model','/test',0,42,'a.jsonl',100,200);").unwrap();
    let thread = read_codex_threads(&file).unwrap().remove(0);
    assert_eq!(
        (
            thread.created_at_ms,
            thread.updated_at_ms,
            thread.tokens_used
        ),
        (100000, 200000, 42)
    );
    db.execute_batch(
        "ALTER TABLE threads ADD COLUMN created_at_ms;
                      ALTER TABLE threads ADD COLUMN updated_at_ms;
                      UPDATE threads SET created_at_ms=100125,updated_at_ms=200875;",
    )
    .unwrap();
    let thread = read_codex_threads(&file).unwrap().remove(0);
    assert_eq!(
        (thread.created_at_ms, thread.updated_at_ms),
        (100125, 200875)
    );
    drop(db);
    fs::remove_dir_all(file.parent().unwrap()).unwrap();
}
