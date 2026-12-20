// Box-level system stats the hardware-feedback addons render: CPU percent,
// RAM used fraction, disk and network rates, the hottest temperature. Ported
// from the old framework-rgb root daemon (issue #5): the collection moves
// into los core so every addon reads one in-process source instead of each
// polling /proc and /sys on its own. The daemon's tick advances one Sampler
// and carries the result in the snapshot's `host` field.
//
// Linux reads /proc and /sys; everywhere else every reader answers None and
// the Sampler holds its last values (zeros on a first sample) -- the same
// degradation gpu.rs and mem.rs already have on macOS.

use std::fs;
use std::path::Path;
use std::time::Instant;

/// One box-level sample: what the addons render. Rates are RAW (bytes/s,
/// bits/s): the caps that turn them into a 0-1 fraction (MAX_DISK_MBPS,
/// MAX_NETWORK_MBPS) are addon knobs, not core knowledge.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Host {
    /// CPU utilization percent (0-100): the delta of the aggregate /proc/stat
    /// counters since the previous sample. 0 on a first sample (no delta yet).
    pub cpu_pct: f64,
    /// RAM used fraction (0-1): 1 - MemAvailable/MemTotal. A level, not a
    /// delta; the last readable value is kept when a read fails.
    pub ram_fraction: f64,
    /// Disk traffic across the whole disks, bytes per second (sectors x 512
    /// from /proc/diskstats). 0 on a first sample.
    pub disk_bytes_per_s: f64,
    /// Network traffic (all interfaces but lo), bits per second. 0 on a first
    /// sample.
    pub network_bits_per_s: f64,
    /// The hottest temperature across /sys/class/hwmon and /sys/class/thermal,
    /// in Celsius. 0 when nothing is readable.
    pub temp_c: f64,
}

/// The aggregate CPU counters behind the percent: idle = idle + iowait,
/// total = every field. Deltas between two samples give the busy percent.
#[derive(Clone, Copy, Debug)]
pub struct CpuTimes {
    pub idle: u64,
    pub total: u64,
}

/// The delta state of `sample()`: one instance per consumer (the daemon's
/// tick owns one), advanced on every call. The first sample has no delta to
/// diff against and answers zeros for the rates.
#[derive(Default)]
pub struct Sampler {
    prev_cpu: Option<CpuTimes>,
    prev_disk: Option<u64>,
    prev_net: Option<u64>,
    prev_at: Option<Instant>,
    ram_fraction: f64,
    temp_c: f64,
}

impl Sampler {
    /// Take the next sample: CPU and the disk/network rates diff against the
    /// previous call, RAM and temperature are levels kept at their last
    /// readable value. Cheap by contract -- a handful of /proc and /sys reads,
    /// the daemon calls this on every full gather.
    pub fn sample(&mut self) -> Host {
        let mut host = Host::default();
        if let Ok(cur) = read_cpu_times() {
            if let Some(prev) = self.prev_cpu {
                host.cpu_pct = cpu_percent(prev, cur);
            }
            self.prev_cpu = Some(cur);
        }
        if let Ok(f) = memory_used_fraction() {
            self.ram_fraction = f;
        }
        host.ram_fraction = self.ram_fraction;
        let now = Instant::now();
        if let (Ok(disk), Ok(net)) = (disk_bytes(), network_bytes()) {
            if let (Some(pdisk), Some(pnet), Some(at)) =
                (self.prev_disk, self.prev_net, self.prev_at)
            {
                let elapsed = now.duration_since(at).as_secs_f64().max(0.001);
                host.disk_bytes_per_s = disk.saturating_sub(pdisk) as f64 / elapsed;
                host.network_bits_per_s = net.saturating_sub(pnet) as f64 * 8.0 / elapsed;
            }
            self.prev_disk = Some(disk);
            self.prev_net = Some(net);
            self.prev_at = Some(now);
        }
        if let Some(t) = max_temperature() {
            self.temp_c = t;
        }
        host.temp_c = self.temp_c;
        host
    }
}

/// The aggregate CPU counters from the first line of /proc/stat.
pub fn read_cpu_times() -> Result<CpuTimes, String> {
    let stat = fs::read_to_string("/proc/stat").map_err(|e| e.to_string())?;
    parse_cpu_times(&stat).ok_or_else(|| "missing aggregate CPU counters".to_string())
}

/// Parse the aggregate ("cpu ") line of /proc/stat. Values are jiffies; the
/// first field is the label, then user nice system idle iowait irq softirq
/// steal guest guest_nice...
fn parse_cpu_times(stat: &str) -> Option<CpuTimes> {
    let line = stat.lines().next()?;
    let mut it = line.split_whitespace().skip(1);
    // user nice system idle iowait at least; the rest goes into the total.
    let first: Vec<u64> = it.by_ref().take(5).filter_map(|v| v.parse().ok()).collect();
    if first.len() < 4 {
        return None;
    }
    // idle + iowait is the idle side; the total is every field that parsed.
    let mut total: u64 = first.iter().sum();
    for v in it {
        if let Ok(n) = v.parse::<u64>() {
            total += n;
        }
    }
    Some(CpuTimes {
        idle: first[3] + first.get(4).copied().unwrap_or(0),
        total,
    })
}

