//! Read-only projection of retained history. The serializable types below must
//! never contain a path, an identity, session metadata or an account's usage.

use super::{store, CodexUsageHistory};
use chrono::{Datelike, NaiveDate};
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Inventory {
    pub(crate) storage: store::StorageInfo,
    account_snapshots: usize,
    local_directories: usize,
    sessions: usize,
    quota_samples: usize,
    accounts: Vec<Coverage>,
    local: Option<LocalSummary>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Coverage {
    days: usize,
    first_date: Option<String>,
    last_date: Option<String>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalSummary {
    sessions: usize,
    quota_samples: usize,
    days: Vec<LocalDay>,
    undated_sessions: usize,
}

#[derive(Serialize)]
struct LocalDay {
    date: String,
    tokens: Option<u64>,
    sessions: usize,
}

// Dates are the only strings allowed through this boundary. Reject arbitrary
// map keys, noncanonical dates, and dates that don't exist in the calendar.
fn valid_date(text: &str) -> bool {
    text.len() == 10
        && NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .is_ok_and(|date| date.year() > 0 && date.to_string() == text)
}

fn coverage(days: &BTreeMap<String, u64>) -> Coverage {
    let mut first = None;
    let mut last = None;
    let mut count = 0;
    for date in days.keys().filter(|date| valid_date(date)) {
        first.get_or_insert(date);
        last = Some(date);
        count += 1;
    }
    Coverage {
        days: count,
        first_date: first.cloned(),
        last_date: last.cloned(),
    }
}

fn summarize_local(history: &CodexUsageHistory, quota_samples: usize) -> LocalSummary {
    // A retained session's lifetime tokens cannot be assigned to its creation
    // date. Keep missing daily maxima distinct from an explicit zero.
    let mut days: BTreeMap<&str, (Option<u64>, usize)> = BTreeMap::new();
    for (date, &tokens) in &history.daily_tokens {
        if valid_date(date) {
            days.insert(date, (Some(tokens), 0));
        }
    }
    let mut undated_sessions = 0;
    for session in history.sessions.values() {
        if valid_date(&session.created_date) {
            days.entry(&session.created_date).or_default().1 += 1;
        } else {
            undated_sessions += 1;
        }
    }
    LocalSummary {
        sessions: history.sessions.len(),
        quota_samples,
        days: days
            .into_iter()
            .rev()
            .map(|(date, (tokens, sessions))| LocalDay {
                date: date.to_owned(),
                tokens,
                sessions,
            })
            .collect(),
        undated_sessions,
    }
}

pub(crate) fn read_inventory(
    path: &Path,
    home: &Path,
    include_local: bool,
) -> Result<Inventory, String> {
    // Writers atomically replace the file. Read a single generation without
    // creating missing directories or lock files and without scanning sources.
    let (history, storage) = store::preview(path, home).map_err(|_| "historyReadFailed")?;
    let mut accounts = history
        .codex_accounts
        .values()
        .map(|snapshot| coverage(&snapshot.daily_tokens))
        .collect::<Vec<_>>();
    // Only public fields determine order. Never expose a stable identifier.
    accounts.sort_unstable_by(|a, b| {
        let left = (&a.last_date, &a.first_date, a.days);
        let right = (&b.last_date, &b.first_date, b.days);
        right.cmp(&left)
    });
    let mut result = Inventory {
        storage,
        account_snapshots: accounts.len(),
        accounts,
        local_directories: 0,
        sessions: 0,
        quota_samples: 0,
        local: include_local.then(LocalSummary::default),
    };
    for (dir, records) in &history.codex {
        let samples: usize = records
            .rate_limit_history
            .iter()
            .map(|series| series.points.len())
            .sum();
        if records.sessions.is_empty() && records.daily_tokens.is_empty() && samples == 0 {
            continue;
        }
        result.local_directories += 1;
        result.sessions += records.sessions.len();
        result.quota_samples += samples;
        if include_local && home.to_str() == Some(dir.as_str()) {
            result.local = Some(summarize_local(records, samples));
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests;
