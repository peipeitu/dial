//! Write-side experiment only. No setting, timer or production caller.
//! Restrict the rule to the exact login and model non-destructive outcomes.
use super::*;
use crate::codex_account_usage::{resolve_snapshot, Snapshot};

struct Filter<'a> {
    login: &'a str,
    window: Action,
    day: NaiveDate,
    ticket: Ticket,
}

impl Filter<'_> {
    fn publish(
        &self,
        path: &Path,
        current: impl Fn() -> (&'static str, NaiveDate),
        response: Result<Snapshot, String>,
    ) -> Result<bool, String> {
        let _lock = lock_file(path).map_err(|_| CHANGED)?;
        self.ticket.check(path)?;
        let validate = || {
            if current() == (self.login, self.day) {
                Ok(())
            } else {
                Err(CHANGED.into())
            }
        };
        validate()?;
        let home = Path::new(stored_home(self.login).ok_or(UNAVAILABLE)?);
        let (mut state, mut history) = store::read(path).map_err(|_| INVALID)?;
        if state.access(home, Some(self.login)).collection != Collection::Normal {
            return Ok(false);
        }
        let (Some(live), false, None) =
            resolve_snapshot(&mut history.codex_accounts, Some(self.login), response)
        else {
            return Ok(false);
        };
        if !export::valid(&live)
            || live
                .daily_tokens
                .keys()
                .next_back()
                .is_some_and(|day| day > &self.day.to_string())
        {
            return Err(UNAVAILABLE.into());
        }
        let cutoff = self.window.cutoff(self.day)?.ok_or(UNAVAILABLE)?;
        let saved = history
            .codex_accounts
            .get_mut(self.login)
            .ok_or(UNAVAILABLE)?;
        saved.daily_tokens.retain(|day, _| day >= &cutoff);
        if saved.daily_tokens.is_empty() {
            // A separate product decision is needed to expire the last snapshot.
            return Ok(false);
        }
        commit(
            path,
            &self.ticket,
            &mut state,
            None,
            Some(&history),
            validate,
        )?;
        Ok(true)
    }
}

#[test]
fn repeated_service_corrections_filter_only_the_active_record_and_never_rewrite_the_original() {
    let path = sample();
    switch(&path, "v2");
    let frozen = fs::read(&path).unwrap();
    let mut expected = store::read(&path).unwrap().1;
    let mut live = expected.codex_accounts[KEY].clone();
    let today = Utc::now().date_naive();
    let key_day = (today - Days::new(1)).to_string();
    for window in [Action::Keep365, Action::Keep90, Action::Keep30] {
        let filter = Filter {
            login: KEY,
            window,
            day: today,
            ticket: Ticket::new(&path),
        };
        live.daily_tokens.insert(key_day.clone(), 0);
        live.daily_tokens
            .remove(&(today - Days::new(2)).to_string());
        live.lifetime_tokens = Some(12);
        assert!(filter
            .publish(&path, || (KEY, today), Ok(live.clone()))
            .unwrap());
        let mut filtered = live.clone();
        let cutoff = window.cutoff(today).unwrap().unwrap();
        filtered.daily_tokens.retain(|d, _| d >= &cutoff);
        expected.codex_accounts.insert(KEY.into(), filtered);
        assert_eq!(store::read(&path).unwrap().1, expected);
        assert_eq!(fs::read(&path).unwrap(), frozen);
        assert!(
            !store::preview(&path, Path::new("."))
                .unwrap()
                .1
                .can_rollback
        );
        assert!(filter
            .publish(&path, || (KEY, today), Ok(live.clone()))
            .is_err());
    }
    clean(&path);
}

#[test]
fn no_write_on_missing_stale_expired_future_or_restricted_service_data() {
    let path = sample();
    let live = store::read(&path).unwrap().1.codex_accounts[KEY].clone();
    let today = Utc::now().date_naive();
    let filter = Filter {
        login: KEY,
        window: Action::Keep30,
        day: today,
        ticket: Ticket::new(&path),
    };
    for response in [
        Err("offline".into()),
        Ok(Snapshot {
            fetched_at: "2001-01-01T00:00:00Z".into(),
            ..live.clone()
        }),
        Ok(Snapshot {
            daily_tokens: [((today - Days::new(30)).to_string(), 2)].into(),
            ..live.clone()
        }),
    ] {
        assert!(!filter.publish(&path, || (KEY, today), response).unwrap());
    }
    let mut future = live.clone();
    future
        .daily_tokens
        .insert((today + Days::new(1)).to_string(), 10);
    assert!(filter.publish(&path, || (KEY, today), Ok(future)).is_err());
    assert!(filter
        .publish(&path, || (PEER, today), Ok(live.clone()))
        .is_err());
    filter.ticket.check(&path).unwrap();
    for mode in [Action::LiveOnly, Action::Pause] {
        let change = request(&path, mode);
        change
            .apply(&info(&change).revision, None, || Ok(()))
            .unwrap();
        let restricted = Filter {
            ticket: Ticket::new(&path),
            ..filter
        };
        assert!(!restricted
            .publish(&path, || (KEY, today), Ok(live.clone()))
            .unwrap());
        restricted.ticket.check(&path).unwrap();
    }
    clean(&path);
}

#[test]
fn rollover_or_login_change_after_staging_preserves_all_snapshot_bytes() {
    for switch_login in [false, true] {
        let path = sample();
        let today = Utc::now().date_naive();
        let before = fs::read(&path).unwrap();
        let live = store::read(&path).unwrap().1.codex_accounts[KEY].clone();
        let filter = Filter {
            login: KEY,
            window: Action::Keep30,
            day: today,
            ticket: Ticket::new(&path),
        };
        let current = || {
            if !store::state_path(&path).exists() {
                (KEY, today)
            } else if switch_login {
                (PEER, today)
            } else {
                (KEY, today + Days::new(1))
            }
        };
        assert_eq!(
            filter.publish(&path, current, Ok(live)).unwrap_err(),
            CHANGED
        );
        assert!(store::state_path(&path).exists());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(store::read(&path).is_ok());
        clean(&path);
    }
}
