//! Redact exactly one valid snapshot in the non-selected history. Both
//! formats keep their envelopes, and no record is copied across generations.
use super::*;
use crate::codex_history::{export, stored_home};

impl State {
    fn copy_path(&self, path: &Path) -> PathBuf {
        if self.active() {
            path.to_owned()
        } else {
            data_path(path)
        }
    }

    // Never repair on read. The next locked write persists the resolved
    // manifest, even if a process exited just before or after the rename.
    pub(super) fn resolve_copy(&mut self, path: &Path) -> io::Result<bool> {
        let bytes = optional(&self.copy_path(path))?.ok_or(io::ErrorKind::InvalidData)?;
        let hash = digest(&bytes);
        let next = std::mem::take(&mut self.pending_copy);
        let old = if self.active() {
            &mut self.original
        } else {
            &mut self.baseline
        };
        if hash == next {
            *old = next;
            self.rollback_blocked = self.active();
            Ok(true)
        } else if hash == *old {
            Ok(false)
        } else {
            Err(io::ErrorKind::InvalidData.into())
        }
    }

    fn decode_copy(&self, bytes: &[u8]) -> Option<UsageHistory> {
        if self.active() {
            Some(
                serde_json::from_slice::<Object<UsageHistory>>(bytes)
                    .ok()?
                    .0,
            )
        } else {
            Some(decode(bytes).ok()?.history)
        }
    }
}

impl Inspection {
    pub(super) fn copy_history(&self) -> Option<UsageHistory> {
        let body = self.inactive.as_ref()?;
        let hash = body.digest();
        if self.state.active() {
            if self.state.original != hash {
                return None;
            }
        } else if !self.info.can_migrate
            || (self.state.baseline != hash && self.state.prepared != hash)
        {
            // A missing legacy source could leave this the only surviving
            // history. Require the same intact pair as an explicit switch.
            return None;
        }
        self.state.decode_copy(&body.bytes)
    }

    #[cfg(test)]
    fn copy_snapshot(&self, key: &str) -> Option<crate::codex_account_usage::Snapshot> {
        stored_home(key)?;
        self.copy_history()?
            .codex_accounts
            .remove(key)
            .filter(export::valid)
    }
}

// Caller holds the history lock and validated a single-use impact preview.
pub(super) fn clean(
    path: &Path,
    ticket: &Ticket,
    view: Inspection,
    key: &str,
    validate: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    ticket.check(path)?;
    validate()?;
    let mut history = view.copy_history().ok_or(CHANGED)?;
    stored_home(key).ok_or(INVALID)?;
    history
        .codex_accounts
        .remove(key)
        .filter(export::valid)
        .ok_or(CHANGED)?;
    let mut state = view.state;
    let target = state.copy_path(path);
    let old = view.inactive.ok_or(CHANGED)?;
    state.advance()?;
    if !state.active() {
        // An interrupted migration can authorize two candidates. Bind just
        // the one actually present before reserving the redaction.
        state.baseline = old.digest().to_owned();
        state.prepared.clear();
    }
    let versioned = Versioned {
        version: 2,
        revision: state.revision,
        history: &history,
    };
    let stage = |temp: &Path| {
        let bytes = optional(temp).map_err(|_| INVALID)?.ok_or(INVALID)?;
        if state.decode_copy(&bytes).as_ref() != Some(&history) {
            return Err(INVALID.into());
        }
        state.pending_copy = digest(&bytes);
        recovery::reserve(path, &state, || {
            validate()?;
            ticket.check(path)
        })?;
        let mut reserved = ticket.0.clone();
        reserved.state = FileStamp::read(&state_path(path));
        reserved.checkpoint = FileStamp::read(&recovery::file(path));
        validate()?;
        reserved.check(path)?;
        if optional(&target).map_err(|_| INVALID)?.as_ref() != Some(&old.bytes) {
            return Err(CHANGED.into());
        }
        Ok(())
    };
    let write_error = |error: String| {
        if error == CHANGED {
            error
        } else {
            "historyWriteFailed".into()
        }
    };
    if target == path {
        write_staged_json(&target, &history, stage)
    } else {
        write_staged_json(&target, &versioned, stage)
    }
    .map_err(write_error)?;
    let replaced = Stamp::read(path);
    if !state.resolve_copy(path).map_err(|_| INVALID)? {
        return Err(CHANGED.into());
    }
    recovery::save(path, &state, || {
        validate()?;
        replaced.check(path)
    })
    .map_err(write_error)
}

#[cfg(test)]
mod tests;