/// The busy percent between two samples of the aggregate counters.
pub fn cpu_percent(previous: CpuTimes, current: CpuTimes) -> f64 {
    let total = current.total.saturating_sub(previous.total);
    let idle = current.idle.saturating_sub(previous.idle);
    if total == 0 {
        0.0
    } else {
        100.0 * (1.0 - idle as f64 / total as f64)
    }
}

/// The CPU with the GPU blended in, the way the old daemon drove the ring
/// color and speed: the worse of the two, in percent. The GPU side comes from
/// the snapshot's gpu.busy_pct (gpu.rs reads the card that carries the GTT
/// window -- the one that holds the models); a box whose busy card has no GTT
/// window would need the max over every card's gpu_busy_percent, which this
/// blend does not do (none of the two boxes this repo serves has one).
///
/// The framework-rgb addon is its only caller today; a core build without the
/// feature never invokes it.
#[cfg_attr(not(feature = "framework-rgb"), allow(dead_code))]
pub fn chip_utilization(cpu: f64, gpu: Option<f64>) -> f64 {
    cpu.max(gpu.map(|fraction| fraction * 100.0).unwrap_or(0.0))
}

/// The RAM used fraction from /proc/meminfo: 1 - MemAvailable/MemTotal.
pub fn memory_used_fraction() -> Result<f64, String> {
    let meminfo = fs::read_to_string("/proc/meminfo").map_err(|e| e.to_string())?;
    parse_mem_used_fraction(&meminfo).ok_or_else(|| "MemTotal/MemAvailable not found".to_string())
}

fn parse_mem_used_fraction(meminfo: &str) -> Option<f64> {
    let read_kib = |key: &str| {
        meminfo.lines().find_map(|line| {
            line.strip_prefix(key)
                .and_then(|value| value.split_whitespace().next())
                .and_then(|value| value.parse::<u64>().ok())
        })
    };
    let total = read_kib("MemTotal:")?;
    let available = read_kib("MemAvailable:")?;
    Some(1.0 - available.min(total) as f64 / total as f64)
}

/// Is this /proc/diskstats device a WHOLE disk (nvme0n1, sda, vda) and not a
/// partition or namespace (nvme0n1p1, sda1)? Partitions would double-count
/// every byte the disk moves.
pub fn is_whole_disk(name: &str) -> bool {
    (name.starts_with("nvme") && !name.contains('p'))
        || ((name.starts_with("sd") || name.starts_with("vd"))
            && !name.chars().any(|character| character.is_ascii_digit()))
}

/// Bytes written + read across the whole disks, from /proc/diskstats sectors
/// (field 6 = sectors read, field 10 = sectors written, 512 bytes each).
pub fn disk_bytes() -> Result<u64, String> {
    let stats = fs::read_to_string("/proc/diskstats").map_err(|e| e.to_string())?;
    parse_disk_bytes(&stats).ok_or_else(|| "no whole-disk lines in /proc/diskstats".to_string())
}

fn parse_disk_bytes(stats: &str) -> Option<u64> {
    let mut sectors = 0_u64;
    for line in stats.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 10 && is_whole_disk(fields[2]) {
            let read: u64 = fields[5].parse().ok()?;
            let written: u64 = fields[9].parse().ok()?;
            sectors += read + written;
        }
    }
    Some(sectors * 512)
}

/// Bytes received + transmitted on every interface but lo, from /proc/net/dev
/// (field 1 = bytes received, field 9 = bytes transmitted).
pub fn network_bytes() -> Result<u64, String> {
    let dev = fs::read_to_string("/proc/net/dev").map_err(|e| e.to_string())?;
    parse_network_bytes(&dev).ok_or_else(|| "no interface lines in /proc/net/dev".to_string())
}

fn parse_network_bytes(dev: &str) -> Option<u64> {
    let mut bytes = 0_u64;
    for line in dev.lines().skip(2) {
        let Some((interface, counters)) = line.split_once(':') else {
            continue;
        };
        if interface.trim() == "lo" {
            continue;
        }
        let fields: Vec<&str> = counters.split_whitespace().collect();
        if fields.len() >= 9 {
            let rx: u64 = fields[0].parse().ok()?;
            let tx: u64 = fields[8].parse().ok()?;
            bytes += rx + tx;
        }
    }
    Some(bytes)
}

