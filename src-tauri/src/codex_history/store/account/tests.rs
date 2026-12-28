use super::*;
use crate::{codex_history::store, tests::temp_jsonl_path};
use serde_json::{json, Value};
use std::{cell::Cell, fs, path::PathBuf};

const KEY: &str = ".::private-team::first";
const PEER: &str = ".::private-team::second";

fn sample() -> PathBuf {
    let path = temp_jsonl_path("usage-history.json");
    let today = Utc::now().date_naive();
    let daily = (0..1095)
        .map(|age| ((today - Days::new(age)).to_string(), json!(age)))
        .collect::<serde_json::Map<_, _>>();
    let snapshot =
        json!({"fetchedAt":"2026-03-01T00:00:00Z","lifetimeTokens":700000,"dailyTokens":daily});
    let private = json!({"createdDate":"2025-01-01","source":"private-source","model":"private-model","workspace":"private-dir","tokensUsed":30});
    let mut history = json!({"codex":{".":{"sessions":{"private-session":private},
        "rateLimitHistory":[{"id":"quota","label":"test","windowMinutes":300,"points":[{"timestamp":"time","usedPercent":42.0,"remainingPercent":58.0}]}]},
        "other":{"sessions":{"id":private}}},
        "codexAccounts":{(KEY):snapshot,(PEER):snapshot,"other::private-team::first":snapshot}});
    history["codexAccounts"][PEER]["lifetimeTokens"] = json!(812345);
    history["codexAccounts"]["other::private-team::first"]["dailyTokens"][today.to_string()] =
        json!(555);
    fs::write(&path, history.to_string()).unwrap();
    path
}

fn request(path: &Path, action: Action) -> Request<'_> {
    Request {
        path,
        home: Path::new("."),
        key: KEY,
        action,
    }
}
fn info(request: &Request<'_>) -> Impact {
    request.preview(Utc::now().date_naive()).unwrap()
}
fn switch(path: &Path, target: &str) {
    let home = Path::new(".");
    let revision = store::preview(path, home).unwrap().1.revision;
    store::switch(path, home, target, &revision, || Ok(())).unwrap();
}
fn clean(path: &Path) {
    fs::remove_dir_all(path.parent().unwrap()).unwrap()
}

#[test]
fn export_is_scoped_and_preview_is_read_only() {
    let path = sample();
    let original = fs::read(&path).unwrap();
    let preview = request(&path, Action::Export);
    let result = info(&preview);
    let json = serde_json::to_value(&result).unwrap();
    assert_eq!(json["days"], 1095);
    assert_eq!(json["otherSnapshots"], 2);
    assert_eq!(json["localSessions"], 1);
    assert_eq!(json["quotaSamples"], 1);
    assert_eq!(json["otherCopy"], "none");
    assert!(!json.to_string().contains("private"));
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    let output = path.parent().unwrap().join("output");
    fs::create_dir(&output).unwrap();
    preview
        .apply(&result.revision, Some(&output), || Ok(()))
        .unwrap();
    let file = fs::read_dir(output)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let content: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let source: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(content, source["codexAccounts"][KEY]);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(!store::state_path(&path).exists());
    clean(&path);
}

#[test]
fn thresholds_are_utc_calendar_days_with_gaps_and_an_inclusive_leap_day() {
    let day = NaiveDate::from_ymd_opt(2024, 3, 29).unwrap();
    assert_eq!(
        Action::Keep30.cutoff(day).unwrap().as_deref(),
        Some("2024-02-29")
    );
    let path = sample();
    let mut history = store::read(&path).unwrap().1;
    history.codex_accounts.get_mut(KEY).unwrap().daily_tokens = [
        ("2024-02-28".into(), 234),
        ("2024-02-29".into(), 0),
        ("2024-03-28".into(), 9),
    ]
    .into_iter()
    .collect();
    fs::write(&path, serde_json::to_vec(&history).unwrap()).unwrap();
    let plan = request(&path, Action::Keep30).preview(day).unwrap();
    assert_eq!((plan.affected_days, plan.remaining_days), (1, 2));
    clean(&path);
}

