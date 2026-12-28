//! The local login is a cache selector, not proof of who created a rollout.
//! Never keep credential contents in the tracker, history or IPC payload.
use crate::codex_history::Object;
use crate::{codex_history::store, initials_from_name, scan_cache::FileStamp, Account};
use base64::{engine::general_purpose, Engine};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

// Deserialize only the selectors and display hints. A generic JSON map
// silently takes the last value of a repeated account_id, sub or tokens key.
#[derive(Deserialize)]
struct Auth {
    tokens: Option<Object<Tokens>>,
}

#[derive(Deserialize)]
struct Tokens {
    account_id: String,
    id_token: String,
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    #[serde(rename = "https://api.openai.com/auth")]
    account: Option<Object<AccountClaims>>,
    #[serde(default)]
    name: Value,
    #[serde(default)]
    nickname: Value,
    #[serde(default)]
    email: Value,
}

#[derive(Deserialize)]
struct AccountClaims {
    #[serde(default, deserialize_with = "present_id")]
    chatgpt_account_id: Option<String>,
}

// Missing is supported by older logins. Explicit null or non-string is invalid.
fn present_id<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

fn decode_jwt_payload(token: &str) -> Option<Claims> {
    let mut parts = token.split('.');
    let (header, payload, signature) = (parts.next()?, parts.next()?, parts.next()?);
    if header.is_empty() || signature.is_empty() || parts.next().is_some() {
        return None;
    }
    let decoded = general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| general_purpose::URL_SAFE.decode(payload))
        .ok()?;
    Some(serde_json::from_slice::<Object<Claims>>(&decoded).ok()?.0)
}

#[derive(Clone, PartialEq)]
pub(super) enum Login {
    Known { key: String, name: String },
    External,
    Invalid,
}

