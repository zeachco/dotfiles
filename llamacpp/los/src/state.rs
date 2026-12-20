// Two small files the whole system agrees on:
//
//   state  ~/.local/state/los/resident      the resident ids, replayed after a
//                                            router restart (with the startup profile)
//   cache  ~/.cache/los/resident.tsv        id -> bytes pinned as GTT, measured
//                                            whenever a model is seen resident
//
// pi's llamacpp-discover.ts reads the cache for its memory gate, so the path is
// part of the interface. Both writes are atomic (tmp + rename): a kill or a
// restart window must never leave a half-written intent behind -- an unreadable
// snapshot would erase the very set the replay is there to preserve.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::config;

// ---- measured footprint cache ------------------------------------------------

pub fn read_measured() -> BTreeMap<String, u64> {
    let mut map = BTreeMap::new();
    let Ok(content) = fs::read_to_string(config::cache_file()) else {
        return map;
    };
    for line in content.lines() {
        let Some((k, v)) = line.split_once('\t') else {
            continue;
        };
        if let Ok(bytes) = v.trim().parse::<u64>() {
            map.insert(k.to_string(), bytes);
        }
    }
    map
}

pub fn write_measured(map: &BTreeMap<String, u64>) {
    let path = config::cache_file();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let mut out = String::new();
    for (k, v) in map {
        out.push_str(k);
        out.push('\t');
        out.push_str(&v.to_string());
        out.push('\n');
    }
    atomic_write(&path, &out);
}

// ---- resident snapshot -------------------------------------------------------

/// The recorded resident ids. None when the file cannot be read (no snapshot
/// yet, or unreadable -- both mean "nothing to replay"); Some(empty) when the
/// snapshot exists and is empty (everything was drained).
pub fn read_snapshot() -> Option<Vec<String>> {
    let content = fs::read_to_string(config::state_file()).ok()?;
    Some(
        content
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
    )
}

pub fn write_snapshot(ids: &[String]) {
    let path = config::state_file();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let mut content = ids.join("\n");
    if !ids.is_empty() {
        content.push('\n');
    }
    atomic_write(&path, &content);
}

fn atomic_write(path: &Path, content: &str) {
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, content).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}