#[test]
fn three_year_trim_in_both_formats_keeps_lifetime_other_accounts_and_unassigned_history() {
    for (action, days) in [
        (Action::Keep365, 365),
        (Action::Keep90, 90),
        (Action::Keep30, 30),
    ] {
        let path = sample();
        let original = fs::read(&path).unwrap();
        let versioned = action != Action::Keep90;
        if versioned {
            switch(&path, "v2")
        }
        let before = store::read(&path).unwrap().1;
        let req = request(&path, action);
        let plan = info(&req);
        assert_eq!(
            (plan.affected_days, plan.remaining_days),
            (1095 - days, days)
        );
        assert_eq!(plan.blocks_rollback, versioned);
        req.apply(&plan.revision, None, || Ok(())).unwrap();
        let after = store::read(&path).unwrap().1;
        let mut expected = before.clone();
        expected
            .codex_accounts
            .get_mut(KEY)
            .unwrap()
            .daily_tokens
            .retain(|date, _| date >= plan.cutoff.as_ref().unwrap());
        assert_eq!(after, expected);
        let fresh = info(&req);
        assert_eq!(fresh.affected_days, 0);
        assert!(req.apply(&fresh.revision, None, || Ok(())).is_err());
        if versioned {
            assert_eq!(fs::read(&path).unwrap(), original);
            assert!(!store::preview(&path, req.home).unwrap().1.can_rollback);
            assert_eq!(fresh.other_copy, "contains");
        }
        clean(&path);
    }
}

#[test]
fn fully_expired_snapshot_requires_separate_delete_and_rejects_unknown_options() {
    let path = sample();
    let mut history = store::read(&path).unwrap().1;
    history.codex_accounts.get_mut(KEY).unwrap().daily_tokens =
        [("2000-01-01".into(), 1)].into_iter().collect();
    let original = serde_json::to_vec(&history).unwrap();
    fs::write(&path, &original).unwrap();
    let req = request(&path, Action::Keep365);
    let plan = info(&req);
    assert_eq!(plan.remaining_days, 0);
    assert!(req.apply(&plan.revision, None, || Ok(())).is_err());
    assert!(request(&path, Action::Delete)
        .apply(&plan.revision, None, || Ok(()))
        .is_err());
    for name in ["keep0", "keep31", "all", "purge"] {
        assert!(serde_json::from_value::<Action>(json!(name)).is_err());
    }
    assert_eq!(fs::read(&path).unwrap(), original);
    clean(&path);
}

#[test]
fn deleting_active_snapshot_preserves_frozen_or_inactive_copy_without_resurrection() {
    for versioned in [true, false] {
        let path = sample();
        switch(&path, "v2");
        if !versioned {
            switch(&path, "legacy")
        }
        let inactive = if versioned {
            path.clone()
        } else {
            store::data_path(&path)
        };
        let old = fs::read(&inactive).unwrap();
        let req = request(&path, Action::Delete);
        let plan = info(&req);
        assert_eq!(plan.other_copy, "contains");
        assert!(plan.protect_local);
        assert_eq!(plan.blocks_rollback, versioned);
        let mut expected = store::read(&path).unwrap().1;
        expected.codex_accounts.remove(KEY);
        req.apply(&plan.revision, None, || Ok(())).unwrap();
        let (state, actual) = store::read(&path).unwrap();
        assert_eq!(actual, expected);
        assert!(state.shared(req.home));
        assert_eq!(fs::read(&inactive).unwrap(), old);
        if versioned {
            let token = store::preview(&path, req.home).unwrap().1.revision;
            assert!(store::switch(&path, req.home, "legacy", &token, || Ok(())).is_err());
        } else {
            switch(&path, "v2");
            assert_eq!(store::read(&path).unwrap().1, expected);
        }
        clean(&path);
    }
}

#[test]
fn stale_scope_changed_utc_day_and_lock_contention_cannot_apply_a_preview() {
    let path = sample();
    let original = fs::read(&path).unwrap();
    let req = request(&path, Action::Keep30);
    let old = req.preview(Utc::now().date_naive() - Days::new(1)).unwrap();
    assert_eq!(
        req.apply(&old.revision, None, || Ok(())).unwrap_err(),
        CHANGED
    );
    let plan = info(&req);
    let peer = Request { key: PEER, ..req };
    assert_eq!(
        peer.apply(&plan.revision, None, || Ok(())).unwrap_err(),
        CHANGED
    );
    let other = Request {
        home: Path::new("elsewhere"),
        ..req
    };
    assert!(other.preview(Utc::now().date_naive()).is_err());
    let held = lock_file(&path).unwrap();
    assert!(req.apply(&plan.revision, None, || Ok(())).is_err());
    drop(held);
    assert_eq!(fs::read(&path).unwrap(), original);
    switch(&path, "v2");
    switch(&path, "legacy");
    assert_eq!(
        req.apply(&plan.revision, None, || Ok(())).unwrap_err(),
        CHANGED
    );
    clean(&path);
}

