//! Per-home local aggregates and per-login snapshots share one selected history document.
//! Keep their merge policies separate: local maxima survive deletion, service values can fall.
mod export;
mod inventory;
pub(crate) mod store;
pub(crate) use inventory::{read_inventory, Inventory};

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    marker::PhantomData,
    path::Path,
};

use crate::providers::codex::quota::merge_rate_limit_history;
use serde::{
    de::{value::MapAccessDeserializer, Error, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};

use super::{
    codex_account_usage, local_date_key,
    statistics::{rank_by_tokens, rank_by_tokens_with_other, thread_usage_total, workspace_name},
    RateLimitHistorySeries, Stats, Thread,
};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct UsageHistory {
    #[serde(default, deserialize_with = "object_map")]
    codex: HashMap<String, CodexUsageHistory>,
    #[serde(default, deserialize_with = "object_map")]
    pub(super) codex_accounts: HashMap<String, codex_account_usage::Snapshot>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CodexUsageHistory {
    #[serde(default, deserialize_with = "local_days")]
    daily_tokens: HashMap<String, u64>,
    #[serde(default, deserialize_with = "object_map")]
    sessions: HashMap<String, HistoricalSession>,
    #[serde(default, deserialize_with = "object_list")]
    rate_limit_history: Vec<RateLimitHistorySeries>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct HistoricalSession {
    created_date: String,
    model: String,
    source: String,
    workspace: String,
    tokens_used: u64,
}

// Serde structs also accept positional arrays. Require JSON objects before
// applying defaults, otherwise [] can be interpreted as an empty history.
pub(crate) struct Object<T>(pub(crate) T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct OnlyMap<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for OnlyMap<T> {
            type Value = T;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a history object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map))
            }
        }
        d.deserialize_map(OnlyMap(PhantomData)).map(Self)
    }
}

pub(crate) fn object_list<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Vec<T>, D::Error> {
    Ok(Vec::<Object<T>>::deserialize(d)?
        .into_iter()
        .map(|Object(item)| item)
        .collect())
}

// Build only the destination collection. Duplicate keys must not silently
// replace a previous directory, session, account snapshot or daily balance.
struct UniqueMap<M, V>(fn(&mut M, String, V) -> bool);

impl<'de, M: Default, V: Deserialize<'de>> Visitor<'de> for UniqueMap<M, V> {
    type Value = M;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a history map with unique keys")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<M, A::Error> {
        let mut result = M::default();
        while let Some((key, value)) = map.next_entry()? {
            if !(self.0)(&mut result, key, value) {
                return Err(A::Error::custom("duplicate history key"));
            }
        }
        Ok(result)
    }
}

fn object_map<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<HashMap<String, T>, D::Error> {
    d.deserialize_map(UniqueMap(|map: &mut HashMap<_, _>, key, Object(value)| {
        map.insert(key, value).is_none()
    }))
}

fn local_days<'de, D: Deserializer<'de>>(d: D) -> Result<HashMap<String, u64>, D::Error> {
    d.deserialize_map(UniqueMap(|map: &mut HashMap<_, _>, key, value| {
        map.insert(key, value).is_none()
    }))
}

pub(crate) fn account_days<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, u64>, D::Error> {
    d.deserialize_map(UniqueMap(|map: &mut BTreeMap<_, _>, key, value| {
        map.insert(key, value).is_none()
    }))
}

// Use identical boundaries for incoming and previously saved identity keys.
pub(crate) fn valid_parts(home: &str, account: &str, subject: &str) -> bool {
    [home, account, subject].iter().all(|s| {
        !s.trim().is_empty() && !s.contains("::") && !s.starts_with(':') && !s.ends_with(':')
    }) && account.trim() == account
        && subject.trim() == subject
}

fn stored_home(key: &str) -> Option<&str> {
    let (home, tail) = key.split_once("::")?;
    let (account, subject) = tail.split_once("::")?;
    valid_parts(home, account, subject).then_some(home)
}

impl UsageHistory {
    pub(crate) fn account_days(&self, key: Option<&str>) -> usize {
        key.and_then(|key| self.codex_accounts.get(key))
            .map_or(0, |snapshot| snapshot.daily_tokens.len())
    }

