// Where everything lives. One decision per knob, same defaults as the bash layer
// this replaced (the old _llama.sh verbs, _los_menu.sh and los-status), so a machine
// moves over without re-configuring anything.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// Read an env var, parse it, or fall back to the default. The pattern every
/// numeric knob in this file follows; one definition so the parse-and-fallback
/// shape never drifts.
fn env_or<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Read an env var as a Duration in seconds, clamped to a minimum. The two
/// timing knobs (interval, heartbeat) share this shape.
fn env_duration(name: &str, default_secs: f64, min_secs: f64) -> Duration {
    Duration::from_secs_f64(env_or(name, default_secs).max(min_secs))
}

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

/// Termux on Android. $PREFIX points inside the Termux container
/// (/data/data/com.termux/files/usr), which no other supported box sets.
pub fn is_termux() -> bool {
    std::env::var("PREFIX")
        .map(|p| p.contains("com.termux"))
        .unwrap_or(false)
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
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR")
        && !dir.is_empty()
    {
        return Path::new(&dir).join("los.sock");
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

/// The platform's llamacpp subdirectory: osx on the Mac, termux on the phone,
/// archlinux everywhere else (the desktop is the default box).
fn platform_dir() -> &'static str {
    if is_mac() {
        "osx"
    } else if is_termux() {
        "termux"
    } else {
        "archlinux"
    }
}

/// The preset ini each box's router runs with (llamacpp/archlinux/models.ini,
/// llamacpp/osx/osx.ini, llamacpp/termux/models.ini). `los check` diffs its
/// sections against the live ids.
pub fn preset_ini() -> PathBuf {
    let name = if is_mac() { "osx.ini" } else { "models.ini" };
    dot_dir().join("llamacpp").join(platform_dir()).join(name)
}

/// Remove a model's section from the preset ini: the `[id]` header and its
/// key lines, up to the next section. The router lists EVERY section even with
/// no file on disk, so a deleted model's section must go with it or the id
/// stays served. The comment lines above the header stay: they may banner a
/// block of sections, not just this one. Atomic (tmp + rename): the router may
/// rescan at any moment and must never read a half-written ini. Returns true
/// when a section was found and removed.
pub fn remove_preset_section(id: &str) -> Result<bool, String> {
    remove_preset_section_in(&preset_ini(), id)
}

fn remove_preset_section_in(path: &Path, id: &str) -> Result<bool, String> {
    let content = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let header = format!("[{id}]");
    let lines: Vec<&str> = content.lines().collect();
    let Some(start) = lines.iter().position(|l| l.trim() == header.as_str()) else {
        return Ok(false);
    };
    let next_header = lines[start + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map(|p| start + 1 + p)
        .unwrap_or(lines.len());
    // The comment run directly above the next header introduces THAT section,
    // so it stays: walk back over it and cut from the header to the run. A
    // blank line ends the run (the 2026-12-18 gpt-oss removal cut to the next
    // header instead and ate the following section's comment block).
    let mut cut = next_header;
    while cut > start + 1 {
        let l = lines[cut - 1].trim();
        if l.starts_with(';') {
            cut -= 1;
        } else {
            break;
        }
    }
    let mut out: Vec<&str> = Vec::with_capacity(lines.len().saturating_sub(cut - start));
    out.extend_from_slice(&lines[..start]);
    out.extend_from_slice(&lines[cut..]);
    let mut body = out.join("\n");
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
    }
    let tmp = path.with_extension("ini.tmp");
    std::fs::write(&tmp, &body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Write one model's preset section (the `[id]` header plus its keys, with
/// the comment block directly above it) into the preset ini: replace an
/// existing section in place, or append a new one. Atomic (tmp + rename) for
/// the same reason `remove_preset_section` is: the router may rescan at any
/// moment. Returns true when an existing section was replaced.
pub fn write_preset_section(id: &str, section: &str) -> Result<bool, String> {
    write_preset_section_in(&preset_ini(), id, section)
}

fn write_preset_section_in(path: &Path, id: &str, section: &str) -> Result<bool, String> {
    let content = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let header = format!("[{id}]");
    let body: Vec<&str> = section.trim_end().lines().collect();
    let lines: Vec<&str> = content.lines().collect();
    let text = if let Some(start) = lines.iter().position(|l| l.trim() == header.as_str()) {
        // The section runs to the next header, minus the comment run that
        // introduces that next header (the remove rule). The old section's
        // own comment run directly above its header goes with it, so a
        // rewritten preset never keeps the previous explanation.
        let next_header = lines[start + 1..]
            .iter()
            .position(|l| l.trim_start().starts_with('['))
            .map(|p| start + 1 + p)
            .unwrap_or(lines.len());
        let mut cut = next_header;
        while cut > start + 1 && lines[cut - 1].trim().starts_with(';') {
            cut -= 1;
        }
        let mut begin = start;
        while begin > 0 && lines[begin - 1].trim().starts_with(';') {
            begin -= 1;
        }
        let mut out: Vec<String> = lines[..begin].iter().map(|s| s.to_string()).collect();
        while out.last().map(|l| l.trim().is_empty()).unwrap_or(false) {
            out.pop();
        }
        if !out.is_empty() {
            out.push(String::new());
        }
        out.extend(body.iter().map(|s| s.to_string()));
        let rest: Vec<&str> = lines[cut..]
            .iter()
            .skip_while(|l| l.trim().is_empty())
            .copied()
            .collect();
        if !rest.is_empty() {
            out.push(String::new());
            out.extend(rest.iter().map(|s| s.to_string()));
        }
        out.join("\n") + "\n"
    } else {
        let mut s = content.trim_end().to_string();
        if !s.is_empty() {
            s.push_str("\n\n");
        }
        s.push_str(section.trim_end());
        s.push('\n');
        s
    };
    let tmp = path.with_extension("ini.tmp");
    std::fs::write(&tmp, &text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(lines.iter().any(|l| l.trim() == header.as_str()))
}

/// The startup profile: the baseline roles (thinking / classifier / summary) the
/// daemon replays when the router comes up empty. Arch only in practice; the file
/// simply does not exist on the Mac or the phone, and a missing profile is a
/// no-op, not an error.
pub fn profile_ini() -> PathBuf {
    dot_dir()
        .join("llamacpp")
        .join(platform_dir())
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

/// The addon preferences: the disabled set the TUI's plugins popup (^P) and
/// `los addon <name> on|off` toggle, so a disable survives a daemon restart.
/// JSON in the same XDG state directory as the resident snapshot;
/// LOS_ADDON_PREFS wins for tests and isolated daemons. See state.rs.
pub fn addon_prefs() -> PathBuf {
    if let Ok(p) = std::env::var("LOS_ADDON_PREFS") {
        return PathBuf::from(p);
    }
    let base = std::env::var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".local").join("state"));
    base.join("los").join("addons.json")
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

/// The remote-los list: the other los servers this box federates with
/// (specs/todo remote-los-federation). $XDG_CONFIG_HOME/los/remotes.json;
/// LOS_REMOTES_FILE wins for tests. See remotes.rs.
pub fn remotes_file() -> PathBuf {
    if let Ok(p) = std::env::var("LOS_REMOTES_FILE") {
        return PathBuf::from(p);
    }
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".config"));
    base.join("los").join("remotes.json")
}

/// The local box's name in the federated pool: the label a serve-from pin and
/// the TUI use for THIS box, and what a remote's /v1/peers `name` is compared
/// against. LOS_LOCAL_NAME wins; else the hostname; else "local". The literal
/// "local" is always accepted as a pin for the local box whatever this is.
pub fn local_name() -> String {
    if let Ok(n) = std::env::var("LOS_LOCAL_NAME") {
        let n = n.trim().to_string();
        if !n.is_empty() {
            return n;
        }
    }
    hostname().unwrap_or_else(|| "local".into())
}

/// The machine's hostname (uname), for local_name and the TUI. None when the
/// platform refuses to say.
fn hostname() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buf = [0 as libc::c_char; 256];
        let res = unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len() as libc::size_t) };
        if res == 0 {
            let bytes: Vec<u8> = buf
                .iter()
                .take_while(|&&c| c != 0)
                .map(|&c| c as u8)
                .collect();
            let s = String::from_utf8_lossy(&bytes).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.trim().is_empty())
}

