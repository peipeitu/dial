//! Export one selected account. Never serialize the history, identity key or
//! Snapshot directly: future private fields must not enter the export.
use crate::{
    codex_account_usage::{valid_days, Snapshot},
    persistence::owns_temp,
};
use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

const FAILED: &str = "exportFailed";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Export<'a> {
    fetched_at: String,
    daily_tokens: &'a BTreeMap<String, u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lifetime_tokens: Option<u64>,
}

fn projection(snapshot: &Snapshot) -> Result<Export<'_>, String> {
    let fetched = DateTime::parse_from_rfc3339(&snapshot.fetched_at)
        .map_err(|_| FAILED)?
        .with_timezone(&Utc);
    if !(1..=9999).contains(&fetched.year())
        || !matches!(snapshot.fetched_at.as_bytes().get(10), Some(b'T' | b't'))
        || !valid_days(&snapshot.daily_tokens)
    {
        return Err(FAILED.into());
    }
    Ok(Export {
        fetched_at: fetched.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        daily_tokens: &snapshot.daily_tokens,
        lifetime_tokens: snapshot.lifetime_tokens,
    })
}

pub(super) fn valid(snapshot: &Snapshot) -> bool {
    projection(snapshot).is_ok()
}

pub(crate) fn save(
    directory: &Path,
    snapshot: &Snapshot,
    validate: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let data = projection(snapshot)?;
    if !fs::symlink_metadata(directory).is_ok_and(|meta| meta.is_dir()) {
        return Err(FAILED.into());
    }
    let now = Utc::now().timestamp_nanos_opt().ok_or(FAILED)?;
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("dial-usage-{now}-{seq}.json");
    let temp = directory.join(format!(".{name}.tmp"));
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&temp).map_err(|_| FAILED)?;
    let result = (|| {
        let mut writer = BufWriter::new(&file);
        serde_json::to_writer_pretty(&mut writer, &data).map_err(|_| FAILED)?;
        writer.write_all(b"\n").map_err(|_| FAILED)?;
        writer.flush().map_err(|_| FAILED)?;
        drop(writer);
        file.sync_all().map_err(|_| FAILED)?;
        validate()?;
        if !owns_temp(&file, &temp) {
            return Err(FAILED.to_string());
        }
        // A hard link publishes the complete file only if the destination is
        // absent. Fail closed on volumes that cannot provide this operation.
        fs::hard_link(&temp, directory.join(name)).map_err(|_| FAILED.to_string())
    })();
    if owns_temp(&file, &temp) {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests;