#[test]
fn interruption_after_reservation_keeps_original_and_protection_then_allows_retry() {
    let path = sample();
    let original = fs::read(&path).unwrap();
    let req = request(&path, Action::Delete);
    let plan = info(&req);
    let calls = Cell::new(0);
    let fail_after_reservation = || {
        calls.set(calls.get() + 1);
        if store::state_path(&path).exists() {
            Err(CHANGED.into())
        } else {
            Ok(())
        }
    };
    assert_eq!(
        req.apply(&plan.revision, None, fail_after_reservation)
            .unwrap_err(),
        CHANGED
    );
    assert!(calls.get() >= 3);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(store::read(&path).unwrap().0.shared(req.home));
    assert_eq!(
        req.apply(&plan.revision, None, || Ok(())).unwrap_err(),
        CHANGED
    );
    req.apply(&info(&req).revision, None, || Ok(())).unwrap();
    assert!(!store::read(&path)
        .unwrap()
        .1
        .codex_accounts
        .contains_key(KEY));
    clean(&path);
}

#[test]
fn unrecognized_secondary_copy_is_reported_and_left_alone() {
    let path = sample();
    switch(&path, "v2");
    switch(&path, "legacy");
    let inactive = store::data_path(&path);
    fs::write(&inactive, b"unknown").unwrap();
    let req = request(&path, Action::Delete);
    let plan = info(&req);
    assert_eq!(plan.other_copy, "unknown");
    req.apply(&plan.revision, None, || Ok(())).unwrap();
    assert_eq!(fs::read(inactive).unwrap(), b"unknown");
    clean(&path);
}

#[test]
fn reverse_union_or_timestamp_merge_would_restore_pruned_and_deleted_records() {
    let path = sample();
    let original = store::read(&path).unwrap().1;
    switch(&path, "v2");
    let trim = request(&path, Action::Keep30);
    trim.apply(&info(&trim).revision, None, || Ok(())).unwrap();
    let mut reverse = store::read(&path).unwrap().1;
    let trimmed = reverse.codex_accounts.get_mut(KEY).unwrap();
    assert_eq!(trimmed.fetched_at, original.codex_accounts[KEY].fetched_at);
    assert_eq!(trimmed.daily_tokens.len(), 30);
    trimmed
        .daily_tokens
        .extend(original.codex_accounts[KEY].daily_tokens.clone());
    assert_eq!(trimmed.daily_tokens.len(), 1095);
    let delete = request(&path, Action::Delete);
    delete
        .apply(&info(&delete).revision, None, || Ok(()))
        .unwrap();
    let mut reverse = store::read(&path).unwrap().1;
    assert!(!reverse.codex_accounts.contains_key(KEY));
    reverse.codex_accounts.extend(original.codex_accounts);
    assert!(reverse.codex_accounts.contains_key(KEY));
    assert!(!store::read(&path)
        .unwrap()
        .1
        .codex_accounts
        .contains_key(KEY));
    clean(&path);
}

#[test]
fn invalid_snapshot_and_wrong_export_identity_never_create_output() {
    let path = sample();
    let export = request(&path, Action::Export);
    let output = path.parent().unwrap().join("export");
    fs::create_dir(&output).unwrap();
    let plan = info(&export);
    let other = Request {
        key: PEER,
        ..export
    };
    assert_eq!(
        other
            .apply(&plan.revision, Some(&output), || Ok(()))
            .unwrap_err(),
        CHANGED
    );
    let calls = Cell::new(0);
    assert_eq!(
        export
            .apply(&plan.revision, Some(&output), || {
                calls.set(calls.get() + 1);
                if calls.get() > 1 {
                    return Err(CHANGED.into());
                }
                Ok(())
            })
            .unwrap_err(),
        CHANGED
    );
    let mut history = store::read(&path).unwrap().1;
    history.codex_accounts.get_mut(KEY).unwrap().fetched_at = "private".into();
    fs::write(&path, serde_json::to_vec(&history).unwrap()).unwrap();
    for action in [Action::Export, Action::Delete, Action::Keep30] {
        assert!(request(&path, action)
            .preview(Utc::now().date_naive())
            .is_err());
    }
    assert_eq!(fs::read_dir(output).unwrap().count(), 0);
    clean(&path);
}

