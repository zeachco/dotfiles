// System RAM swap: the data source behind the TUI's swap warning (the
// warnings detector specs/los.md plans as #3). Linux reads /proc/meminfo;
// macOS reads `sysctl vm.swapusage`. A box can carry a large static swap
// footprint for days without anything wrong; only a RISE within the last
// minute means the box is paying for memory with disk right now, which is
// what this box's OOM history calls for.

use std::collections::VecDeque;

use crate::fmt;

/// Swap pages in use, and the swap device's total size, in bytes.
#[derive(Clone, Copy, Debug)]
pub struct Swap {
    pub used: u64,
    pub total: u64,
}

/// The window the rise is measured over, in seconds. Samples older than this
/// are pruned, so the warning compares the newest sample against the oldest
/// one still inside the window.
pub const WINDOW_SECS: u64 = 60;

/// The rise within the window that counts as "swapping now". Idle churn of a
/// few MiB a minute is normal on a long-running box; a quarter-GiB a minute
/// under load is the kernel paying for RAM with the swap device.
const RISING_THRESHOLD: u64 = 256 << 20; // 256 MiB

/// One sample of the swap history: (unix seconds, bytes used, bytes total).
pub type Sample = (u64, u64, u64);

/// The swap usage, or None when there is no swap to read (no swap device, or
/// the platform's source is missing).
pub fn read() -> Option<Swap> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        parse_meminfo(&text)
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("sysctl")
            .args(["-n", "vm.swapusage"])
            .output()
            .ok()?;
        parse_sysctl(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Parse /proc/meminfo's two swap lines. Values are in KiB.
fn parse_meminfo(text: &str) -> Option<Swap> {
    let mut total = None;
    let mut free = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("SwapTotal:") {
            total = parse_kib(v);
        } else if let Some(v) = line.strip_prefix("SwapFree:") {
            free = parse_kib(v);
        }
    }
    let total = total? * 1024;
    if total == 0 {
        return None; // no swap device: nothing to watch
    }
    Some(Swap {
        used: total.saturating_sub(free? * 1024),
        total,
    })
}

/// Parse `sysctl -n vm.swapusage` ("total = 2048.00M  used = 0.00M  free =
/// 2048.00M"). Values are in MiB. Only the macOS read() calls it; the allow
/// keeps the warning off Linux builds, where the tests still pin the parser.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_sysctl(text: &str) -> Option<Swap> {
    fn field(text: &str, key: &str) -> Option<u64> {
        let (_, rest) = text.split_once(key)?;
        // The value carries its unit ("2048.00M" = MiB): take the number.
        let token = rest.split_whitespace().next()?;
        let num: String = token
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
            .collect();
        let mib: f64 = num.parse().ok()?;
        Some((mib * (1 << 20) as f64) as u64)
    }
    let total = field(text, "total =")?;
    if total == 0 {
        return None; // no swap device: nothing to watch
    }
    let used = field(text, "used =")?.min(total);
    Some(Swap { used, total })
}

fn parse_kib(v: &str) -> Option<u64> {
    v.split_whitespace().next()?.parse().ok()
}