    // Check the exact home boundary. A different saved subject or account
    // makes all untagged local data ambiguous, including on a fresh launch.
    pub(super) fn has_other_login(&self, home: &Path, current: Option<&str>) -> bool {
        let Some(path) = home.to_str() else {
            return true;
        };
        let prefix = format!("{path}::");
        self.codex_accounts
            .keys()
            .any(|id| id.starts_with(&prefix) && Some(id.as_str()) != current)
    }

    // A malformed key or an external sign-in must not permanently mark
    // a directory. Only compare complete unambiguous account + subject keys.
    pub(crate) fn confirmed_conflict(&self, home: &Path, current: &str) -> bool {
        let Some(path) = home.to_str() else {
            return false;
        };
        self.codex_accounts
            .keys()
            .any(|key| key != current && stored_home(key) == Some(path))
    }

    #[cfg(test)]
    pub(super) fn load(path: &Path) -> std::io::Result<Self> {
        store::read(path).map(|(_, history)| history)
    }
}

fn codex_usage_history_key(home: &Path) -> String {
    home.to_string_lossy().to_string()
}

pub(super) fn capture_codex_session_history(
    history: &mut UsageHistory,
    home: &Path,
    threads: &[Thread],
    now_ms: i64,
) -> bool {
    let key = codex_usage_history_key(home);
    let codex_history = history.codex.entry(key).or_default();
    let mut changed = false;

    for thread in threads {
        let current = HistoricalSession {
            created_date: if (1..=now_ms).contains(&thread.created_at_ms) {
                local_date_key(thread.created_at_ms).unwrap_or_default()
            } else {
                String::new()
            },
            model: thread.model.clone(),
            source: thread.source.clone(),
            workspace: if thread.cwd.is_empty() {
                String::new()
            } else {
                workspace_name(&thread.cwd)
            },
            tokens_used: thread_usage_total(thread, now_ms),
        };

        if let Some(previous) = codex_history.sessions.get_mut(&thread.id) {
            let updated = HistoricalSession {
                created_date: if current.created_date.is_empty() {
                    previous.created_date.clone()
                } else {
                    current.created_date
                },
                model: if current.model.is_empty() {
                    previous.model.clone()
                } else {
                    current.model
                },
                source: if current.source.is_empty() {
                    previous.source.clone()
                } else {
                    current.source
                },
                workspace: if current.workspace.is_empty() {
                    previous.workspace.clone()
                } else {
                    current.workspace
                },
                tokens_used: previous.tokens_used.max(current.tokens_used),
            };
            if *previous != updated {
                *previous = updated;
                changed = true;
            }
        } else {
            codex_history.sessions.insert(thread.id.clone(), current);
            changed = true;
        }
    }

    changed
}

