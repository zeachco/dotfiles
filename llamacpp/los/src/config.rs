// Where everything lives. One decision per knob, same defaults as the bash layer
// this replaces (_llama.sh, _los_menu.sh, los-status), so a machine moves over
// without re-configuring anything.

use std::path::{Path, PathBuf};
use std::time::Duration;

pub fn home() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/root"))
}

pub fn dot_dir() -> PathBuf {
    std::env::var("DOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join("dotfiles"))
}

pub fn is_mac() -> bool {
    cfg!(target_os = "macos")
}

/// The router base URL. Same default as every caller had: http://127.0.0.1:7070.
pub fn router_url() -> String {
    std::env::var("LOS_URL").unwrap_or_else(|_| "http://127.0.0.1:7070".into())
}

/// Control socket. Same path rule as bin/kokoro-serve: LOS_SOCKET wins; else
/// $XDG_RUNTIME_DIR/los.sock; else /tmp/los-<uid>.sock (the uid suffix keeps the
/// /tmp fallback from colliding with another user's daemon).
pub fn socket_path() -> PathBuf {
    if let Ok(p) = std::env::var("LOS_SOCKET") {
        return PathBuf::from(p);
    }
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.is_empty() {
            return Path::new(&dir).join("los.sock");
        }
    }
    PathBuf::from(format!("/tmp/los-{}.sock", uid()))
}

pub fn uid() -> u32 {
    #[cfg(unix)]
    {
        unsafe { libc::getuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// The preset ini each box's router runs with (llamacpp/archlinux/models.ini,
/// llamacpp/osx/osx.ini). `los check` diffs its sections against the live ids.
pub fn preset_ini() -> PathBuf {
    let dir = if is_mac() { "osx" } else { "archlinux" };
    let name = if is_mac() { "osx.ini" } else { "models.ini" };
    dot_dir().join("llamacpp").join(dir).join(name)
}

/// The startup profile: the baseline roles (thinking / classifier / summary) the
/// daemon replays when the router comes up empty. Arch only in practice; the file
/// simply does not exist on the Mac, and a missing profile is a no-op, not an error.
pub fn profile_ini() -> PathBuf {
    dot_dir()
        .join("llamacpp")
        .join("archlinux")
        .join("startup-profile.ini")
}

/// The resident snapshot: what was loaded when the daemon last saw the router.
/// Replays after a router restart, together with the profile.
pub fn state_file() -> PathBuf {
    if let Ok(p) = std::env::var("LOS_STATE_FILE") {
        return PathBuf::from(p);
    }
    let base = std::env::var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".local").join("state"));
    base.join("los").join("resident")
}

/// Measured footprints: id -> bytes pinned as GTT, recorded whenever a model is
/// seen resident. Closer than weights-on-disk (KV + compute buffers included) and
/// what the fits/does-NOT-fit verdict in the TUI is computed from. pi's
/// llamacpp-discover.ts reads this same file for its memory gate.
pub fn cache_file() -> PathBuf {
    if let Ok(p) = std::env::var("LOS_CACHE_FILE") {
        return PathBuf::from(p);
    }
    let base = std::env::var("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".cache"));
    base.join("los").join("resident.tsv")
}

/// The autorouter's overrides file: the los TUI writes it (auto default,
/// auto-load off, out of the auto-* tiers) and the autorouter (llamacpp/shared/
/// autorouter) reads it back, so `los` can steer the `auto` alias without
/// touching the unit's env. AUTOROUTER_OVERRIDES wins; else
/// $XDG_CONFIG_HOME/autorouter/overrides.json.
pub fn autorouter_overrides() -> PathBuf {
    if let Ok(p) = std::env::var("AUTOROUTER_OVERRIDES") {
        return PathBuf::from(p);
    }
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".config"));
    base.join("autorouter").join("overrides.json")
}

/// LOS_RESTORE=0 opts out of the replay entirely (the snapshot still records).
pub fn restore_enabled() -> bool {
    std::env::var("LOS_RESTORE").map(|v| v != "0").unwrap_or(true)
}

/// GiB of GPU memory kept free for the desktop during a replay (LOS_RESTORE_HEADROOM_GIB).
pub fn headroom_gib() -> f64 {
    std::env::var("LOS_RESTORE_HEADROOM_GIB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(16.0)
}

/// Poll interval of the daemon and the TUI's refresh rate (LOS_STATUS_INTERVAL).
pub fn interval() -> Duration {
    let secs: f64 = std::env::var("LOS_STATUS_INTERVAL")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2.0);
    Duration::from_secs_f64(secs.max(0.5))
}

/// The daemon's full-gather heartbeat. The daemon no longer gathers blindly on
/// every interval: the SSE subscription (/models/sse) and the 1 s /slots poll
/// wake it when something changed, and the full observation -- model list, GPU,
/// TTS, metrics, the replay and snapshot checks -- runs on a wake, a slot flip,
/// or this heartbeat (LOS_HEARTBEAT).
pub fn heartbeat() -> Duration {
    let secs: f64 = std::env::var("LOS_HEARTBEAT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10.0);
    Duration::from_secs_f64(secs.max(2.0))
}

/// How many models a marked batch may load at once (LOS_LOAD_PARALLEL). Each model
/// is its own llama-server child, so the router parallelizes loads whether we do or
/// not; this only bounds how many tens-of-GiB pulls race each other for RAM/disk.
pub fn load_parallel() -> usize {
    std::env::var("LOS_LOAD_PARALLEL")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|n: &usize| *n >= 1)
        .unwrap_or(4)
}

/// The router's systemd user unit (Linux). macOS has its own launchd label; the
/// restart action picks the right one at runtime.
pub fn router_unit() -> &'static str {
    "llama-router.service"
}

pub fn launchd_target(unit: &str) -> String {
    format!("gui/{}/com.zeachco.{}", uid(), unit.trim_end_matches(".service"))
}