#[test]
fn retention_simulation_must_filter_each_service_response_and_handle_all_expired() {
    let path = sample();
    let today = Utc::now().date_naive();
    let trim = request(&path, Action::Keep30);
    let original = store::read(&path).unwrap().1.codex_accounts[KEY].clone();
    trim.apply(&info(&trim).revision, None, || Ok(())).unwrap();
    let mut draft = store::read(&path).unwrap().1;
    let (fresh, cached, _) = crate::codex_account_usage::resolve_snapshot(
        &mut draft.codex_accounts,
        Some(KEY),
        Ok(original.clone()),
    );
    assert!(!cached);
    assert_eq!(fresh.unwrap().daily_tokens.len(), 1095);
    let mut next = draft.codex_accounts.remove(KEY).unwrap();
    for (elapsed, expected) in [(0, 30), (1, 29), (29, 1), (30, 0)] {
        let cutoff = Action::Keep30
            .cutoff(today + Days::new(elapsed))
            .unwrap()
            .unwrap();
        next.daily_tokens.retain(|day, _| day >= &cutoff);
        assert_eq!(next.daily_tokens.len(), expected);
        assert_eq!(next.lifetime_tokens, original.lifetime_tokens);
        assert_eq!(export::valid(&next), expected != 0);
    }
    // The simulation never publishes an empty snapshot or a rehydrated one.
    assert_eq!(store::read(&path).unwrap().1.account_days(Some(KEY)), 30);
    clean(&path);
}

#[test]
fn reverse_projection_preserves_active_deletions_but_legacy_alone_loses_policy_and_isolation() {
    let path = sample();
    switch(&path, "v2");
    let del = request(&path, Action::DeleteAndPause);
    let plan = info(&del);
    assert!(plan.will_isolate);
    del.apply(&plan.revision, None, || Ok(())).unwrap();
    let (state, active) = store::read(&path).unwrap();
    let projected = serde_json::to_vec(&active).unwrap();
    let legacy = serde_json::from_slice::<
        crate::codex_history::Object<crate::codex_history::UsageHistory>,
    >(&projected)
    .unwrap()
    .0;
    assert_eq!(active, legacy);
    assert!(!legacy.codex_accounts.contains_key(KEY));
    assert!(legacy.codex_accounts.contains_key(PEER));
    assert!(!legacy.has_other_login(del.home, Some(PEER)));
    let access = state.access(del.home, Some(PEER));
    assert!(access.permanent && access.hidden);
    assert_eq!(access.collection, Collection::Paused);
    assert!(!store::preview(&path, del.home).unwrap().1.can_rollback);
    clean(&path);
}

#[test]
fn rolling_retention_dry_run_preserves_corrections_and_limits_each_policy_to_one_identity() {
    let path = sample();
    let before = store::read(&path).unwrap().1;
    let today = Utc::now().date_naive();
    for (action, window) in [
        (Action::Keep30, 30),
        (Action::Keep90, 90),
        (Action::Keep365, 365),
    ] {
        let mut draft = before.clone();
        let mut response = before.codex_accounts[KEY].clone();
        let yesterday = (today - Days::new(1)).to_string();
        response.daily_tokens.insert(yesterday.clone(), 0);
        response
            .daily_tokens
            .remove(&(today - Days::new(2)).to_string());
        response.lifetime_tokens = None;
        let _ = crate::codex_account_usage::resolve_snapshot(
            &mut draft.codex_accounts,
            Some(KEY),
            Ok(response),
        );
        let selected = draft.codex_accounts.get_mut(KEY).unwrap();
        let cutoff = action.cutoff(today).unwrap().unwrap();
        selected.daily_tokens.retain(|date, _| date >= &cutoff);
        assert_eq!(selected.daily_tokens.len(), window - 1);
        assert_eq!(selected.daily_tokens[&yesterday], 0);
        assert_eq!(selected.lifetime_tokens, None);
        assert!(export::valid(selected));
        let retained = selected.clone();
        // The service may be offline when all dates have expired. A
        // non-destructive plan can flag this without inventing a zero total.
        let cutoff = action
            .cutoff(today + Days::new(window as u64))
            .unwrap()
            .unwrap();
        assert!(retained.daily_tokens.keys().all(|day| day < &cutoff));
        draft
            .codex_accounts
            .insert(KEY.into(), before.codex_accounts[KEY].clone());
        assert_eq!(draft, before);
    }
    assert_eq!(store::read(&path).unwrap().1, before);
    clean(&path);
}