pub(super) fn apply_codex_usage_history(
    history: &mut UsageHistory,
    home: &Path,
    stats: &mut Stats,
    usd_per_million_tokens: f64,
    now_ms: i64,
) -> bool {
    let key = codex_usage_history_key(home);
    let codex_history = history.codex.entry(key).or_default();
    let mut changed = false;

    for day in &stats.daily_series {
        if day.tokens == 0 {
            continue;
        }

        let previous_tokens = codex_history
            .daily_tokens
            .get(&day.date)
            .copied()
            .unwrap_or(0);
        if day.tokens > previous_tokens {
            codex_history
                .daily_tokens
                .insert(day.date.clone(), day.tokens);
            changed = true;
        }
    }

    let merged_rate_limit_history = merge_rate_limit_history(
        &codex_history.rate_limit_history,
        &stats.rate_limit_history,
        now_ms,
    );
    if codex_history.rate_limit_history != merged_rate_limit_history {
        codex_history.rate_limit_history = merged_rate_limit_history;
        changed = true;
    }
    stats.rate_limit_history = codex_history.rate_limit_history.clone();

    let mut sessions_by_date = HashMap::new();
    let mut session_total = 0_u64;
    for session in codex_history.sessions.values() {
        session_total = session_total.saturating_add(session.tokens_used);
        *sessions_by_date
            .entry(session.created_date.as_str())
            .or_insert(0_u64) += 1;
    }

    let estimate_cost = |tokens: u64| (tokens as f64 / 1_000_000.0) * usd_per_million_tokens;
    for day in &mut stats.daily_series {
        if let Some(snapshot_tokens) = codex_history.daily_tokens.get(&day.date) {
            day.tokens = day.tokens.max(*snapshot_tokens);
        }
        day.threads = sessions_by_date
            .get(day.date.as_str())
            .copied()
            .unwrap_or_default();
        day.cost = estimate_cost(day.tokens);
    }

    let period_tokens: u64 = stats
        .daily_series
        .iter()
        .map(|day| day.tokens)
        .fold(0, u64::saturating_add);
    let today_tokens = stats.daily_series.last().map(|day| day.tokens).unwrap_or(0);
    let latest_daily_tokens = stats
        .daily_series
        .iter()
        .rev()
        .find(|day| day.tokens > 0)
        .map(|day| day.tokens)
        .unwrap_or(0);
    let history_total: u64 = codex_history
        .daily_tokens
        .values()
        .copied()
        .fold(0, u64::saturating_add);

    stats.featured.today_tokens = today_tokens;
    stats.featured.today_cost = estimate_cost(today_tokens);
    stats.featured.period_tokens = period_tokens;
    stats.featured.period_cost = estimate_cost(period_tokens);
    stats.featured.latest_token_usage = if today_tokens > 0 {
        today_tokens
    } else {
        stats.featured.latest_token_usage.max(latest_daily_tokens)
    };
    stats.featured.cost_available =
        usd_per_million_tokens.is_finite() && usd_per_million_tokens > 0.0;
    if period_tokens > 0 {
        stats.featured.cost_estimated_from_token_events = true;
    }
    // Workspace ranks include retained sessions even if they predate the first chart.
    // The daily and per-session figures overlap, so never add them together.
    stats.totals.total_tokens = stats
        .totals
        .total_tokens
        .max(history_total)
        .max(session_total);
    stats.totals.threads = codex_history.sessions.len();
    stats.models = rank_by_tokens_with_other(
        codex_history
            .sessions
            .values()
            .map(|session| (session.model.clone(), session.tokens_used)),
        4,
        "其他",
    );
    stats.sources = rank_by_tokens(
        codex_history
            .sessions
            .values()
            .map(|session| (session.source.clone(), 1)),
        6,
    );
    stats.workspaces = rank_by_tokens(
        codex_history
            .sessions
            .values()
            .filter(|session| !session.workspace.is_empty())
            .map(|session| (session.workspace.clone(), session.tokens_used)),
        6,
    );

    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deleted_sessions_outside_chart_still_contribute_to_workspace_denominator() {
        let home = Path::new("fixture");
        let mut history: UsageHistory = serde_json::from_value(json!({
            "codex": {"fixture": {"sessions": {
                "deleted": {"createdDate":"2001-01-01","model":"m","source":"x","workspace":"old","tokensUsed":90},
                "kept": {"createdDate":"2001-01-02","model":"m","source":"x","workspace":"new","tokensUsed":10}
            }}}
        })).unwrap();
        let mut stats = crate::empty_stats("Codex", "CD", 7, String::new(), json!({}));
        stats.totals.total_tokens = 10;
        apply_codex_usage_history(&mut history, home, &mut stats, 0.0, 0);
        crate::apply_codex_account_snapshot(&mut stats, None, false, None);
        assert_eq!(stats.account_usage.unwrap().local_total_tokens, 100);
        assert_eq!(stats.workspaces[0].value, 90);
        assert_eq!(stats.totals.total_tokens, 0);
    }

    #[test]
    fn codex_usage_history_loads_legacy_daily_token_snapshots() {
        let history: UsageHistory = serde_json::from_value(json!({
            "codex": {
                "/legacy/codex": {
                    "dailyTokens": { "2026-06-30": 1234 }
                }
            }
        }))
        .unwrap();

        let codex_history = history.codex.get("/legacy/codex").unwrap();
        assert_eq!(codex_history.daily_tokens.get("2026-06-30"), Some(&1234));
        assert!(codex_history.sessions.is_empty());
        assert!(codex_history.rate_limit_history.is_empty());
    }
}
