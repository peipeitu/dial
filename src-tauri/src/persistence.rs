//! Private JSON writes and cooperative locks shared by settings, history and scan caches.
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static SETTINGS_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

// Lock a stable sibling: replacing the JSON file atomically changes its inode.
// Keep the lock file in place. Removing it would let two writers lock different files.
pub(crate) fn lock_file(path: &Path) -> io::Result<fs::File> {
    use std::time::{Duration, Instant};
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = fs::File::options();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(path.with_extension("json.lock"))?;
    let start = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(fs::TryLockError::WouldBlock) if start.elapsed() < Duration::from_millis(200) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn unique_settings_temp_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("settings.json");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = SETTINGS_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);

    path.with_file_name(format!(
        ".{file_name}.{}.{}.{}.tmp",
        std::process::id(),
        nonce,
        counter
    ))
}

// Check the still-open file before linking or removing its temporary name.
pub(crate) fn owns_temp(file: &File, path: &Path) -> bool {
    let (Ok(open), Ok(named)) = (file.metadata(), fs::symlink_metadata(path)) else {
        return false;
    };
    if !named.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        open.dev() == named.dev() && open.ino() == named.ino()
    }
    #[cfg(not(unix))]
    {
        open.created()
            .is_ok_and(|time| named.created().ok() == Some(time))
            && open.len() == named.len()
    }
}

fn replace_settings_file(temp_path: &Path, path: &Path) -> Result<(), String> {
    // Never move the destination out of the way. Readers see either the old
    // or new file, and a failed replacement leaves the original intact.
    fs::rename(temp_path, path).map_err(|error| error.to_string())
}

pub(crate) fn write_json_file<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    write_json_checked(path, value, || Ok(()))
}

// Recheck the caller's context after a possibly long serialization and sync.
// A rejected write leaves the original in place and follows normal temp cleanup.
pub(crate) fn write_json_checked<T: Serialize>(
    path: &Path,
    value: &T,
    before_replace: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    write_staged_json(path, value, |_| before_replace())
}

pub(crate) fn write_staged_json<T: Serialize>(
    path: &Path,
    value: &T,
    before_replace: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    write_json_atomically(
        path,
        None,
        |writer| serde_json::to_writer_pretty(writer, value),
        before_replace,
    )
}

// Machine-only caches can be large. Avoid serializing indentation that every
// subsequent scan would have to load and parse again.
#[cfg(test)]
pub(crate) fn write_compact_json_file<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    write_json_atomically(
        path,
        None,
        |writer| serde_json::to_writer(writer, value),
        |_| Ok(()),
    )
}

#[cfg(test)]
thread_local! {
    // Include intermediate writes replaced within a single transaction.
    pub(crate) static JSON_SYNCS: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

// Scoped to the calling test thread. The checkpoint is opened twice, so
// identify writes by destination and occurrence, not by global timing.
#[cfg(test)]
pub(crate) mod fault {
    use super::*;
    use std::cell::RefCell;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(crate) enum Fault {
        Space,
        Sync,
        Publish,
        ExitAfterPublish,
    }

    thread_local! {
        static PLAN: RefCell<Option<(PathBuf, usize, Fault)>> = const { RefCell::new(None) };
    }

    pub(crate) fn inject<R>(path: &Path, skip: usize, fault: Fault, run: impl FnOnce() -> R) -> R {
        assert!(PLAN.replace(Some((path.to_owned(), skip, fault))).is_none());
        let result = run();
        assert!(PLAN.take().is_none(), "missed fault at {}", path.display());
        result
    }

    pub(super) fn take(path: &Path) -> Option<Fault> {
        PLAN.with_borrow_mut(|plan| {
            let (target, skip, _) = plan.as_mut()?;
            if target != path {
                return None;
            }
            if *skip > 0 {
                *skip -= 1;
                return None;
            }
            plan.take().map(|(_, _, failure)| failure)
        })
    }
}

// Hash exactly the bytes accepted by the file (including the newline).
// Buffer above this adapter to avoid hashing each individual JSON token.
struct JsonSink<'a> {
    file: &'a File,
    hash: Option<&'a mut Sha256>,
    #[cfg(test)]
    remaining: Option<usize>,
}