/// LOS_RESTORE=0 opts out of the replay entirely (the snapshot still records).
pub fn restore_enabled() -> bool {
    std::env::var("LOS_RESTORE")
        .map(|v| v != "0")
        .unwrap_or(true)
}

/// GiB of GPU memory kept free for the desktop during a replay (LOS_RESTORE_HEADROOM_GIB).
pub fn headroom_gib() -> f64 {
    env_or("LOS_RESTORE_HEADROOM_GIB", 16.0)
}

/// Poll interval of the daemon and the TUI's refresh rate (LOS_STATUS_INTERVAL).
pub fn interval() -> Duration {
    env_duration("LOS_STATUS_INTERVAL", 2.0, 0.5)
}

/// The daemon's full-gather heartbeat. The daemon no longer gathers blindly on
/// every interval: the SSE subscription (/models/sse) and the 1 s /slots poll
/// wake it when something changed, and the full observation -- model list, GPU,
/// TTS, metrics, the replay and snapshot checks -- runs on a wake, a slot flip,
/// or this heartbeat (LOS_HEARTBEAT).
pub fn heartbeat() -> Duration {
    env_duration("LOS_HEARTBEAT", 10.0, 2.0)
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

// ---- the request path (:7080, the old node autorouter's port) --------------------
//
// The daemon doubles as the HTTP front for every request: `auto` and the
// auto-* tiers resolve here, every request is logged to the daemon's journal,
// and the slot leases live here. The env names are the autorouter's own, so a
// unit that set them keeps working unchanged; the defaults match the ones the
// node autorouter shipped with. See specs/los.md "The request path".

/// The proxy's bind host: AUTOROUTER_HOST, else loopback. The Linux unit sets
/// `::` (dual-stack) so the alias is the LAN endpoint; a bare `los daemon`
/// keeps the loopback default.
pub fn proxy_host() -> String {
    std::env::var("AUTOROUTER_HOST").unwrap_or_else(|_| "127.0.0.1".into())
}

/// The proxy port: AUTOROUTER_PORT, else 7080. 0 turns the request path off
/// (the daemon then only watches the router, the old shape).
pub fn proxy_port() -> u16 {
    env_or("AUTOROUTER_PORT", 7080)
}

/// What `auto` loads when nothing is resident: AUTOROUTER_DEFAULT, else the
/// box's main model. Same default the node autorouter shipped with.
pub fn auto_default() -> String {
    std::env::var("AUTOROUTER_DEFAULT").unwrap_or_else(|_| "Qwen4-35B-A3B-Q4_K_M".into())
}

/// What `auto` prefers while resident: AUTOROUTER_MAIN, else the default above.
pub fn auto_main() -> String {
    std::env::var("AUTOROUTER_MAIN").unwrap_or_else(|_| auto_default())
}

/// The fast sibling `auto` falls back to under memory pressure: AUTOROUTER_FAST.
pub fn auto_fast() -> String {
    std::env::var("AUTOROUTER_FAST").unwrap_or_else(|_| auto_default())
}

/// Free-GTT GiB at which `auto` stays on the main model (below it, the fast
/// sibling): AUTOROUTER_SWITCH_GIB, else 48.
pub fn switch_gib() -> f64 {
    env_or("AUTOROUTER_SWITCH_GIB", 48.0)
}

/// The auto-* tiers: AUTOROUTER_TIER_<NAME>="a,b,c" (preference order) replaces
/// a default tier; an empty value removes it. The defaults are the ones the
/// node autorouter shipped with (the Mac's plist overrides them per box).
pub fn tiers() -> Vec<(String, Vec<String>)> {
    let mut tiers: Vec<(String, Vec<String>)> = vec![
        ("auto-small".into(), vec!["gemma-4-E2B-it-GGUF".into()]),
        (
            "auto-fast".into(),
            vec![
                "GLM-4.7-Flash-UD-Q4_K_XL".into(),
                "Qwen4-35B-A3B-Q4_K_M".into(),
            ],
        ),
        (
            "auto-smart".into(),
            vec![
                "Qwen4-35B-A3B-Q4_K_M".into(),
                "Qwen4-35B-A3B-Q8_0".into(),
                "DeepSeek-V4-Flash-chat-v2".into(),
            ],
        ),
    ];
    for (key, value) in std::env::vars() {
        let Some(name) = key.strip_prefix("AUTOROUTER_TIER_") else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let alias = format!("auto-{}", name.to_lowercase().replace('_', "-"));
        let ids: Vec<String> = value
            .split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect();
        if ids.is_empty() {
            tiers.retain(|(a, _)| *a != alias);
        } else if let Some(t) = tiers.iter_mut().find(|(a, _)| *a == alias) {
            t.1 = ids;
        } else {
            tiers.push((alias, ids));
        }
    }
    tiers
}

/// Slot leases: one slot is held back for the session driving the work and for
/// a human who opens a pane: AUTOROUTER_SLOT_HEADROOM, else 1.
pub fn slot_headroom() -> usize {
    env_or("AUTOROUTER_SLOT_HEADROOM", 1)
}

/// A client-asked lease TTL inside [15 s, 10 min], else the default 90 s:
/// AUTOROUTER_SLOT_TTL_MS.
pub fn lease_ttl_ms(asked: Option<f64>) -> u64 {
    const MIN: f64 = 15_000.0;
    const MAX: f64 = 600_000.0;
    // A garbage env value (NaN, inf, unparseable) falls back to the default,
    // same as a non-finite asked ttl below.
    let default = std::env::var("AUTOROUTER_SLOT_TTL_MS")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(MIN, MAX))
        .unwrap_or(90_000.0);
    match asked {
        Some(v) if v.is_finite() && (MIN..=MAX).contains(&v) => v as u64,
        _ => default as u64,
    }
}