/// The swap warning: samples are (unix secs, used, total), newest last. The
/// newest sample is compared against the oldest one still inside the window;
/// a rise over the threshold means the box is swapping right now. None when
/// there are fewer than two samples in the window, or the rise is small or
/// negative (swap going back to RAM is not a warning).
pub fn rising_warning(samples: &VecDeque<Sample>, now: u64) -> Option<String> {
    let in_window: Vec<&Sample> = samples
        .iter()
        .filter(|(t, _, _)| now.saturating_sub(*t) <= WINDOW_SECS)
        .collect();
    if in_window.len() < 2 {
        return None;
    }
    let first = *in_window[0];
    let last = *in_window[in_window.len() - 1];
    let rise = last.1.saturating_sub(first.1);
    if rise <= RISING_THRESHOLD {
        return None;
    }
    Some(format!(
        "swap rising: +{} in {}s -- {} used of {} (memory is being paid for with disk)",
        fmt::gib(rise),
        last.0.saturating_sub(first.0),
        fmt::gib(last.1),
        fmt::gib(last.2)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(samples: &[(u64, u64, u64)], now: u64) -> Option<String> {
        rising_warning(&VecDeque::from(samples.to_vec()), now)
    }

    #[test]
    fn warns_on_a_rise_over_the_threshold() {
        let rise = q(
            &[
                (100, 1 << 30, 8 << 30),
                (160, (1 << 30) + (300 << 20), 8 << 30),
            ],
            160,
        );
        let w = rise.expect("a 300 MiB rise in 60 s must warn");
        assert!(w.starts_with("swap rising: +0.3 GiB in 60s"), "{w}");
        assert!(w.contains("1.3 GiB used of 8.0 GiB"), "{w}");
    }

    #[test]
    fn stays_quiet_on_a_small_rise_a_fall_and_a_static_footprint() {
        // Exactly the threshold (256 MiB) in the window: quiet -- the warning
        // is for rises OVER it.
        assert!(
            q(
                &[
                    (100, 1 << 30, 8 << 30),
                    (165, (1 << 30) + (256 << 20), 8 << 30)
                ],
                165
            )
            .is_none()
        );
        // Swap going back to RAM: never a warning.
        assert!(q(&[(100, 2 << 30, 8 << 30), (160, 1 << 30, 8 << 30)], 160).is_none());
        // A large footprint that does not move: the static case, no warning.
        assert!(
            q(
                &[(100, 17 << 30, 133 << 30), (160, 17 << 30, 133 << 30)],
                160
            )
            .is_none()
        );
    }

    #[test]
    fn needs_two_samples_and_ignores_the_outside_window() {
        // Fewer than two samples in the window: no comparison, no warning.
        assert!(q(&[(100, 1 << 30, 8 << 30)], 160).is_none());
        assert!(q(&[], 160).is_none());
        // The old sample (ts 0) is outside the 60 s window: its 900 MiB rise
        // must not count (it would warn if the window were ignored), and one
        // sample in the window is no comparison.
        let samples = [
            (0, 1 << 30, 8 << 30),
            (155, (1 << 30) + (900 << 20), 8 << 30),
        ];
        assert!(q(&samples, 160).is_none());
    }

    #[test]
    fn parses_meminfo() {
        let text = "MemTotal:       131\nSwapCached:        5\nSwapTotal:     139545020 kB\nSwapFree:      122385548 kB\n";
        let s = parse_meminfo(text).expect("both swap lines parse");
        assert_eq!(s.total, 139545020 * 1024);
        assert_eq!(s.used, (139545020 - 122385548) * 1024);
        // No swap device, or a line missing: nothing to read.
        assert!(parse_meminfo("SwapTotal:         0 kB\nSwapFree:         0 kB\n").is_none());
        assert!(parse_meminfo("MemTotal:       131\n").is_none());
    }

    #[test]
    fn parses_sysctl_swapusage() {
        let s = parse_sysctl("total = 2048.00M  used = 512.25M  free = 1535.75M").expect("parses");
        assert_eq!(s.total, 2048 << 20);
        assert_eq!(s.used, (512.25 * (1 << 20) as f64) as u64);
        // used > total (a torn read) clamps instead of overflowing the figure.
        let s = parse_sysctl("total = 100.00M  used = 200.00M").unwrap();
        assert_eq!(s.used, s.total);
        assert!(parse_sysctl("total = 0.00M  used = 0.00M  free = 0.00M").is_none());
        assert!(parse_sysctl("").is_none());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn reads_the_live_meminfo() {
        // This box always answers /proc/meminfo; whatever it reports must be
        // self-consistent. A machine with no swap device gets None.
        if let Some(s) = read() {
            assert!(s.total > 0);
            assert!(s.used <= s.total);
        }
    }
}
