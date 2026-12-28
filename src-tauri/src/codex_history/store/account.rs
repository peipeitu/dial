//! Explicit operations on the current login, selected directory and verified history pair.
//! Never accept a history key, filesystem path or cleanup boundary from JS.
use super::{
    commit, copy, digest, inspect, lock_file, recovery, Collection, Inspection, Ticket, CHANGED,
    INVALID,
};
use crate::codex_history::{export, stored_home};
use chrono::{Days, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

pub(crate) const UNAVAILABLE: &str = "accountUnavailable";

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Action {
    Export,
    Retention,
    Keep30,
    Keep90,
    Keep365,
    Delete,
    DeleteAndPause,
    CleanCopy,
    Pause,
    LiveOnly,
    Resume,
    RestoreLocal,
}

impl Action {
    fn collection(self) -> Option<Collection> {
        match self {
            Self::Pause | Self::DeleteAndPause => Some(Collection::Paused),
            Self::LiveOnly => Some(Collection::LiveOnly),
            Self::Resume => Some(Collection::Normal),
            _ => None,
        }
    }

    fn deletes_active(self) -> bool {
        matches!(self, Self::Delete | Self::DeleteAndPause)
    }

    fn policy_only(self) -> bool {
        matches!(
            self,
            Self::Pause | Self::LiveOnly | Self::Resume | Self::RestoreLocal
        )
    }

    fn cutoff(self, today: NaiveDate) -> Result<Option<String>, String> {
        let days = match self {
            Self::Keep30 => 30,
            Self::Keep90 => 90,
            Self::Keep365 => 365,
            _ => return Ok(None),
        };
        cutoff(today, days).map(Some)
    }
}

// Calendar dates are inclusive. Gaps do not extend the retained interval.
fn cutoff(today: NaiveDate, days: u64) -> Result<String, String> {
    Ok(today
        .checked_sub_days(Days::new(days - 1))
        .ok_or(UNAVAILABLE)?
        .to_string())
}

fn older_days(series: &BTreeMap<String, u64>, cutoff: &str) -> usize {
    // Count from the recent end so each window scans at most its length
    // in valid non-future daily records, even after years of use.
    series.len()
        - series
            .keys()
            .rev()
            .take_while(|day| day.as_str() >= cutoff)
            .count()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Window {
    days: u64,
    cutoff: String,
    affected_days: usize,
    remaining_days: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Retention {
    as_of: String,
    windows: Vec<Window>,
    copy_days: Option<usize>,
}

impl Retention {
    fn compare(
        today: NaiveDate,
        series: &BTreeMap<String, u64>,
        copy_days: Option<usize>,
    ) -> Result<Self, String> {
        let as_of = today.to_string();
        // Dates later than the UTC reference day cannot be counted as retained.
        if series.keys().next_back().is_some_and(|last| last > &as_of) {
            return Err(UNAVAILABLE.into());
        }
        let mut windows = Vec::with_capacity(3);
        for days in [30, 90, 365] {
            let cutoff = cutoff(today, days)?;
            let affected_days = older_days(series, &cutoff);
            windows.push(Window {
                days,
                cutoff,
                affected_days,
                remaining_days: series.len() - affected_days,
            });
        }
        Ok(Self {
            as_of,
            windows,
            copy_days,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Impact {
    pub(crate) revision: String,
    mode: &'static str,
    first_date: String,
    last_date: String,
    days: usize,
    affected_days: usize,
    remaining_days: usize,
    cutoff: Option<String>,
    has_lifetime: bool,
    other_snapshots: usize,
    local_sessions: usize,
    quota_samples: usize,
    other_copy: &'static str,
    blocks_rollback: bool,
    protect_local: bool,
    collection: Collection,
    will_isolate: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    retention: Option<Retention>,
}

pub(crate) struct Request<'a> {
    pub path: &'a Path,
    pub home: &'a Path,
    pub key: &'a str,
    pub action: Action,
}

impl Request<'_> {
    fn impact(&self, view: &Inspection, today: NaiveDate) -> Result<Impact, String> {
        let home = self.home.to_str().ok_or(UNAVAILABLE)?;
        if stored_home(self.key) != Some(home) {
            return Err(UNAVAILABLE.into());
        }
        let access = view.state.access(self.home, Some(self.key));
        let active = view.history.codex_accounts.get(self.key);
        let copy = view.copy_history();
        let other_copy = match &copy {
            None if view.inactive.is_none() => "none",
            None => "unknown",
            Some(history) if history.codex_accounts.contains_key(self.key) => "contains",
            Some(_) => "absent",
        };
        let conflict = access.foreign
            || view.history.has_other_login(self.home, Some(self.key))
            || copy
                .as_ref()
                .is_some_and(|v| v.has_other_login(self.home, Some(self.key)));
        if access.alias
            || (self.action.policy_only() && self.action.collection() == Some(access.collection))
            || (self.action == Action::RestoreLocal
                && (!view.info.can_review_restore || conflict || other_copy == "unknown"))
        {
            return Err(UNAVAILABLE.into());
        }
        let snapshot = if self.action.policy_only() {
            None
        } else {
            let target = if self.action == Action::CleanCopy {
                // Never erase the only remaining selector without retained evidence.
                if active.is_none() && !view.info.shared && !view.state.bound(self.home) {
                    return Err(UNAVAILABLE.into());
                }
                copy.as_ref().and_then(|v| v.codex_accounts.get(self.key))
            } else {
                active
            };
            Some(target.filter(|s| export::valid(s)).ok_or(UNAVAILABLE)?)
        };
        let cutoff = self.action.cutoff(today)?;
        let series = snapshot.map(|s| &s.daily_tokens);
        let days = series.map_or(0, |s| s.len());
        let retention = if self.action == Action::Retention {
            let copy_days = copy
                .as_ref()
                .and_then(|history| history.codex_accounts.get(self.key))
                .filter(|s| export::valid(s))
                .map(|s| s.daily_tokens.len());
            Some(Retention::compare(
                today,
                series.ok_or(UNAVAILABLE)?,
                copy_days,
            )?)
        } else {
            None
        };
        let affected_days = match (series, cutoff.as_deref()) {
            _ if retention.is_some() => 0,
            (Some(s), Some(date)) => older_days(s, date),
            _ => days,
        };
        let remaining_days = if self.action == Action::Export {
            days
        } else {
            days - affected_days
        };
        let local = view.history.codex.get(home);
        let can_clean = self.action != Action::Export
            && affected_days > 0
            && (remaining_days > 0
                || self.action.deletes_active()
                || self.action == Action::CleanCopy);
        // Preview::issue replaces this binding with a local one-use ID before IPC.
        let revision = if retention.is_some() {
            String::new()
        } else {
            digest(
                &serde_json::to_vec(&(&view.info.revision, self.key, self.action, &cutoff))
                    .map_err(|_| INVALID)?,
            )
        };
        Ok(Impact {
            retention,
            revision,
            mode: view.info.mode,
            first_date: series
                .and_then(|s| s.keys().next())
                .cloned()
                .unwrap_or_default(),
            last_date: series
                .and_then(|s| s.keys().next_back())
                .cloned()
                .unwrap_or_default(),
            days,
            affected_days,
            remaining_days,
            cutoff,
            has_lifetime: snapshot.is_some_and(|s| s.lifetime_tokens.is_some()),
            other_snapshots: view.history.codex_accounts.len() - usize::from(active.is_some()),
            local_sessions: local.map_or(0, |v| v.sessions.len()),
            quota_samples: local.map_or(0, |v| {
                v.rate_limit_history.iter().map(|s| s.points.len()).sum()
            }),
            other_copy,
            blocks_rollback: can_clean && view.info.can_rollback,
            protect_local: self.action.deletes_active(),
            collection: access.collection,
            will_isolate: !matches!(self.action, Action::Export | Action::Retention)
                && (access.permanent
                    || conflict
                    || (self.action.deletes_active() && other_copy == "unknown")),
        })
    }

    pub(crate) fn preview(&self, today: NaiveDate) -> Result<Impact, String> {
        self.impact(&inspect(self.path, self.home).map_err(|_| INVALID)?, today)
    }

    pub(crate) fn apply(
        &self,
        revision: &str,
        output: Option<&Path>,
        validate: impl Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        if self.action == Action::Retention {
            return Err(UNAVAILABLE.into());
        }
        // Acquire only after the folder picker returns. Recompute the entire
        // plan under the same lock as migration and normal scan commits.
        let _lock = lock_file(self.path).map_err(|_| CHANGED)?;
        let ticket = Ticket::new(self.path);
        validate()?;
        let mut view = inspect(self.path, self.home).map_err(|_| INVALID)?;
        let impact = self.impact(&view, Utc::now().date_naive())?;
        if revision != impact.revision {
            return Err(CHANGED.into());
        }
        ticket.check(self.path)?;
        if self.action == Action::Export {
            return export::save(
                output.ok_or(UNAVAILABLE)?,
                &view.history.codex_accounts[self.key],
                || {
                    validate()?;
                    ticket.check(self.path)
                },
            );
        }
        if output.is_some() {
            return Err(UNAVAILABLE.into());
        }
        if impact.will_isolate {
            view.state.mark(self.home);
        }
        if self.action == Action::CleanCopy {
            return copy::clean(self.path, &ticket, view, self.key, validate);
        }
        if self.action.policy_only() || self.action.deletes_active() {
            let protect = self.action.deletes_active()
                || (self.action != Action::RestoreLocal
                    && view.state.access(self.home, Some(self.key)).protected);
            view.state.set_rule(
                self.home,
                self.key,
                self.action.collection().unwrap_or(impact.collection),
                protect,
            )?;
            if self.action.policy_only() {
                view.state.advance()?;
                return recovery::save(self.path, &view.state, || {
                    validate()?;
                    ticket.check(self.path)
                })
                .map_err(write_error);
            }
        }
        if impact.affected_days == 0 {
            return Err(UNAVAILABLE.into());
        }
        match &impact.cutoff {
            Some(date) => {
                // An empty series is not a valid offline snapshot. Removing
                // the entire account requires a separate, explicit preview.
                if impact.remaining_days == 0 {
                    return Err(UNAVAILABLE.into());
                }
                let snapshot = view
                    .history
                    .codex_accounts
                    .get_mut(self.key)
                    .ok_or(UNAVAILABLE)?;
                snapshot.daily_tokens.retain(|day, _| day >= date);
            }
            None if self.action.deletes_active() => {
                view.history
                    .codex_accounts
                    .remove(self.key)
                    .ok_or(UNAVAILABLE)?;
            }
            None => return Err(UNAVAILABLE.into()),
        }
        commit(
            self.path,
            &ticket,
            &mut view.state,
            None,
            Some(&view.history),
            || {
                validate()?;
                if self.action.cutoff(Utc::now().date_naive())? != impact.cutoff {
                    return Err(CHANGED.into());
                }
                Ok(())
            },
        )
        .map_err(write_error)
    }
}

fn write_error(error: String) -> String {
    if error == CHANGED {
        error
    } else {
        "historyWriteFailed".into()
    }
}

#[cfg(test)]
mod tests;