impl Write for JsonSink<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // First accept a real prefix; all retries (including BufWriter's
        // drop flush) must then fail without consuming additional bytes.
        #[cfg(test)]
        let bytes = match self.remaining.as_mut() {
            Some(0) => return Err(io::ErrorKind::StorageFull.into()),
            Some(limit) => &bytes[..bytes.len().min(std::mem::take(limit))],
            None => bytes,
        };
        let n = self.file.write(bytes)?;
        if let Some(hash) = &mut self.hash {
            hash.update(&bytes[..n]);
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

pub(crate) fn write_history_checked<T: Serialize>(
    path: &Path,
    value: &T,
    before_replace: impl FnOnce() -> Result<(), String>,
) -> Result<String, String> {
    let mut hash = Sha256::new();
    write_json_atomically(
        path,
        Some(&mut hash),
        |writer| serde_json::to_writer(writer, value),
        |_| before_replace(),
    )?;
    Ok(format!("{:x}", hash.finalize()))
}

fn write_json_atomically(
    path: &Path,
    hash: Option<&mut Sha256>,
    serialize: impl FnOnce(&mut io::BufWriter<JsonSink<'_>>) -> serde_json::Result<()>,
    before_replace: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    write_staged(
        path,
        hash,
        |writer| {
            serialize(writer).map_err(|error| error.to_string())?;
            writer.write_all(b"\n").map_err(|error| error.to_string())
        },
        before_replace,
        Publish::Replace,
    )
}

// Damaged state bytes must be preserved verbatim. A truncated backup at
// its final name would block all future attempts to restore the primary.
pub(crate) fn preserve_bytes(
    path: &Path,
    bytes: &[u8],
    validate: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    write_staged(
        path,
        None,
        |writer| writer.write_all(bytes).map_err(|error| error.to_string()),
        |_| validate(),
        Publish::Create,
    )
}

#[derive(PartialEq)]
enum Publish {
    Replace,
    Create,
}

fn write_staged(
    path: &Path,
    hash: Option<&mut Sha256>,
    write: impl FnOnce(&mut io::BufWriter<JsonSink<'_>>) -> Result<(), String>,
    before_replace: impl FnOnce(&Path) -> Result<(), String>,
    publish: Publish,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }

    let temp_path = unique_settings_temp_path(path);
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Replacements deny renames until validation completes. Allow
        // linking and unlinking a backup while its owner handle stays open.
        const FILE_SHARE_READ: u32 = 1;
        const FILE_SHARE_DELETE: u32 = 4;
        options.share_mode(match publish {
            Publish::Replace => FILE_SHARE_READ,
            Publish::Create => FILE_SHARE_READ | FILE_SHARE_DELETE,
        });
    }
    let file = options
        .open(&temp_path)
        .map_err(|error| error.to_string())?;
    #[cfg(test)]
    let failure = fault::take(path);
    let write_result = (|| -> Result<(), String> {
        let mut writer = io::BufWriter::new(JsonSink {
            file: &file,
            hash,
            #[cfg(test)]
            remaining: (failure == Some(fault::Fault::Space)).then_some(1),
        });
        write(&mut writer)?;
        writer.flush().map_err(|error| error.to_string())?;
        drop(writer);
        #[cfg(test)]
        if failure == Some(fault::Fault::Sync) {
            return Err(io::Error::from(io::ErrorKind::StorageFull).to_string());
        }
        file.sync_all().map_err(|error| error.to_string())?;
        #[cfg(test)]
        JSON_SYNCS.with(|counter| {
            let (count, total) = counter.get();
            counter.set((count + 1, total + file.metadata().unwrap().len()));
        });
        before_replace(&temp_path)
    })();

    // Validation can include other writes and take time. A replacement at
    // this name must neither become the published JSON nor be cleaned up.
    if !owns_temp(&file, &temp_path) {
        return Err("Staged file changed during validation.".into());
    }
    #[cfg(test)]
    let write_result = write_result.and_then(|()| match failure {
        Some(fault::Fault::Publish) => {
            Err(io::Error::from(io::ErrorKind::PermissionDenied).to_string())
        }
        _ => Ok(()),
    });
    if publish == Publish::Create {
        let result =
            write_result.and_then(|()| fs::hard_link(&temp_path, path).map_err(|e| e.to_string()));
        if owns_temp(&file, &temp_path) {
            let _ = fs::remove_file(&temp_path);
        }
        return result;
    }
    #[cfg(windows)]
    drop(file);
    let result = write_result.and_then(|()| replace_settings_file(&temp_path, path));
    #[cfg(test)]
    if result.is_ok() && failure == Some(fault::Fault::ExitAfterPublish) {
        std::process::exit(88);
    }
    if result.is_err() {
        #[cfg(unix)]
        if !owns_temp(&file, &temp_path) {
            return result;
        }
        let _ = fs::remove_file(&temp_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::temp_jsonl_path;
    use serde_json::json;
    #[test]
    fn failed_guard_after_sync_preserves_old_bytes_and_removes_only_the_temporary_file() {
        let path = temp_jsonl_path("history.json");
        let parent = path.parent().unwrap();
        fs::write(&path, b"old history").unwrap();
        let result = write_json_checked(&path, &json!({"value":123}), || {
            assert_eq!(fs::read_dir(parent).unwrap().count(), 2);
            assert_eq!(fs::read(&path).unwrap(), b"old history");
            Err("context changed".into())
        });
        assert_eq!(result.unwrap_err(), "context changed");
        assert_eq!(fs::read(&path).unwrap(), b"old history");
        assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
        fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn backup_racing_a_new_destination_never_replaces_it() {
        let path = temp_jsonl_path("damaged.json");
        let parent = path.parent().unwrap();
        let result = preserve_bytes(&path, b"broken", || {
            assert!(!path.exists());
            fs::write(&path, b"another writer").unwrap();
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"another writer");
        assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
        fs::remove_dir_all(parent).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn replaced_stage_is_neither_published_nor_deleted() {
        for reject in [false, true] {
            let path = temp_jsonl_path("原始 文件.json");
            let parent = path.parent().unwrap();
            fs::write(&path, b"original").unwrap();
            let mut other = PathBuf::new();
            let result = write_staged_json(&path, &json!({"value": 1}), |stage| {
                fs::remove_file(stage).unwrap();
                fs::write(stage, b"another writer").unwrap();
                other = stage.to_owned();
                if reject {
                    Err("rejected".into())
                } else {
                    Ok(())
                }
            });
            assert!(result.is_err());
            assert_eq!(fs::read(&path).unwrap(), b"original");
            assert_eq!(fs::read(&other).unwrap(), b"another writer");
            fs::remove_dir_all(parent).unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn stage_is_readable_but_cannot_be_replaced_before_validation() {
        let path = temp_jsonl_path("原始 文件.json");
        fs::write(&path, b"original").unwrap();
        let data = json!({"value":1});
        write_staged_json(&path, &data, |stage| {
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&fs::read(stage).unwrap()).unwrap(),
                data
            );
            assert!(fs::remove_file(stage).is_err());
            assert!(fs::write(stage, b"another writer").is_err());
            Ok(())
        })
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
            data
        );
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn busy_destination_preserves_old_bytes_and_cleans_stage_until_retry() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = temp_jsonl_path("状态 历史.json");
        let parent = path.parent().unwrap();
        fs::write(&path, b"original").unwrap();
        let reader = File::options()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        let data = json!({"value":1});
        assert!(write_json_file(&path, &data).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
        drop(reader);
        write_json_file(&path, &data).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
            data
        );
        fs::remove_dir_all(parent).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn new_history_and_cache_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_jsonl_path("history.json");
        write_json_file(&path, &json!({"sample":1})).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
    #[test]
    fn unique_settings_temp_path_avoids_reusing_same_name() {
        let settings_file = temp_jsonl_path("settings.json");
        let first = unique_settings_temp_path(&settings_file);
        let second = unique_settings_temp_path(&settings_file);

        assert_ne!(first, second);
        assert_eq!(first.parent(), settings_file.parent());
        assert_eq!(second.parent(), settings_file.parent());

        let _ = fs::remove_dir_all(settings_file.parent().unwrap());
    }
    #[test]
    fn replace_settings_file_overwrites_existing_file() {
        let settings_file = temp_jsonl_path("settings.json");
        let temp_file = unique_settings_temp_path(&settings_file);
        fs::write(&settings_file, "old").expect("old settings should be written");
        fs::write(&temp_file, "new").expect("new settings should be written");

        replace_settings_file(&temp_file, &settings_file).expect("settings should be replaced");

        assert_eq!(
            fs::read_to_string(&settings_file).expect("settings should be readable"),
            "new"
        );
        assert!(!temp_file.exists());

        let _ = fs::remove_dir_all(settings_file.parent().unwrap());
    }
}
