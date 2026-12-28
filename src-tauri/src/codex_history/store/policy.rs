//! Per-directory collection and local disclosure rules. Service snapshots
//! retain their exact legacy keys. A rule never assigns ownership to logs.
use super::{digest, Stamp, State, Ticket, CHANGED, INVALID};
use crate::codex_history::{Object, UniqueMap};
use serde::{Deserialize, Deserializer, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Collection {
    #[default]
    Normal,
    LiveOnly,
    Paused,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Rule {
    pub(super) collection: Collection,
    // A digest of the selector, never login credentials. Empty only when
    // permanent evidence already forbids revealing local data to anyone.
    owner: String,
    pub(super) protected: bool,
    physical: String,
    changed_at: u64,
}

pub(super) type Rules = BTreeMap<String, Rule>;

pub(super) fn rules<'de, D: Deserializer<'de>>(d: D) -> Result<Rules, D::Error> {
    d.deserialize_map(UniqueMap(|entries: &mut Rules, key, Object(value)| {
        entries.insert(key, value).is_none()
    }))
}

fn physical(home: &Path) -> Option<String> {
    let resolved = home.canonicalize().ok()?;
    Some(digest(resolved.to_str()?.as_bytes()))
}

// Ordinary snapshot writes must not invalidate every other open window.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct Generation {
    epoch: u64,
    rule_revision: u64,
    blocked_path: bool,
}

pub(crate) struct Access {
    pub collection: Collection,
    pub permanent: bool,
    pub foreign: bool,
    pub hidden: bool,
    pub generation: Generation,
    pub(super) alias: bool,
    pub(super) protected: bool,
}

impl State {
    pub(super) fn bound(&self, home: &Path) -> bool {
        home.to_str()
            .is_some_and(|s| self.rules.contains_key(&digest(s.as_bytes())))
    }

    pub(super) fn valid_rules(&self, valid: impl Fn(&str) -> bool) -> bool {
        self.rules.iter().all(|(id, rule)| {
            valid(id)
                && valid(&rule.physical)
                && rule.changed_at > 0
                && rule.changed_at <= self.revision
                && if self.shared_homes.contains(id) {
                    rule.owner.is_empty() && !rule.protected
                } else {
                    valid(&rule.owner)
                }
        })
    }

    pub(crate) fn access(&self, home: &Path, key: Option<&str>) -> Access {
        let id = home.to_str().map(|s| digest(s.as_bytes()));
        let rule = id.as_ref().and_then(|id| self.rules.get(id));
        let permanent = id.as_ref().is_none_or(|id| self.shared_homes.contains(id));
        // Do not let a second spelling of a managed path or a retargeted
        // symlink opt back into collection. Never merge distinct history keys.
        let alias = !self.rules.is_empty()
            && match physical(home) {
                Some(real) => rule.map_or_else(
                    || self.rules.values().any(|r| r.physical == real),
                    |r| r.physical != real,
                ),
                None => true,
            };
        let protected = rule.is_some_and(|r| r.protected);
        let mismatch = rule.is_some_and(|r| {
            !r.owner.is_empty() && key.is_none_or(|k| r.owner != digest(k.as_bytes()))
        });
        Access {
            collection: if alias {
                Collection::Paused
            } else {
                rule.map_or(Collection::Normal, |r| r.collection)
            },
            permanent,
            foreign: mismatch && key.is_some(),
            hidden: permanent || protected || mismatch || alias,
            generation: Generation {
                epoch: self.epoch,
                rule_revision: rule.map_or(0, |r| r.changed_at),
                blocked_path: alias,
            },
            alias,
            protected,
        }
    }

    // Called under the history lock. The next manifest write publishes the
    // rule and invalidates older requests before any destructive replacement.
    pub(super) fn set_rule(
        &mut self,
        home: &Path,
        key: &str,
        collection: Collection,
        protected: bool,
    ) -> Result<(), String> {
        let id = digest(home.to_str().ok_or(INVALID)?.as_bytes());
        let permanent = self.shared_homes.contains(&id);
        let physical = physical(home).ok_or(CHANGED)?;
        self.rules.insert(
            id,
            Rule {
                collection,
                physical,
                owner: if permanent {
                    String::new()
                } else {
                    digest(key.as_bytes())
                },
                protected: protected && !permanent,
                changed_at: self.revision.checked_add(1).ok_or(INVALID)?,
            },
        );
        Ok(())
    }

    pub(super) fn mark(&mut self, home: &Path) -> bool {
        let Some(name) = home.to_str() else {
            return false;
        };
        let id = digest(name.as_bytes());
        if let Some(rule) = self.rules.get_mut(&id) {
            rule.owner.clear();
            rule.protected = false;
        }
        self.shared_homes.insert(id)
    }
}

impl Ticket {
    pub(crate) fn for_scan(path: &Path, home: &Path) -> Result<(Self, Collection), String> {
        let stamp = Stamp::read(path);
        // An unreadable manifest can contain a pause. Never issue an RPC
        // based on default settings in that case.
        let state = State::load(path).map_err(|_| INVALID)?;
        let collection = state.access(home, None).collection;
        let ticket = Self(stamp, Some(state.revision));
        ticket.check(path)?;
        Ok((ticket, collection))
    }
}
