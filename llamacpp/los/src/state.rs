// Three small files the whole system agrees on:
//
//   state  ~/.local/state/los/resident      the resident ids, replayed after a
//                                            router restart (with the startup profile)
//   cache  ~/.cache/los/resident.tsv        id -> bytes pinned as GTT, measured
//                                            whenever a model is seen resident
//   prefs  ~/.local/state/los/addons.json   the disabled addon names (^P in the
//                                            TUI, `los addon ... off`)
//
// pi's llamacpp-discover.ts reads the cache for its memory gate, so the path is
// part of the interface. All three writes are atomic (tmp + rename): a kill or a
// restart window must never leave a half-written intent behind -- an unreadable
// snapshot would erase the very set the replay is there to preserve.

use std::collections::{BTreeMap, HashSet};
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

// ---- addon preferences ------------------------------------------------------------

/// The disabled addon names: an absent or unreadable file means "nothing
/// disabled", the same forgiving read the resident snapshot uses (a half-written
/// prefs file must not silently re-enable everything). The path-parameterized
/// pair is the real implementation; the wrappers bind the config path, so the
/// tests run on a temp file without touching the environment.
pub fn read_disabled_addons() -> HashSet<String> {
    read_disabled_addons_at(&config::addon_prefs())
}

pub fn read_disabled_addons_at(path: &Path) -> HashSet<String> {
    let Ok(content) = fs::read_to_string(path) else {
        return HashSet::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) else {
        return HashSet::new();
    };
    v.get("disabled")
        .and_then(|d| d.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

pub fn write_disabled_addons(names: &HashSet<String>) {
    write_disabled_addons_at(&config::addon_prefs(), names)
}

/// Sorted on write: the file reads the same every time a set is rewritten, so a
/// diff of two prefs files is a real diff.
pub fn write_disabled_addons_at(path: &Path, names: &HashSet<String>) {
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let mut list: Vec<&String> = names.iter().collect();
    list.sort();
    let v = serde_json::json!({"disabled": list});
    atomic_write(path, &v.to_string());
}

fn atomic_write(path: &Path, content: &str) {
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, content).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "los-addons-prefs-{}-{tag}.json",
            std::process::id()
        ))
    }

    #[test]
    fn a_missing_or_broken_file_reads_as_nothing_disabled() {
        let path = temp_path("missing");
        let _ = fs::remove_file(&path);
        assert!(read_disabled_addons_at(&path).is_empty());
        fs::write(&path, "not json").unwrap();
        assert!(read_disabled_addons_at(&path).is_empty());
        fs::write(&path, r#"{"disabled": "not-a-list"}"#).unwrap();
        assert!(read_disabled_addons_at(&path).is_empty());
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_disabled_set_round_trips() {
        let path = temp_path("roundtrip");
        let _ = fs::remove_file(&path);
        let set: HashSet<String> = ["framework-rgb".into(), "echo".into()]
            .into_iter()
            .collect();
        write_disabled_addons_at(&path, &set);
        assert_eq!(read_disabled_addons_at(&path), set);
        // The empty set round-trips too (every addon re-enabled).
        write_disabled_addons_at(&path, &HashSet::new());
        assert!(read_disabled_addons_at(&path).is_empty());
        fs::remove_file(&path).unwrap();
    }
}
