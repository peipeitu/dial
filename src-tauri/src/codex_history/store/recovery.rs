//! A checkpoint contains metadata only. Invalidate the previous checkpoint
//! before publishing a new manifest, then bind the completed history pair.
//! Readers may use an intact primary during an interrupted operation, but a
//! pending checkpoint can never authorize a restore.
use super::*;
use std::io::Read;

pub(super) fn file(path: &Path) -> PathBuf {
    path.with_extension("checkpoint.json")
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "phase", rename_all = "camelCase")]
enum Record {
    Pending {
        previous: String,
        next: String,
    },
    Ready {
        manifest: String,
        legacy: String,
        v2: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    version: u32,
    record: Record,
    checksum: String,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn hash(bytes: Option<&[u8]>) -> String {
    bytes.map(digest).unwrap_or_default()
}

fn load(path: &Path) -> io::Result<Option<Checkpoint>> {
    let Some(raw) = optional(&file(path))? else {
        return Ok(None);
    };
    let checkpoint = serde_json::from_slice::<Object<Checkpoint>>(&raw)?.0;
    if checkpoint.version != 1
        || digest(&serde_json::to_vec(&checkpoint.record)?) != checkpoint.checksum
    {
        return Err(invalid());
    }
    Ok(Some(checkpoint))
}

// A metadata-only checkpoint can precede the very first history write.
// Return whether the completed checkpoint proves a legacy body existed.
pub(super) fn check(path: &Path, primary: Option<&[u8]>) -> io::Result<bool> {
    let Some(checkpoint) = load(path)? else {
        return Ok(false);
    };
    let current = primary.ok_or_else(invalid)?;
    match checkpoint.record {
        Record::Pending { previous, next } => {
            let h = digest(current);
            if h != previous && h != next {
                return Err(invalid());
            }
            Ok(false)
        }
        Record::Ready {
            manifest, legacy, ..
        } if manifest.as_bytes() == current => Ok(!legacy.is_empty()),
        _ => Err(invalid()),
    }
}

fn publish(
    path: &Path,
    record: Record,
    validate: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let checksum = digest(&serde_json::to_vec(&record).map_err(|_| INVALID)?);
    write_json_checked(
        &file(path),
        &Checkpoint {
            version: 1,
            record,
            checksum,
        },
        validate,
    )
}

// The caller holds the stable history lock. If validation fails, do not
// invalidate the existing recovery point.
pub(super) fn reserve(
    path: &Path,
    state: &State,
    validate: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let mut stamp = Stamp::read(path);
    let primary = state_path(path);
    let previous = hash(optional(&primary).map_err(|_| INVALID)?.as_deref());
    write_staged_json(&primary, state, |temp| {
        let next = digest(&fs::read(temp).map_err(|_| INVALID)?);
        publish(path, Record::Pending { previous, next }, || {
            validate()?;
            stamp.check(path)
        })?;
        stamp.checkpoint = FileStamp::read(&file(path));
        stamp.check(path)
    })
}

// The selected history and a frozen original can both be large. Bound the
// extra memory needed to bind a recovery point after a normal scan.
fn file_digest(path: &Path) -> Result<String, String> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Ok(meta) if meta.is_file() => {}
        _ => return Err(INVALID.into()),
    }
    let mut file = fs::File::open(path).map_err(|_| INVALID)?;
    let mut hasher = Sha256::new();
    let mut buf = [0; 32768];
    loop {
        let n = file.read(&mut buf).map_err(|_| INVALID)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub(super) fn finish(path: &Path, state: &State, written: Option<String>) -> Result<(), String> {
    let stamp = Stamp::read(path);
    let manifest = fs::read_to_string(state_path(path)).map_err(|_| INVALID)?;
    let Some(Checkpoint {
        record: Record::Pending { next, .. },
        ..
    }) = load(path).map_err(|_| INVALID)?
    else {
        return Err(CHANGED.into());
    };
    if digest(manifest.as_bytes()) != next {
        return Err(CHANGED.into());
    }
    // Only commit supplies a freshly published digest, under the same lock
    // and ticket that guarded State::history's check of the frozen original.
    // Never trust an inactive v2 copy or a metadata-only transition here.
    let (legacy, v2) = match written {
        Some(hash) if state.active() => (state.original.clone(), hash),
        Some(hash) => (hash, file_digest(&data_path(path))?),
        None => (file_digest(path)?, file_digest(&data_path(path))?),
    };
    publish(
        path,
        Record::Ready {
            manifest,
            legacy,
            v2,
        },
        || stamp.check(path),
    )
}

pub(super) fn save(
    path: &Path,
    state: &State,
    validate: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    reserve(path, state, validate)?;
    finish(path, state, None)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Diagnosis {
    issue: &'static str,
    paused_folders: usize,
    live_folders: usize,
    protected_folders: usize,
    pub(crate) can_recover: bool,
    pub(crate) revision: String,
}

fn candidate(path: &Path) -> Result<(Diagnosis, State), &'static str> {
    let primary = optional(&state_path(path)).map_err(|_| "unavailable")?;
    let issue = if primary.is_some() {
        "damagedState"
    } else {
        "missingState"
    };
    let checkpoint = load(path)
        .map_err(|_| "invalidCheckpoint")?
        .ok_or_else(|| {
            if primary.as_ref().is_some_and(|b| State::parse(b).is_ok()) {
                "historyMismatch"
            } else {
                issue
            }
        })?;
    let Record::Ready {
        manifest,
        legacy,
        v2,
    } = checkpoint.record
    else {
        return Err("interrupted");
    };
    if let Some(bytes) = &primary {
        // A readable conflicting manifest may be newer, or from a future
        // version. Even a valid checkpoint cannot authorize downgrading it.
        if serde_json::from_slice::<serde_json::Value>(bytes).is_ok() {
            return Err("historyMismatch");
        }
    }
    let state = State::parse(manifest.as_bytes()).map_err(|_| "invalidCheckpoint")?;
    if !state.pending_copy.is_empty() {
        return Err("interrupted");
    }
    let old = Body::load(path).map_err(|_| "unavailable")?;
    let new = Body::load(&data_path(path)).map_err(|_| "unavailable")?;
    if old.as_ref().map(Body::digest).unwrap_or_default() != legacy
        || new.as_ref().map(Body::digest).unwrap_or_default() != v2
    {
        return Err("historyMismatch");
    }
    state
        .history(old.as_ref(), new.as_ref())
        .map_err(|_| "historyMismatch")?;
    let revision =
        digest(format!("{}:{}", checkpoint.checksum, hash(primary.as_deref())).as_bytes());
    Ok((
        Diagnosis {
            issue,
            paused_folders: state
                .rules
                .values()
                .filter(|r| r.collection == Collection::Paused)
                .count(),
            live_folders: state
                .rules
                .values()
                .filter(|r| r.collection == Collection::LiveOnly)
                .count(),
            protected_folders: state.shared_homes.len()
                + state.rules.values().filter(|r| r.protected).count(),
            can_recover: true,
            revision,
        },
        state,
    ))
}

pub(crate) fn diagnose(path: &Path) -> Diagnosis {
    match candidate(path) {
        Ok((report, _)) => report,
        Err(issue) => Diagnosis {
            issue,
            paused_folders: 0,
            live_folders: 0,
            protected_folders: 0,
            can_recover: false,
            revision: String::new(),
        },
    }
}

pub(crate) fn recover(
    path: &Path,
    revision: &str,
    validate: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let _lock = lock_file(path).map_err(|_| CHANGED)?;
    let stamp = Stamp::read(path);
    validate()?;
    let (report, state) = candidate(path).map_err(|_| CHANGED)?;
    if revision != report.revision {
        return Err(CHANGED.into());
    }
    let primary = state_path(path);
    let damaged = optional(&primary).map_err(|_| INVALID)?;
    let backup = damaged
        .as_ref()
        .map(|bytes| path.with_extension(format!("damaged-{}.json", digest(bytes))));
    const BACKUP_FAILED: &str = "historyBackupFailed";
    if let (Some(bytes), Some(saved)) = (&damaged, &backup) {
        stamp.check(path)?;
        match optional(saved).map_err(|_| BACKUP_FAILED)? {
            Some(old) if old != *bytes => return Err(BACKUP_FAILED.into()),
            Some(_) => {}
            None => crate::persistence::preserve_bytes(saved, bytes, || stamp.check(path))
                .map_err(|_| BACKUP_FAILED)?,
        }
    }
    write_staged_json(&primary, &state, |temp| {
        check(path, Some(&fs::read(temp).map_err(|_| INVALID)?)).map_err(|_| INVALID)?;
        if diagnose(path).revision != revision {
            return Err(CHANGED.into());
        }
        validate()?;
        if let Some(saved) = &backup {
            if optional(saved).map_err(|_| BACKUP_FAILED)? != damaged {
                return Err(BACKUP_FAILED.into());
            }
        }
        stamp.check(path)
    })
    .map_err(|error| {
        if error == BACKUP_FAILED {
            BACKUP_FAILED
        } else {
            CHANGED
        }
    })?;
    read(path).map_err(|_| INVALID)?;
    Ok(())
}

#[cfg(test)]
mod tests;