/// The hottest temperature sensor the box exposes, in Celsius: every
/// temp*_input / temp under /sys/class/hwmon and /sys/class/thermal. Values
/// above 1000 are milli-Celsius. None when nothing is readable.
pub fn max_temperature() -> Option<f64> {
    let mut values = Vec::new();
    for class in ["/sys/class/hwmon", "/sys/class/thermal"] {
        if let Ok(entries) = fs::read_dir(class) {
            for entry in entries.flatten() {
                collect_temperatures(&entry.path(), &mut values);
            }
        }
    }
    values.into_iter().reduce(f64::max)
}

/// One sensor value, normalized: milli-Celsius (> 1000) divides by 1000.
fn temperature_value(raw: &str) -> Option<f64> {
    let value: f64 = raw.trim().parse().ok()?;
    Some(if value > 1000.0 {
        value / 1000.0
    } else {
        value
    })
}

fn collect_temperatures(path: &Path, output: &mut Vec<f64>) {
    let Ok(entries) = fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if ((name.starts_with("temp") && name.ends_with("_input")) || name == "temp")
            && let Ok(value) = fs::read_to_string(entry.path())
            && let Some(value) = temperature_value(&value)
        {
            output.push(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculates_aggregate_cpu_delta() {
        // Ported from the old framework-rgb tests.
        let previous = CpuTimes {
            idle: 100,
            total: 200,
        };
        let current = CpuTimes {
            idle: 110,
            total: 300,
        };
        assert_eq!(cpu_percent(previous, current), 90.0);
        // A frozen counter is not a busy CPU.
        assert_eq!(cpu_percent(current, current), 0.0);
    }

    #[test]
    fn parses_the_aggregate_cpu_line() {
        let stat = "cpu  100 0 50 400 20 0 0 0 0 0\ncpu0 50 0 25 200 10 0 0 0 0 0\n";
        let t = parse_cpu_times(stat).expect("the aggregate line parses");
        // idle = idle + iowait = 400 + 20; total = every field = 570.
        assert_eq!(t.idle, 420);
        assert_eq!(t.total, 570);
        // A line without the counters: nothing to sample.
        assert!(parse_cpu_times("intr 1 2 3\n").is_none());
    }

    #[test]
    fn merges_cpu_and_gpu_utilization() {
        // Ported from the old framework-rgb tests.
        assert_eq!(chip_utilization(20.0, Some(0.6)), 60.0);
        assert_eq!(chip_utilization(80.0, Some(0.3)), 80.0);
        assert_eq!(chip_utilization(40.0, None), 40.0);
    }

    #[test]
    fn whole_disks_and_partitions() {
        assert!(is_whole_disk("nvme0n1"));
        assert!(is_whole_disk("sda"));
        assert!(is_whole_disk("vda"));
        assert!(!is_whole_disk("nvme0n1p1"));
        assert!(!is_whole_disk("sda1"));
        assert!(!is_whole_disk("vdb2"));
        assert!(!is_whole_disk("loop0"));
    }

    #[test]
    fn sums_whole_disks_only() {
        // major minor name reads_completed reads_merged sectors_read
        //          ms_reading writes_completed writes_merged sectors_written ...
        let stats = " 8       0 nvme0n1p1 100 0 500 0 200 0 678 0 0 0 0 0 0 0 0\n\
                     8       0 nvme0n1   100 0 500 0 200 0 678 0 0 0 5 6 7 8\n\
                     8       0 sda        10 0 100 0  50 0 100 0 0 0 1 2 3 4\n";
        // (sectors read + written) x 512, partitions excluded:
        // nvme0n1: (500 + 678) * 512, sda: (100 + 100) * 512.
        let expected = (500 + 678 + 100 + 100) * 512;
        assert_eq!(parse_disk_bytes(stats), Some(expected));
    }

    #[test]
    fn sums_interfaces_except_lo() {
        let dev = "Inter-|   Receive|  Transmit\n face |bytes packets errs drop fifo frame compressed multicast|bytes packets ...\n\
            lo: 1000 10 0 0 0 0 0 0 2000 10 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n\
            wlan0: 500 5 0 0 0 0 0 0 700 7 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n";
        assert_eq!(parse_network_bytes(dev), Some(500 + 700));
    }

    #[test]
    fn ram_fraction_from_meminfo() {
        let text = "MemTotal:       131524288 kB\nMemFree:   123 kB\nMemAvailable: 32881072 kB\n";
        let f = parse_mem_used_fraction(text).expect("both lines parse");
        assert!((f - (1.0 - 32881072.0 / 131524288.0)).abs() < 1e-12);
        assert!(parse_mem_used_fraction("MemTotal: 1 kB\n").is_none());
    }

    #[test]
    fn normalizes_milli_celsius() {
        assert_eq!(temperature_value("47500"), Some(47.5));
        assert_eq!(temperature_value("47.5"), Some(47.5));
        assert!(temperature_value("hot").is_none());
    }
}
