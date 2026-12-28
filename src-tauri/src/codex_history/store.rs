//! The original history path owns the one stable lock for every generation.
//! A small manifest selects the data file. A crash after reserving a revision
//! can skip a number but never makes an old request valid again.
pub(crate) mod account;
mod policy;
pub(crate) mod recovery;
pub(crate) use policy::{Collection, Generation};
pub(super) mod copy;
use super::{Object, UsageHistory};
#[cfg(test)]
use crate::persistence::write_json_file;
use crate::{
    persistence::{lock_file, write_history_checked, write_json_checked, write_staged_json},
    scan_cache::FileStamp,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cell::OnceCell,
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

const INVALID: &str = "historyReadFailed";
pub(crate) const CHANGED: &str = "historyChanged";

fn state_path(path: &Path) -> PathBuf {
    path.with_extension("state.json")
}
fn data_path(path: &Path) -> PathBuf {
    path.with_extension("v2.json")
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => fs::read(path).map(Some),
        Ok(_) => Err(io::ErrorKind::InvalidData.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Stamp {
    legacy: Option<FileStamp>,
    state: Option<FileStamp>,
    checkpoint: Option<FileStamp>,
    data: Option<FileStamp>,
}

impl Stamp {
    pub(crate) fn read(path: &Path) -> Self {
        Self {
            legacy: FileStamp::read(path),
            state: FileStamp::read(&state_path(path)),
            checkpoint: FileStamp::read(&recovery::file(path)),
            data: FileStamp::read(&data_path(path)),
        }
    }
    pub(crate) fn missing(&self) -> bool {
        self.legacy.is_none()
    }
    pub(crate) fn check(&self, path: &Path) -> Result<(), String> {
        if *self != Self::read(path) {
            return Err(CHANGED.into());
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct State {
    schema_version: u32,
    revision: u64,
    pub(crate) epoch: u64,
    shared_homes: BTreeSet<String>,
    #[serde(
        default,
        skip_serializing_if = "policy::Rules::is_empty",
        deserialize_with = "policy::rules"
    )]
    rules: policy::Rules,
    // Nonempty only while v2 is selected. The frozen original must match.
    original: String,
    // Exact initial v2 bytes, also authorizes reuse of the inactive copy.
    baseline: String,
    // Authorized, synced candidate before activation. Survives both a process
    // exit and subsequent changes to the still-active legacy history.
    prepared: String,
    // During inactive cleanup we permit only the current digest or this
    // exact synced replacement. Old manifests have no pending operation.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pending_copy: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    rollback_blocked: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Versioned<T> {
    version: u32,
    revision: u64,
    history: T,
}

fn decode(bytes: &[u8]) -> io::Result<Versioned<UsageHistory>> {
    let value = serde_json::from_slice::<Object<Versioned<Object<UsageHistory>>>>(bytes)?.0;
    if value.version != 2 || value.revision == 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Versioned {
        version: 2,
        revision: value.revision,
        history: value.history.0,
    })
}

// A digest belongs only to these immutable bytes. Never reuse it across a
// second filesystem read, even when file sizes and timestamps match.
struct Body {
    bytes: Vec<u8>,
    hash: OnceCell<String>,
}

impl Body {
    fn load(path: &Path) -> io::Result<Option<Self>> {
        Ok(optional(path)?.map(|bytes| Self {
            bytes,
            hash: OnceCell::new(),
        }))
    }

    fn digest(&self) -> &str {
        self.hash.get_or_init(|| digest(&self.bytes))
    }
}

impl State {
    fn load(path: &Path) -> io::Result<Self> {
        let bytes = optional(&state_path(path))?;
        let had_legacy = recovery::check(path, bytes.as_deref())?;
        let Some(bytes) = bytes else {
            if data_path(path).try_exists()? {
                return Err(io::ErrorKind::InvalidData.into());
            }
            return Ok(Self {
                schema_version: 1,
                ..Self::default()
            });
        };
        let mut state = Self::parse(&bytes)?;
        // Never replace lost account evidence with an empty history. Migration
        // also proves the source existed, even before checkpoints were added.
        if (had_legacy || !state.baseline.is_empty() || !state.prepared.is_empty())
            && !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if !state.pending_copy.is_empty() {
            state.resolve_copy(path)?;
        }
        Ok(state)
    }

    fn parse(bytes: &[u8]) -> io::Result<Self> {
        let state = serde_json::from_slice::<Object<Self>>(bytes)?.0;
        let valid = |s: &str| {
            s.len() == 64
                && s.bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        };
        if state.schema_version != 1
            || !state.valid_rules(valid)
            || state.epoch > state.revision
            || (state.rollback_blocked && !state.active())
            || (!state.pending_copy.is_empty()
                && (!valid(&state.pending_copy)
                    || state.baseline.is_empty()
                    || !state.prepared.is_empty()
                    || state.revision == 0))
            || (state.epoch != 0 && state.baseline.is_empty())
            || (!state.prepared.is_empty() && (state.active() || !valid(&state.prepared)))
            || state.shared_homes.iter().any(|value| !valid(value))
            || (!state.baseline.is_empty() && !valid(&state.baseline))
            || (state.active()
                && (!valid(&state.original) || state.baseline.is_empty() || state.epoch == 0))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(state)
    }

    fn active(&self) -> bool {
        !self.original.is_empty()
    }
    pub(crate) fn selected_path(&self, path: &Path) -> PathBuf {
        if self.active() {
            data_path(path)
        } else {
            path.to_owned()
        }
    }
    pub(crate) fn shared(&self, home: &Path) -> bool {
        let access = self.access(home, None);
        access.permanent || access.protected || access.alias
    }
    fn advance(&mut self) -> Result<(), String> {
        self.revision = self.revision.checked_add(1).ok_or(INVALID)?;
        Ok(())
    }
    fn seed_shared(&mut self, history: &UsageHistory) {
        let mut seen = BTreeSet::new();
        for home in history
            .codex_accounts
            .keys()
            .filter_map(|key| super::stored_home(key))
        {
            if !seen.insert(home) {
                self.mark(Path::new(home));
            }
        }
    }

    fn history(&self, legacy: Option<&Body>, data: Option<&Body>) -> io::Result<UsageHistory> {
        if !self.active() {
            return match legacy {
                None => Ok(UsageHistory::default()),
                Some(body) => Ok(serde_json::from_slice::<Object<UsageHistory>>(&body.bytes)?.0),
            };
        }
        if legacy.map(Body::digest) != Some(self.original.as_str()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let data = data.ok_or(io::ErrorKind::InvalidData)?;
        let saved = decode(&data.bytes)?;
        if saved.revision > self.revision
            || saved.revision < self.epoch
            || (saved.revision == self.epoch && data.digest() != self.baseline)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(saved.history)
    }
}

pub(crate) fn read(path: &Path) -> io::Result<(State, UsageHistory)> {
    let state = State::load(path)?;
    let data = if state.active() {
        Body::load(&data_path(path))?
    } else {
        None
    };
    let history = state.history(Body::load(path)?.as_ref(), data.as_ref())?;
    Ok((state, history))
}

// Capture before any CLI request. File stamps also catch old writers which
// predate the revision counter. No history payload is read here.
#[derive(PartialEq)]
pub(crate) struct Ticket(Stamp, Option<u64>);
impl Ticket {
    pub(crate) fn new(path: &Path) -> Self {
        Self(
            Stamp::read(path),
            State::load(path).ok().map(|state| state.revision),
        )
    }
    pub(crate) fn check(&self, path: &Path) -> Result<(), String> {
        if *self != Self::new(path) {
            return Err(CHANGED.into());
        }
        Ok(())
    }
}

pub(crate) fn remember_shared(path: &Path, home: &Path) -> Result<(), String> {
    let _lock = lock_file(path).map_err(|_| INVALID)?;
    let mut state = State::load(path).map_err(|_| INVALID)?;
    if state.mark(home) {
        state.advance()?;
        recovery::save(path, &state, || Ok(()))?;
    }
    Ok(())
}

// Caller holds the original file's lock. Publish evidence and reserve the
// revision first, even if a delayed write subsequently fails its final guard.
pub(crate) fn commit(
    path: &Path,
    ticket: &Ticket,
    state: &mut State,
    shared: Option<&Path>,
    history: Option<&UsageHistory>,
    validate: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    ticket.check(path)?;
    let marked = shared.is_some_and(|home| state.mark(home));
    if history.is_none() && !marked {
        return Ok(());
    }
    state.advance()?;
    recovery::reserve(path, state, || {
        validate()?;
        ticket.check(path)
    })?;
    let written = if let Some(history) = history {
        let mut reserved = ticket.0.clone();
        reserved.state = FileStamp::read(&state_path(path));
        reserved.checkpoint = FileStamp::read(&recovery::file(path));
        let guard = || {
            validate()?;
            reserved.check(path)
        };
        let hash = if state.active() {
            write_history_checked(
                &data_path(path),
                &Versioned {
                    version: 2,
                    revision: state.revision,
                    history,
                },
                guard,
            )?
        } else {
            write_history_checked(path, history, guard)?
        };
        Some(hash)
    } else {
        None
    };
    recovery::finish(path, state, written)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StorageInfo {
    mode: &'static str,
    pub(crate) revision: String,
    can_migrate: bool,
    can_rollback: bool,
    shared: bool,
    collection: Collection,
    can_review_restore: bool,
    path_blocked: bool,
}

struct Inspection {
    state: State,
    history: UsageHistory,
    info: StorageInfo,
    // Only account impact checks parse the inactive file.
    inactive: Option<Body>,
}

pub(crate) fn preview(path: &Path, home: &Path) -> io::Result<(UsageHistory, StorageInfo)> {
    let view = inspect(path, home)?;
    Ok((view.history, view.info))
}

fn inspect(path: &Path, home: &Path) -> io::Result<Inspection> {
    let state = State::load(path)?;
    let original = Body::load(path)?;
    let candidate = Body::load(&data_path(path))?;
    let history = state.history(original.as_ref(), candidate.as_ref())?;
    let hash = candidate.as_ref().map(Body::digest).unwrap_or_default();
    let token = digest(&serde_json::to_vec(&(
        &state,
        original.as_ref().map(Body::digest),
        &hash,
        home.to_str(),
    ))?);
    let access = state.access(home, None);
    let info = StorageInfo {
        collection: access.collection,
        path_blocked: access.alias,
        can_review_restore: access.protected && !access.alias && original.is_some(),
        mode: if state.active() { "v2" } else { "legacy" },
        revision: token,
        can_migrate: !state.active()
            && original.is_some()
            && (candidate.is_none() || state.prepared == hash || state.baseline == hash),
        can_rollback: state.active() && !state.rollback_blocked && state.baseline == hash,
        shared: state.shared(home),
    };
    let inactive = if state.active() { original } else { candidate };
    Ok(Inspection {
        state,
        history,
        info,
        inactive,
    })
}

// Storage switches alone never remove or replace the legacy source.
// Re-reading a staged file verifies all accounts and unassigned records.
pub(crate) fn switch(
    path: &Path,
    home: &Path,
    target: &str,
    revision: &str,
    validate: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let _lock = lock_file(path).map_err(|_| CHANGED)?;
    let before = Stamp::read(path);
    let Inspection {
        history,
        info,
        mut state,
        ..
    } = inspect(path, home).map_err(|_| INVALID)?;
    if info.revision != revision {
        return Err(CHANGED.into());
    }
    let original = fs::read(path).map_err(|_| INVALID)?;
    validate()?;
    before.check(path)?;
    match target {
        "v2" if info.can_migrate => {
            state.advance()?;
            let staged = Versioned {
                version: 2,
                revision: state.revision.checked_add(1).ok_or(INVALID)?,
                history: &history,
            };
            write_staged_json(&data_path(path), &staged, |temp| {
                let bytes = fs::read(temp).map_err(|_| INVALID)?;
                let verified = decode(&bytes).map_err(|_| INVALID)?;
                if verified.history != history || verified.revision != staged.revision {
                    return Err(INVALID.into());
                }
                // Retain ownership of both possible outcomes of the next
                // atomic rename. Do not authorize an unrelated replacement.
                if let Some(old) = optional(&data_path(path)).map_err(|_| INVALID)? {
                    let hash = digest(&old);
                    if hash != state.baseline && hash != state.prepared {
                        return Err(CHANGED.into());
                    }
                    state.baseline = hash;
                }
                state.prepared = digest(&bytes);
                recovery::reserve(path, &state, || {
                    validate()?;
                    before.check(path)
                })?;
                Ok(())
            })?;
            state.advance()?;
            state.original = digest(&original);
            state.baseline = std::mem::take(&mut state.prepared);
        }
        "legacy" if info.can_rollback => {
            if serde_json::from_slice::<Object<UsageHistory>>(&original)
                .map_err(|_| INVALID)?
                .0
                != history
            {
                return Err(CHANGED.into());
            }
            state.advance()?;
            state.original.clear();
        }
        _ => return Err(CHANGED.into()),
    }
    state.seed_shared(&history);
    state.epoch = state.revision;
    let ready = Stamp::read(path);
    recovery::save(path, &state, || {
        validate()?;
        ready.check(path)?;
        if fs::read(path).map_err(|_| INVALID)? != original
            || digest(&fs::read(data_path(path)).map_err(|_| INVALID)?) != state.baseline
        {
            return Err(CHANGED.into());
        }
        Ok(())
    })
}

#[cfg(test)]
mod benchmark;
#[cfg(test)]
mod tests;