impl Login {
    fn read(home: &Path) -> Self {
        match fs::read(home.join("auth.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .ok()
                .and_then(|auth| Self::parse(home, auth))
                .unwrap_or(Self::Invalid),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Self::External,
            Err(_) => Self::Invalid,
        }
    }

    fn parse(home: &Path, Object(auth): Object<Auth>) -> Option<Self> {
        let Some(Object(tokens)) = auth.tokens else {
            return Some(Self::External);
        };
        let account = tokens.account_id.as_str();
        let claims = decode_jwt_payload(&tokens.id_token)?;
        let subject = claims.sub.as_str();
        if claims
            .account
            .as_ref()
            .and_then(|value| value.0.chatgpt_account_id.as_deref())
            .is_some_and(|id| id != account)
        {
            return None;
        }
        // Preserve unambiguous legacy keys. A colon beside a separator
        // could have belonged to either component of the original key.
        let path = home.to_str()?;
        if !crate::codex_history::valid_parts(path, account, subject) {
            return None;
        }
        let name = [&claims.name, &claims.nickname, &claims.email]
            .into_iter()
            .find_map(|field| field.as_str().filter(|s| !s.trim().is_empty()))
            .unwrap_or("Codex")
            .to_owned();
        Some(Self::Known {
            key: format!("{path}::{account}::{subject}"),
            name,
        })
    }

    pub(super) fn key(&self) -> Option<&str> {
        match self {
            Self::Known { key, .. } => Some(key),
            _ => None,
        }
    }

    pub(super) fn account(&self) -> Account {
        let name = match self {
            Self::Known { name, .. } => name.as_str(),
            _ => "Codex",
        };
        Account {
            initials: initials_from_name(name, "CD"),
            display_name: name.to_owned(),
            plan_type: None,
            plan_label: "Codex".to_owned(),
            plan_monthly_usd: None,
        }
    }
}

// Revisions are process-local. A -> B -> A must invalidate an in-flight query
// even when the user and account at the two endpoints happen to match.
#[derive(PartialEq)]
pub(super) struct Observation {
    pub login: Login,
    revision: u64,
}

struct Tracked {
    current: Login,
    revision: u64,
    first_key: Option<String>,
    shared: bool,
    invalidated: bool,
    auth: Option<FileStamp>,
    history: Option<store::Stamp>,
    generation: store::Generation,
    pending_evidence: bool,
    saved_days: usize,
}

impl Tracked {
    fn change(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.invalidated = true;
    }
}

#[derive(Clone, Default)]
pub(crate) struct LoginTracker(Arc<Mutex<HashMap<PathBuf, Tracked>>>);

impl LoginTracker {
    fn homes(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Tracked>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // Only native account management uses this selector. Never accept a key
    // supplied by the renderer or infer it from an anonymous inventory row.
    pub(crate) fn account_scope(&self, home: &Path) -> Option<(String, u64)> {
        // A preview must not enroll a new directory for background polling.
        let login = Login::read(home);
        let revision = self.homes().get(home).map_or(0, |state| state.revision);
        Some((login.key()?.to_owned(), revision))
    }

    pub(crate) fn can_restore(&self, home: &Path, key: &str) -> bool {
        self.homes().get(home).is_none_or(|state| {
            !state.shared
                && !state.pending_evidence
                && state.first_key.as_deref().is_none_or(|first| first == key)
        })
    }

    pub(super) fn observe(&self, home: &Path) -> Observation {
        let stamp = FileStamp::read(&home.join("auth.json"));
        let login = Login::read(home);
        let mut homes = self.homes();
        let state = homes.entry(home.to_owned()).or_insert_with(|| Tracked {
            current: login.clone(),
            revision: 0,
            first_key: None,
            shared: false,
            invalidated: false,
            auth: stamp.clone(),
            history: None,
            generation: store::Generation::default(),
            pending_evidence: false,
            saved_days: 0,
        });
        if let Some(key) = login.key() {
            let first = state.first_key.get_or_insert_with(|| key.to_owned());
            if first != key && !state.shared {
                state.shared = true;
                state.pending_evidence = true;
            }
        }
        if state.current != login || (login.key().is_none() && stamp != state.auth) {
            state.change();
            state.current = login.clone();
        }
        state.auth = stamp;
        Observation {
            login,
            revision: state.revision,
        }
    }

    // A verified foreign key may be our only evidence after a restart.
    // Keep it pending if a competing writer prevents this scan from saving it.
    pub(super) fn note_conflict(&self, home: &Path) {
        if let Some(state) = self.homes().get_mut(home) {
            if !state.shared {
                state.invalidated = true;
            }
            state.shared = true;
            state.pending_evidence = true;
        }
    }

    pub(super) fn needs_evidence(&self, home: &Path) -> bool {
        self.homes().get(home).is_some_and(|s| s.pending_evidence)
    }

    pub(super) fn remember(&self, home: &Path, path: &Path) {
        if self.needs_evidence(home) && store::remember_shared(path, home).is_ok() {
            if let Some(state) = self.homes().get_mut(home) {
                state.pending_evidence = false;
            }
        }
    }

    pub(super) fn hide_local(&self, home: &Path, observation: &Observation) -> bool {
        self.homes().get(home).is_none_or(|state| {
            state.revision != observation.revision
                || state.shared
                || observation.login == Login::Invalid
                || state.first_key.as_deref() != observation.login.key()
        })
    }

    // Only a dashboard result replaces the old dashboard. A tray-only scan
    // that discovers a switch must still notify the open window.
    pub(super) fn published(
        &self,
        home: &Path,
        current: &Observation,
        dashboard_days: Option<usize>,
        history: store::Stamp,
        generation: store::Generation,
        other_login: bool,
    ) {
        if let Some(state) = self
            .homes()
            .get_mut(home)
            .filter(|s| s.revision == current.revision)
        {
            if other_login
                && !state.shared
                && (state.current.key().is_some() || state.history.as_ref() != Some(&history))
            {
                state.invalidated = true;
                state.shared = state.current.key().is_some();
            }
            if let Some(days) = dashboard_days {
                state.saved_days = days;
                state.invalidated = false;
                state.history = Some(history);
                state.generation = generation;
            }
        }
    }

    // Unchanged homes need metadata only. Persist new positive evidence even
    // if no dashboard scan succeeds. Never query the CLI from this path.
    pub(crate) fn poll(&self, home: &Path, history_path: &Path) -> bool {
        if !self.homes().contains_key(home) {
            return false;
        }
        let auth = FileStamp::read(&home.join("auth.json"));
        let history = store::Stamp::read(history_path);
        let (auth_changed, history_changed) = {
            let homes = self.homes();
            let Some(state) = homes.get(home) else {
                return false;
            };
            (state.auth != auth, state.history.as_ref() != Some(&history))
        };
        if auth_changed {
            self.observe(home);
        }
        let disk = (history_changed || auth_changed).then(|| store::read(history_path));
        let invalidated = {
            let mut homes = self.homes();
            let Some(state) = homes.get_mut(home) else {
                return false;
            };
            if let Some(disk) = disk {
                let lost = state
                    .history
                    .as_ref()
                    .is_some_and(|old| !old.missing() && history.missing());
                if let Ok((manifest, saved)) = disk {
                    let key = state.current.key();
                    // Only permanent evidence is sticky in memory. A single-
                    // login deletion guard may be lifted by its original owner.
                    let access = manifest.access(home, key);
                    let marked = access.permanent;
                    let conflict = access.foreign
                        || key.is_some_and(|key| saved.confirmed_conflict(home, key));
                    let hide = marked || saved.has_other_login(home, key);
                    // Both full removal and trimming a proper prefix invalidate
                    // the dashboard, even if the folder was already isolated.
                    let days = saved.account_days(key);
                    let removed = days < state.saved_days;
                    state.saved_days = days;
                    if lost
                        || removed
                        || (hide && !state.shared)
                        || (state.history.is_some() && state.generation != access.generation)
                    {
                        state.change();
                    }
                    state.generation = access.generation;
                    state.shared |= marked || conflict;
                    state.pending_evidence = (state.pending_evidence || conflict) && !marked;
                } else {
                    state.change();
                }
                state.history = Some(history);
            }
            std::mem::take(&mut state.invalidated)
        };
        self.remember(home, history_path);
        invalidated
    }
}
