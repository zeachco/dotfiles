// The autorouter's overrides file (see config::autorouter_overrides): what the
// `auto` alias and the `auto-*` tiers serve. Two writers share this one
// definition: the TUI's enter menu (the toggles) and the daemon's delete op
// (`forget`, when a model's files go). The autorouter re-reads the file on its
// own cache interval, so a write takes effect within seconds without a restart.
//
// The delete cleanup is the reason this is one module: a deleted model left as
// the auto default, an auto-load exclusion or a tier member would be loaded
// back by the replay, from files that no longer exist.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Overrides {
    /// The model `auto` loads when nothing is resident (and prefers while it
    /// is): the autorouter lets this win over its env default and main.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Models `auto` never picks: the "auto-load" toggle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded: Vec<String>,
    /// Models no `auto-*` tier serves: "removed from auto-lama".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unlisted: Vec<String>,
    /// The models the user starred in the list: display only (the routing
    /// policy never reads it), so the default state of every model is
    /// unfavourited and the ⭐ stays meaningful.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub favorites: Vec<String>,
    /// serve-from pins (remote-los-federation): model id -> server name.
    /// The TUI's "serve from..." menu and `los serve-from` write it; the
    /// request path reads it to pick which box serves an id that more than
    /// one box lists. Absent, or a pin to a server that does not list the
    /// id: the local box wins (the pre-federation default).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub serve_from: BTreeMap<String, String>,
}

pub fn read() -> Overrides {
    std::fs::read_to_string(config::autorouter_overrides())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Atomic (tmp + rename), same rule as the daemon's state files: the autorouter
/// may read at any moment and must never see a half-written intent.
pub fn write(ov: &Overrides) -> Result<(), String> {
    let path = config::autorouter_overrides();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let body = serde_json::to_string_pretty(ov).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(())
}

/// Drop an id from every list of `ov`. Returns true when something changed.
fn forget_in(id: &str, ov: &mut Overrides) -> bool {
    let mut changed = false;
    if ov.default.as_deref() == Some(id) {
        ov.default = None;
        changed = true;
    }
    for list in [&mut ov.excluded, &mut ov.unlisted, &mut ov.favorites] {
        if let Some(pos) = list.iter().position(|x| x == id) {
            list.remove(pos);
            changed = true;
        }
    }
    if ov.serve_from.remove(id).is_some() {
        changed = true;
    }
    changed
}

/// Drop an id from every list of the overrides file; rewrite the file when
/// something changed. Used by the daemon's delete op, so a deleted model
/// cannot stay the auto default, an exclusion or a tier member. Returns true
/// when the file was rewritten.
pub fn forget(id: &str) -> bool {
    let mut ov = read();
    forget_in(id, &mut ov) && write(&ov).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forget_drops_the_id_from_every_list_and_leaves_the_rest() {
        let mut pins = BTreeMap::new();
        pins.insert("m".to_string(), "smallbox".to_string());
        let mut ov = Overrides {
            default: Some("m".into()),
            excluded: vec!["m".into(), "other".into()],
            unlisted: vec!["m".into()],
            favorites: vec!["m".into(), "star".into()],
            serve_from: pins,
        };
        assert!(forget_in("m", &mut ov));
        assert_eq!(ov.default, None);
        assert_eq!(ov.excluded, vec!["other"]);
        assert!(ov.unlisted.is_empty());
        assert_eq!(ov.favorites, vec!["star"]);
        assert!(ov.serve_from.is_empty(), "the pin goes with the model");
        // An id in no list changes nothing.
        assert!(!forget_in("absent", &mut ov));
    }
}