/// How the arbiter counts usage: AUTOROUTER_SLOT_ACCOUNT="lease+busy" takes
/// the larger of the two (conservative), else leases only.
pub fn slots_account_lease_busy() -> bool {
    std::env::var("AUTOROUTER_SLOT_ACCOUNT").as_deref() == Ok("lease+busy")
}

// ---- the overflow to the cloud (issue #9) -----------------------------------------
//
// When the resolved local target has every slot busy in llama.cpp, the chat
// request would queue there; instead it is forwarded to a cloud model. The
// model is hardcoded (issue #9: no routing table yet); only the base URL is
// configurable, so tests can point at a fake local server.

/// The overflow model: openrouter/auto, hardcoded per the issue.
pub fn overflow_model() -> &'static str {
    "openrouter/auto"
}

/// The overflow base URL: AUTOROUTER_OVERFLOW_URL, else OpenRouter's API.
/// The model stays hardcoded; the base is configurable only so the tests can
/// point the request at a fake local server.
pub fn overflow_base() -> String {
    std::env::var("AUTOROUTER_OVERFLOW_URL")
        .unwrap_or_else(|_| "https://openrouter.ai/api/v1".into())
}

/// The overflow key: OPENROUTER_API_KEY, else AUTOROUTER_OVERFLOW_KEY. Trimmed;
/// None when unset or empty. No key means overflow is inert: the request path
/// behaves exactly as before.
pub fn overflow_key() -> Option<String> {
    for name in ["OPENROUTER_API_KEY", "AUTOROUTER_OVERFLOW_KEY"] {
        if let Ok(v) = std::env::var(name) {
            let v = v.trim().to_string();
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

/// The escape hatch: AUTOROUTER_OVERFLOW=0 turns overflow off entirely.
/// Default on; the key is the real gate (no key => inert).
pub fn overflow_enabled() -> bool {
    std::env::var("AUTOROUTER_OVERFLOW").as_deref() != Ok("0")
}

/// The router's systemd user unit (Linux). macOS has its own launchd label; the
/// restart action picks the right one at runtime.
pub fn router_unit() -> &'static str {
    "llama-router.service"
}

/// The los daemon's own unit -- the TUI's ^u restarts it after a rebuild.
pub fn los_unit() -> &'static str {
    "los.service"
}

pub fn launchd_target(unit: &str) -> String {
    format!(
        "gui/{}/com.zeachco.{}",
        uid(),
        unit.trim_end_matches(".service")
    )
}

/// Restart a service unit: the systemd user unit on Linux, the launchd target
/// on macOS. `los restart`, the daemon's restart op and the TUI's ^u all go
/// through here, so the platform switch lives in exactly one place.
pub fn restart_service(unit: &str) -> Result<(), String> {
    if is_mac() {
        let target = launchd_target(unit);
        let status = std::process::Command::new("launchctl")
            .args(["kickstart", "-k", &target])
            .status()
            .map_err(|e| format!("launchctl: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("launchctl kickstart -k {target} failed"))
        }
    } else {
        let status = std::process::Command::new("systemctl")
            .args(["--user", "restart", unit])
            .status()
            .map_err(|e| format!("systemctl: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("systemctl --user restart {unit} failed"))
        }
    }
}

/// Stop a service unit: the systemd user unit on Linux, the launchd agent on
/// macOS. `launchctl bootout` on a label that was never loaded exits 113
/// ("Could not find specified service") -- for a stop that means "already
/// stopped", so it counts as success, not a failure.
pub fn stop_service(unit: &str) -> Result<(), String> {
    if is_mac() {
        let target = launchd_target(unit);
        let out = std::process::Command::new("launchctl")
            .args(["bootout", &target])
            .output()
            .map_err(|e| format!("launchctl: {e}"))?;
        match out.status.code() {
            Some(0) | Some(113) => Ok(()),
            _ => Err(format!("launchctl bootout {target} failed")),
        }
    } else {
        let status = std::process::Command::new("systemctl")
            .args(["--user", "stop", unit])
            .status()
            .map_err(|e| format!("systemctl: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("systemctl --user stop {unit} failed"))
        }
    }
}

/// Start a stopped service unit: the systemd user unit on Linux, the launchd
/// agent on macOS. `bootstrap` reads the installed plist from disk; a job that
/// is already loaded is already running, which for a start is a success.
pub fn start_service(unit: &str) -> Result<(), String> {
    if is_mac() {
        let target = launchd_target(unit);
        // The label is the part after the last '/', the plist carries it.
        let label = target.rsplit('/').next().unwrap_or(unit);
        let plist = home()
            .join("Library/LaunchAgents")
            .join(format!("{label}.plist"));
        if !plist.exists() {
            return Err(format!("no launchd agent at {}", plist.display()));
        }
        let domain = format!("gui/{}", uid());
        let out = std::process::Command::new("launchctl")
            .args(["bootstrap", &domain, &plist.to_string_lossy()])
            .output()
            .map_err(|e| format!("launchctl: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        // Bootstrap fails when the job is already loaded: for a start that
        // means it is already running, so it is a success, not a failure.
        let stderr = String::from_utf8_lossy(&out.stderr).to_lowercase();
        if stderr.contains("already") || stderr.contains("input/output error") {
            return Ok(());
        }
        Err(format!(
            "launchctl bootstrap {} failed: {}",
            plist.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    } else {
        let status = std::process::Command::new("systemctl")
            .args(["--user", "start", unit])
            .status()
            .map_err(|e| format!("systemctl: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("systemctl --user start {unit} failed"))
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_preset_section_takes_the_header_and_its_keys_only() {
        let dir = std::env::temp_dir().join(format!("los-ini-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("models.ini");
        std::fs::write(
            &path,
            "; a banner comment\n\
             [*]\n\
             ngl = 999\n\
             \n\
             [gone-model]\n\
             c = 32768\n\
             np = 2\n\
             ; note inside the gone section\n\
             \n\
             [kept-model]\n\
             ; comment introducing the kept section\n\
             c = 8192\n",
        )
        .unwrap();
        assert!(remove_preset_section_in(&path, "gone-model").unwrap());
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(!after.contains("[gone-model]"), "{after}");
        assert!(!after.contains("c = 32768"), "{after}");
        // The gone section's inner note goes with it.
        assert!(!after.contains("note inside the gone section"), "{after}");
        // The banner, the [*] section, and the kept section's introducing
        // comment survive: the run above the next header introduces THAT
        // section, so the surgery never touches it.
        assert!(after.contains("[*]"), "{after}");
        assert!(after.contains("[kept-model]"), "{after}");
        assert!(
            after.contains("; comment introducing the kept section"),
            "{after}"
        );
        assert!(after.contains("c = 8192"), "{after}");
        // An id with no section: unchanged, and not an error.
        assert!(!remove_preset_section_in(&path, "absent").unwrap());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn remove_preset_section_handles_a_trailing_section() {
        let dir = std::env::temp_dir().join(format!("los-ini-end-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("models.ini");
        std::fs::write(&path, "[first]\nc = 1\n[last]\nc = 2").unwrap();
        assert!(remove_preset_section_in(&path, "last").unwrap());
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after, "[first]\nc = 1\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn write_preset_section_replaces_an_existing_section_and_its_comment_run() {
        let dir = std::env::temp_dir().join(format!("los-ini-write-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("models.ini");
        std::fs::write(
            &path,
            "version = 1\n\n[*]\nc = 65536\n\n; old tuning notes\n; second line\n[model-a]\nc = 1\nnp = 2\n\n; comments for b\n[model-b]\nc = 2\n",
        )
        .unwrap();
        let section = "; los preset: model-a\n[model-a]\nc = 262144\nnp = 4\n";
        assert!(write_preset_section_in(&path, "model-a", section).unwrap());
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(
            after.contains(
                "[*]\nc = 65536\n\n; los preset: model-a\n[model-a]\nc = 262144\nnp = 4\n"
            ),
            "{after}"
        );
        assert!(
            !after.contains("old tuning notes"),
            "the old comment run goes: {after}"
        );
        assert!(
            after.contains("; comments for b\n[model-b]\nc = 2\n"),
            "the next section and its comment stay: {after}"
        );
        assert!(
            !after.contains("c = 1\n"),
            "the old keys are replaced: {after}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn write_preset_section_appends_a_new_section() {
        let dir = std::env::temp_dir().join(format!("los-ini-append-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("models.ini");
        std::fs::write(&path, "[*]\nc = 65536").unwrap();
        let section = "; los preset: new\n[new]\nc = 4096\n";
        assert!(!write_preset_section_in(&path, "new", section).unwrap());
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            after,
            "[*]\nc = 65536\n\n; los preset: new\n[new]\nc = 4096\n"
        );
        // A second write replaces instead of duplicating.
        assert!(
            write_preset_section_in(&path, "new", "; los preset: new v2\n[new]\nc = 8192\n")
                .unwrap()
        );
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after.matches("[new]").count(), 1, "{after}");
        assert!(after.contains("c = 8192"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