#[test]
fn retention_compares_the_verified_active_snapshot_without_a_write_or_lock() {
    let path = sample();
    let today = NaiveDate::from_ymd_opt(2024, 3, 29).unwrap();
    let mut history = store::read(&path).unwrap().1;
    let selected = history.codex_accounts.get_mut(KEY).unwrap();
    selected.daily_tokens = [
        ("2024-02-28".into(), 30),
        ("2024-02-29".into(), 0),
        ("2024-03-28".into(), 9),
    ]
    .into_iter()
    .collect();
    selected.lifetime_tokens = None;
    let original = serde_json::to_vec(&history).unwrap();
    fs::write(&path, &original).unwrap();
    let action: Action = serde_json::from_str(r#""retention""#).unwrap();
    let mut req = request(&path, action);
    let result = req.preview(today).unwrap();
    assert!(result.revision.is_empty());
    assert!(!result.will_isolate && !result.blocks_rollback && !result.has_lifetime);
    assert_eq!(
        (result.days, result.affected_days, result.remaining_days),
        (3, 0, 3)
    );
    let plan = serde_json::to_value(&result).unwrap();
    assert!(!plan.to_string().contains("private"));
    assert_eq!(plan["retention"]["asOf"], "2024-03-29");
    assert_eq!(
        plan["retention"]["windows"][0],
        json!({
            "days":30,"cutoff":"2024-02-29","affectedDays":1,"remainingDays":2
        })
    );
    assert_eq!(plan["retention"]["windows"][1]["remainingDays"], 3);
    assert_eq!(
        req.apply("", None, || panic!("read only")),
        Err(UNAVAILABLE.into())
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);

    let expired = serde_json::to_value(req.preview(today + Days::new(365)).unwrap()).unwrap();
    assert!(expired["retention"]["windows"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["remainingDays"] == 0 && row["affectedDays"] == 3));
    assert!(req.preview(today - Days::new(2)).is_err());
    req.key = ".::private-team::unknown";
    assert!(req.preview(today).is_err());
    req.key = "other::private-team::first";
    assert!(req.preview(today).is_err());
    clean(&path);
}

#[test]
fn retention_keeps_the_inactive_copy_and_directory_policy_separate() {
    let path = sample();
    switch(&path, "v2");
    let trim = request(&path, Action::Keep90);
    trim.apply(&info(&trim).revision, None, || Ok(())).unwrap();
    for policy in [Action::Pause, Action::LiveOnly, Action::Resume] {
        let change = request(&path, policy);
        change
            .apply(&info(&change).revision, None, || Ok(()))
            .unwrap();
        let before = store::preview(&path, change.home).unwrap().1.revision;
        let action: Action = serde_json::from_str(r#""retention""#).unwrap();
        let result = info(&request(&path, action));
        assert!(result.has_lifetime && result.other_copy == "contains");
        assert!(Some(result.collection) == policy.collection());
        let plan = serde_json::to_value(&result).unwrap();
        assert_eq!(plan["retention"]["copyDays"], 1095);
        for (i, (days, keep)) in [(30, 30), (90, 90), (365, 90)].into_iter().enumerate() {
            let row = &plan["retention"]["windows"][i];
            assert_eq!(row["days"], days);
            assert_eq!(row["remainingDays"], keep);
            assert_eq!(row["affectedDays"], 90 - keep);
        }
        assert_eq!(
            store::preview(&path, change.home).unwrap().1.revision,
            before
        );
    }
    clean(&path);
}

mod filter;
