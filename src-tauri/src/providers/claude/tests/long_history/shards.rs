// Storage-only comparison. Keep the same typed payloads and atomic writer on both
// sides. Excludes fingerprints, ingestion, locks, directory sync and reclamation.
use super::*;
use crate::persistence::write_compact_json_file;
use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    thread,
};

const SHARDS: usize = 64;
type Logs = BTreeMap<String, ClaudeLog>;

fn bucket(key: &str) -> usize {
    // Only needs to be stable for this experiment, not across Rust versions.
    let mut hash = DefaultHasher::new();
    key.hash(&mut hash);
    hash.finish() as usize % SHARDS
}

fn decode(path: &Path) -> Logs {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn read_shards(dir: &Path, workers: usize) -> Logs {
    let manifest: Vec<String> =
        serde_json::from_str(&fs::read_to_string(dir.join("manifest")).unwrap()).unwrap();
    let read = |names: &[String]| {
        names
            .iter()
            .flat_map(|name| decode(&dir.join(name)))
            .collect::<Logs>()
    };
    if workers == 1 {
        return read(&manifest);
    }
    thread::scope(|scope| {
        let handles: Vec<_> = manifest
            .chunks(SHARDS / workers)
            .map(|names| scope.spawn(move || read(names)))
            .collect();
        handles
            .into_iter()
            .flat_map(|job| job.join().unwrap())
            .collect()
    })
}

#[test]
#[ignore = "synthetic JSON storage comparison, independent of the live cache"]
fn compare_json_shards() {
    let history = History::generate();
    let dir = &history.0;
    let whole = dir.join("whole.json");
    let manifest_path = dir.join("manifest");
    let mut manifest = vec![String::new(); SHARDS];
    let key = |path: &Path| {
        path.strip_prefix(dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/")
    };
    let mut logs: Logs = scan_all_candidate_files(&dir.join("projects"), is_claude_session_file)
        .unwrap()
        .into_iter()
        .map(|p| (key(&p), read_claude_log(&p).unwrap()))
        .collect();
    let mut previous = Vec::new();

    for stage in ["initial", "incremental"] {
        let mut dirty = [stage == "initial"; SHARDS];
        let mut changed_bytes = 0;
        if stage == "incremental" {
            history.change();
            for slot in [0, 1, 6] {
                let path = history.path(DAYS - 1, slot, 0);
                let name = key(&path);
                dirty[bucket(&name)] = true;
                if path.exists() {
                    let log = read_claude_log(&path).unwrap();
                    changed_bytes += serde_json::to_vec(&log).unwrap().len();
                    logs.insert(name, log);
                } else {
                    logs.remove(&name).unwrap();
                }
            }
        }
        assert_eq!(logs.len(), DAYS * (SESSION_SIZES.len() + 1));
        let start = Instant::now();
        write_compact_json_file(&whole, &logs).unwrap();
        let whole_ms = start.elapsed().as_millis();
        let whole_bytes = fs::metadata(&whole).unwrap().len();
        let start = Instant::now();
        let mut parts = vec![BTreeMap::new(); SHARDS];
        for (name, log) in &logs {
            let index = bucket(name);
            if dirty[index] {
                parts[index].insert(name, log);
            }
        }
        for (index, part) in parts.iter().enumerate().filter(|(i, _)| dirty[*i]) {
            manifest[index] = format!("{stage}-{index}.json");
            write_compact_json_file(&dir.join(&manifest[index]), part).unwrap();
        }
        let staged = start.elapsed();
        // A stop before publishing the new manifest must leave the old data readable.
        if stage == "incremental" {
            assert!(serde_json::to_vec(&read_shards(dir, 1)).unwrap() == previous);
        }
        let start = Instant::now();
        write_compact_json_file(&manifest_path, &manifest).unwrap();
        let shard_ms = (staged + start.elapsed()).as_millis();
        let touched = manifest.iter().enumerate().filter(|(i, _)| dirty[*i]);
        let writes = touched.clone().count() + 1;
        let shard_bytes = fs::metadata(&manifest_path).unwrap().len()
            + touched
                .map(|(_, name)| fs::metadata(dir.join(name)).unwrap().len())
                .sum::<u64>();
        eprintln!("json stage={stage} changed_payload_bytes={changed_bytes} whole_ms={whole_ms} whole_bytes={whole_bytes} shard_ms={shard_ms} shard_bytes={shard_bytes} shard_writes={writes}");
        previous = serde_json::to_vec(&logs).unwrap();
        for (files, workers) in [(1, 1), (SHARDS, 1), (SHARDS, 4)] {
            let start = Instant::now();
            let loaded = if files == 1 {
                decode(&whole)
            } else {
                read_shards(dir, workers)
            };
            eprintln!(
                "json stage={stage} files={files} workers={workers} hot_read_ms={}",
                start.elapsed().as_millis()
            );
            assert!(serde_json::to_vec(&loaded).unwrap() == previous);
        }
    }
}
