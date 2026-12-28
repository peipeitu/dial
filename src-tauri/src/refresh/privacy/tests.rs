use super::*;
use crate::{
    settings::default_settings,
    tests::{temp_jsonl_path, test_tray_display},
};
use std::fs;

#[test]
fn preview_never_follows_an_unconfirmed_settings_change_or_repairs_files() {
    let path = temp_jsonl_path("settings.json");
    let dir = path.parent().unwrap();
    let history = dir.join("usage-history.json");
    let mut expected = default_settings();
    expected.codex_home = dir.join("first").to_string_lossy().into();
    fs::write(&path, serde_json::to_vec(&expected).unwrap()).unwrap();
    assert!(read_preview(&path, &history, &expected, true).is_ok());
    let mut other = expected.clone();
    other.codex_home = dir.join("second").to_string_lossy().into();
    for content in [serde_json::to_vec(&other).unwrap(), b"{".to_vec()] {
        fs::write(&path, &content).unwrap();
        assert!(read_preview(&path, &history, &expected, true).is_err());
        assert_eq!(fs::read(&path).unwrap(), content);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn external_switch_discards_active_and_pending_requests_and_stale_tray() {
    let settings = default_settings();
    let mut state = RefreshState::new(settings.clone(), test_tray_display());
    let (send, mut old) = oneshot::channel();
    let job = state
        .enqueue(None, Mode::Dashboard, Some(send))
        .unwrap()
        .unwrap();
    let (send, mut pending) = oneshot::channel();
    state.enqueue(None, Mode::Rebuild, Some(send)).unwrap();
    state
        .diagnostics
        .insert("codex".into(), ScanDiagnostics::empty("codex", false));
    let change = state.reconcile(&settings, None, true);
    assert!(change.codex && !change.settings);
    assert!(job.cancelled.load(Ordering::Relaxed));
    assert!(state.diagnostics().is_empty());
    assert!(state.display.windows.is_empty() && state.display.remaining_percent.is_none());
    assert!(!state.display.is_refreshing);
    for waiter in [&mut old, &mut pending] {
        assert!(matches!(
            waiter.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
    }
    let (sender, _receiver) = oneshot::channel();
    assert!(state
        .enqueue(None, Mode::Dashboard, Some(sender))
        .unwrap()
        .is_none());
    let next = state
        .complete(job.provider, Err("old error".into()))
        .unwrap();
    assert!(!next.cancelled.load(Ordering::Relaxed));
    assert!(!state.display.refresh_failed);
}

#[test]
fn external_directory_change_is_applied_only_to_the_snapshot_that_was_checked() {
    let original = default_settings();
    let mut state = RefreshState::new(original.clone(), test_tray_display());
    let mut changed = original.clone();
    changed.codex_home = "other".into();
    let change = state.reconcile(&original, Some(changed.clone()), false);
    assert!(change.settings && change.active);
    assert!(state.display.remaining_percent.is_none());
    assert!(
        !state
            .reconcile(&original, Some(original.clone()), true)
            .codex
    );
    assert_eq!(state.settings, changed);
}

#[test]
fn preview_of_an_inactive_provider_expires_on_an_external_file_change() {
    let auth = temp_jsonl_path("auth.json");
    let home = auth.parent().unwrap();
    let history = home.join("usage-history.json");
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    settings.active_provider = "claude".into();
    let mut state = RefreshState::new(settings, test_tray_display());
    let before = PreviewStamp::read(home, &history);
    let today = chrono::Utc::now().date_naive();
    let mut token = "native-revision".to_string();
    let first = Preview::issue(before.clone(), &mut token);
    assert_ne!(token, "native-revision");
    state.preview = Some(first.clone());
    assert!(!state.expire_preview(&first, &before, today));
    fs::write(&auth, "{}").unwrap();
    let after = PreviewStamp::read(home, &history);
    assert!(state.expire_preview(&first, &after, today));
    let old_token = token;
    let mut token = "second".to_string();
    let second = Preview::issue(after.clone(), &mut token);
    state.preview = Some(second.clone());
    assert!(state.take_preview(&old_token).is_err());
    assert!(!state.expire_preview(&first, &after, today));
    fs::write(&history, "{}").unwrap();
    assert!(state.expire_preview(&second, &PreviewStamp::read(home, &history), today));
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn account_confirmation_is_single_use_and_expires_on_settings_round_trip() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let mut settings = default_settings();
    settings.codex_home = home.to_string_lossy().into();
    let mut state = RefreshState::new(settings.clone(), test_tray_display());
    let issue = |state: &mut RefreshState| {
        let mut id = "native-digest".to_owned();
        let mut preview = Preview::issue(PreviewStamp::read(home, &path), &mut id);
        preview.purpose = Purpose::Account(Action::Delete, 3);
        state.preview = Some(preview);
        id
    };
    let old = issue(&mut state);
    let id = issue(&mut state);
    assert_ne!(id, old);
    assert!(state.take_preview(&old).is_err());
    let preview = state.take_preview(&id).unwrap();
    assert!(matches!(
        preview.purpose,
        Purpose::Account(Action::Delete, 3)
    ));
    assert_eq!(preview.revision, "native-digest");
    assert!(state.take_preview(&id).is_err());
    let next = issue(&mut state);
    let mut changed = settings.clone();
    changed.codex_home = "other".into();
    state.configure(&changed);
    state.configure(&settings);
    assert!(state.take_preview(&next).is_err());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn retention_expires_at_utc_rollover_and_never_allows_confirmation() {
    let path = temp_jsonl_path("usage-history.json");
    let home = path.parent().unwrap();
    let stamp = PreviewStamp::read(home, &path);
    let mut state = RefreshState::new(default_settings(), test_tray_display());
    let day = chrono::NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
    let read_only = Preview::retention(stamp.clone(), day);
    state.preview = Some(read_only.clone());
    assert!(state.take_preview("").is_err());
    assert!(state.take_preview(&read_only.id).is_err());
    assert!(!state.expire_preview(&read_only, &stamp, day));
    assert!(state.expire_preview(&read_only, &stamp, day.succ_opt().unwrap()));
    assert!(state.preview.is_none());
    let fresh = Preview::retention(stamp.clone(), day);
    state.preview = Some(fresh.clone());
    assert!(!state.expire_preview(&read_only, &stamp, day.pred_opt().unwrap()));
    assert!(state.expire_preview(&fresh, &stamp, day.pred_opt().unwrap()));
    fs::remove_dir_all(home).unwrap();
}
