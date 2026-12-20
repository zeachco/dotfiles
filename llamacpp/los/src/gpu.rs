// GPU memory on the Strix Halo box: the APU pins model memory as GTT, outside
// any process's RSS (`ps` shows ~42 MiB for a 91 GiB model -- the incident of
// 2026-09-09). Everything here reads sysfs and fdinfo; on macOS there is no
// GTT and every probe answers None, which makes the memory gates no-ops instead
// of guesses (same degradation the python layer had).

use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Gpu {
    pub temp_c: Option<u32>,
    pub busy_pct: Option<u32>,
    pub gtt_used: Option<u64>,
    pub gtt_total: Option<u64>,
}

fn sysfs_u64(path: &str) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

pub fn probe() -> Gpu {
    let mut g = Gpu::default();
    #[cfg(target_os = "linux")]
    {
        // amdgpu hwmon: edge temperature.
        if let Ok(hwmons) = fs::read_dir("/sys/class/hwmon") {
            for h in hwmons.flatten() {
                let name_path = h.path().join("name");
                if fs::read_to_string(&name_path)
                    .map(|s| s.trim() == "amdgpu")
                    .unwrap_or(false)
                {
                    if let Some(t) = sysfs_u64(&h.path().join("temp1_input").to_string_lossy()) {
                        g.temp_c = Some((t / 1000) as u32);
                    }
                    break;
                }
            }
        }
        // GTT + busy percent from the first drm card that has a GTT window.
        if let Ok(cards) = fs::read_dir("/sys/class/drm") {
            let mut cards: Vec<_> = cards.flatten().collect();
            cards.sort_by_key(|e| e.file_name());
            for c in cards {
                let dev = c.path().join("device");
                let Some(total) = sysfs_u64(&dev.join("mem_info_gtt_total").to_string_lossy())
                else {
                    continue;
                };
                if total == 0 {
                    continue;
                }
                g.gtt_total = Some(total);
                g.gtt_used = sysfs_u64(&dev.join("mem_info_gtt_used").to_string_lossy());
                g.busy_pct =
                    sysfs_u64(&dev.join("gpu_busy_percent").to_string_lossy()).map(|v| v as u32);
                break;
            }
        }
    }
    g
}

pub fn free_gtt(g: &Gpu) -> Option<u64> {
    // Saturating: a sysfs read where used > total (a shrinking GTT window, a
    // torn read) must not underflow into a wrap-around "free" figure.
    Some(g.gtt_total?.saturating_sub(g.gtt_used.unwrap_or(0)))
}

/// Resident GTT per model, in ONE pass over /proc: find each llama-server child
/// by its --alias (the model id), read the amdgpu fdinfo lines, take the max --
/// several fds report the same per-client total, so the sum would double-count.
#[cfg(target_os = "linux")]
pub fn resident_gtt_map() -> HashMap<String, u64> {
    let mut map = HashMap::new();
    let Ok(procs) = fs::read_dir("/proc") else {
        return map;
    };
    for pid in procs.flatten() {
        let Ok(cmd) = fs::read(pid.path().join("cmdline")) else {
            continue;
        };
        let parts: Vec<Vec<u8>> = cmd
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| p.to_vec())
            .collect();
        let Some(pos) = parts.iter().position(|p| *p == b"--alias") else {
            continue;
        };
        let Some(id_bytes) = parts.get(pos + 1) else {
            continue;
        };
        let Ok(id) = String::from_utf8(id_bytes.clone()) else {
            continue;
        };
        let fd_dir = pid.path().join("fdinfo");
        let Ok(fds) = fs::read_dir(&fd_dir) else {
            continue;
        };
        let mut best: u64 = 0;
        for fd in fds.flatten() {
            let Ok(content) = fs::read_to_string(fd.path()) else {
                continue;
            };
            for line in content.lines() {
                if let Some(v) = line.strip_prefix("drm-resident-gtt:") {
                    // The kernel appends the unit: "49009592 KiB". The first token
                    // is the number; MiB (if it ever shows up) scales by 1024^2.
                    let mut it = v.split_whitespace();
                    let (Some(num), unit) = (it.next(), it.next()) else {
                        continue;
                    };
                    let Ok(kib) = num.parse::<u64>() else {
                        continue;
                    };
                    let bytes = if unit == Some("MiB") {
                        kib * 1024 * 1024
                    } else {
                        kib * 1024
                    };
                    best = best.max(bytes);
                }
            }
        }
        if best > 0 {
            map.insert(id, best);
        }
    }
    map
}

#[cfg(not(target_os = "linux"))]
pub fn resident_gtt_map() -> HashMap<String, u64> {
    HashMap::new()
}

/// A handle on "is this the same router process as last tick": the router's main
/// process (the one with --models-dir; the per-model children carry --model) and
/// its start time from /proc/<pid>/stat. A changed generation means the router
/// restarted -- boot, crash, oom-kill, `systemctl --user restart` -- which is the
/// moment the resident snapshot must be replayed. macOS: None (the daemon falls
/// back to the unreachable->reachable transition there).
#[cfg(target_os = "linux")]
pub fn router_generation() -> Option<u64> {
    let procs = fs::read_dir("/proc").ok()?;
    for pid in procs.flatten() {
        let Ok(cmd) = fs::read(pid.path().join("cmdline")) else {
            continue;
        };
        let parts: Vec<Vec<u8>> = cmd
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| p.to_vec())
            .collect();
        if !parts.iter().any(|p| *p == b"--models-dir") {
            continue;
        }
        // /proc/<pid>/stat: field 22 (starttime) after the last ')' -- comm can
        // contain spaces and parentheses.
        let Ok(stat) = fs::read_to_string(pid.path().join("stat")) else {
            continue;
        };
        let Some(after) = stat.rsplit_once(')') else {
            continue;
        };
        let fields: Vec<&str> = after.1.split_whitespace().collect();
        // fields[0] is field 3 (state), so field 22 is index 22 - 3 = 19.
        if let Some(starttime) = fields.get(19).and_then(|v| v.parse::<u64>().ok()) {
            return Some(starttime);
        }
    }
    None
}

/// Sections of a preset ini, in file order, [*] excluded (it is the base block
/// every sectionless model inherits, not a model of its own).
pub fn ini_sections(path: &Path) -> Vec<String> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('[')
            && let Some(name) = rest.strip_suffix(']')
            && name != "*"
            && !out.iter().any(|s: &String| s == name)
        {
            out.push(name.to_string());
        }
    }
    out
}

#[cfg(not(target_os = "linux"))]
pub fn router_generation() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore] // needs a live router with resident models; run with -- --ignored
    fn scan_finds_resident_gtt() {
        let map = resident_gtt_map();
        println!("{map:?}");
        assert!(
            !map.is_empty(),
            "no --alias process with drm-resident-gtt found"
        );
    }
}
