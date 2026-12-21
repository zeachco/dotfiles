// The Framework keyboard RGB ring as a los addon (issue #5): the pattern
// logic and the states ported from the old root daemon
// (framework-ryzen/framework-rgb), fed from the daemon's tick instead of a
// poll loop of its own.
//
// What moved and what did not:
//   * The poll loop is gone. The addon never touches the router: every full
//     gather hands it the snapshot (router up/down, the models with their
//     probed slots, the GPU numbers, the box stats in `host`), and the daemon
//     keeps the rules the old daemon violated or re-derived -- /slots only for
//     loaded models, a sleeping model never probed (a probe would RELOAD its
//     weights).
//   * The system metrics moved to los core (src/hoststats.rs): the snapshot's
//     `host` field carries CPU, RAM, disk, network and temperature.
//   * The LED write needs root and the daemon runs as the user, so the write
//     goes through los-rgb-helper under `sudo -n` (a sudoers NOPASSWD rule,
//     installed by setup.sh; see addons/README.md "Privileges"). The helper
//     is one tiny root-owned binary: validate the colors, exec framework_tool.
//   * The ring animation keeps its own thread and its own clock (the rotation
//     steps and the blink toggle are computed from elapsed time), fed by the
//     latest snapshot. One frame is written per change -- the old daemon
//     rewrote the ring every loop even when nothing moved.
//
// One deliberate state change from the old daemon (issue #5 asks for it):
// router down shows SOLID RED. The old daemon had three router states
// (slots / blink / down) and its "down" was a dim pattern; los has two
// (the endpoint answers or it does not), and the issue's acceptance criteria
// name red for down. Blink survives as the saturated blink (every slot busy).

use std::fmt::Write as _;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::addons::HardwareAddon;
use crate::daemon::Snapshot;
use crate::hoststats;
use crate::util;

const RED: u32 = 0xFF_00_00;
const OFF: u32 = 0x00_00_00;
/// The voice overlay colors: blue while the user talks, then the verdict of
/// the utterance -- green (VOICE_PASS) when it passed the wake gate, red
/// (VOICE_DROP) when it was dropped as noise.
const VOICE_BLUE: u32 = 0x00_00_FF;
const VOICE_PASS: u32 = 0x00_FF_00;
/// The listening overlay expires this long after it started, so a crashed
/// sender can never freeze the ring in blue.
const VOICE_LISTENING_MAX: Duration = Duration::from_secs(120);
/// The reply-window overlay: dim blue for this long after the agent finished
/// speaking, mirroring the window bin/micd keeps open (its MICD_REPLY_S
/// default) -- "you can still answer, no wake phrase needed". It expires on
/// its own, like every other overlay.
const VOICE_REPLY_WINDOW: Duration = Duration::from_secs(5);
/// Dim blue: VOICE_BLUE at ~30%, clearly below the solid blue of an active
/// utterance (0xFF * 0.30).
const VOICE_REPLY_BLUE: u32 = 0x00_00_4D;
/// One half of one flash blink; the done sequence is two full blinks.
const VOICE_FLASH_HALF: Duration = Duration::from_millis(200);
const VOICE_FLASH_BLINKS: u128 = 2;
/// The disabled state: white at the lowest intensity the hardware carries
/// (1/255 per channel), so "the addon is off" reads as a faint white ring
/// rather than as black -- black would be indistinguishable from a ring with
/// no power. Written by stop() when the addon is disabled at runtime.
const DIM_WHITE: u32 = 0x01_01_01;
/// The ring: 4 rods alternating with 4 gap LEDs.
const RING: usize = 8;
const RODS: usize = 4;
/// The gap channels cap at 35%: the pressure colors stay dim beside the rods.
const GAP_CAP: f64 = 0.35;
/// The blink half-period while slots are saturated.
const TOGGLE: Duration = Duration::from_millis(500);
/// The animation thread's own pace. The rotation and the blink are computed
/// from elapsed time, so any pace under ~100 ms is smooth; this keeps the
/// thread near-idle between daemon ticks.
const TICK: Duration = Duration::from_millis(100);
/// How often a failed LED write is logged at most (a box without the helper
/// installed would otherwise log every frame).
const FAIL_LOG_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct Config {
    led_count: usize,
    max_temperature_c: f64,
    max_disk_mbps: f64,
    max_network_mbps: f64,
    helper: String,
    dry_run: bool,
}

fn env_number<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

impl Config {
    fn from_env() -> Self {
        Config {
            led_count: env_number("LED_COUNT", RING),
            max_temperature_c: env_number("MAX_TEMPERATURE_C", 90.0),
            max_disk_mbps: env_number("MAX_DISK_MBPS", 1000.0),
            max_network_mbps: env_number("MAX_NETWORK_MBPS", 1000.0),
            helper: std::env::var("LOS_RGB_HELPER")
                .unwrap_or_else(|_| "/usr/local/bin/los-rgb-helper".into()),
            dry_run: std::env::var("LOS_RGB_DRY_RUN")
                .map(|v| v != "0")
                .unwrap_or(false),
        }
    }
}

/// The addon. The daemon holds it as a Box<dyn HardwareAddon>; the animation
/// thread needs a handle of its own, so the state lives behind an Arc. The
/// thread can be stopped and started again (the runtime enable/disable: the
/// TUI's plugins popup, `los addon ... on|off`), so its handle and stop flag
/// live in `running` instead of being spawned-and-forgotten.
pub struct RgbAddon {
    inner: Arc<Inner>,
}

struct Inner {
    cfg: Config,
    /// The latest snapshot the daemon handed over. None before the first
    /// tick: the ring shows router-down (solid red) until then, the same
    /// state the old daemon showed until its first poll answered.
    latest: Mutex<Option<Snapshot>>,
    /// The animation thread while it runs: None when the addon is disabled.
    /// start() spawns and stores, stop() signals, joins and clears.
    running: Mutex<Option<Running>>,
    /// The temporary voice animation, if any (see on_overlay). The event
    /// only records intent here; the animation thread renders it.
    voice: Mutex<Option<VoiceOverlay>>,
}

/// What the voice overlay is doing right now: solid blue while listening,
/// or the two-shot verdict flash after the utterance ended (the color says
/// pass or drop). Both carry their start instant so expiry and the flash
/// timing come from the clock, not from a message the sender might never
/// send again.
#[derive(Clone, Copy)]
enum VoiceOverlay {
    Listening(Instant),
    /// The dim-blue reply window after the agent spoke: answer freely until
    /// it expires. Carries its start instant like the others.
    Replying(Instant),
    /// The verdict flash and its color (green pass, red drop).
    Flashing {
        at: Instant,
        color: u32,
    },
}

struct Running {
    /// Set by stop(); the loop checks it at most one TICK (100 ms) later.
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

impl RgbAddon {
    pub fn new() -> Self {
        RgbAddon {
            inner: Arc::new(Inner {
                cfg: Config::from_env(),
                latest: Mutex::new(None),
                running: Mutex::new(None),
                voice: Mutex::new(None),
            }),
        }
    }
}

impl HardwareAddon for RgbAddon {
    fn name(&self) -> &str {
        "framework-rgb"
    }

    fn start(&self) -> Result<(), String> {
        if self.inner.cfg.led_count < RING {
            return Err(format!("LED_COUNT must be at least {RING} for ring mode"));
        }
        // Already running (a start while enabled): a second thread would be a
        // second ring writer. Enabling an enabled addon is a no-op, not an
        // error -- the daemon's toggle is idempotent.
        let mut running = self.inner.running.lock().unwrap_or_else(|e| e.into_inner());
        if running.is_some() {
            return Ok(());
        }
        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let inner = self.inner.clone();
            let stop = stop.clone();
            std::thread::spawn(move || run(inner, stop))
        };
        *running = Some(Running { stop, handle });
        Ok(())
    }

    fn on_tick(&self, snap: &Snapshot) {
        // Cheap by contract: the thread reads this at its own pace. A locked
        // mutex is the only failure mode (a poisoned lock means another addon
        // panicked -- keep the daemon up, drop the sample).
        if let Ok(mut latest) = self.inner.latest.lock() {
            *latest = Some(snap.clone());
        }
    }

    fn on_overlay(&self, event: &str) -> Result<(), String> {
        let now = Instant::now();
        let mut voice = self.inner.voice.lock().unwrap_or_else(|e| e.into_inner());
        match event {
            // Listening replaces whatever was showing (a new utterance while
            // still listening restarts the expiry clock).
            "listening" => *voice = Some(VoiceOverlay::Listening(now)),
            // The verdict flashes even if listening never arrived (the
            // sender's counter failed): a flash is short and ends itself, so
            // starting it unconditionally is safe.
            "pass" => {
                *voice = Some(VoiceOverlay::Flashing {
                    at: now,
                    color: VOICE_PASS,
                })
            }
            "drop" => {
                *voice = Some(VoiceOverlay::Flashing {
                    at: now,
                    color: RED,
                })
            }
            // The agent finished speaking: dim blue for the reply window.
            // Sent by bin/ai-say when its playback ends. A "listening" that
            // follows (the user answers) replaces it with the solid blue.
            "reply" => *voice = Some(VoiceOverlay::Replying(now)),
            "clear" => *voice = None,
            other => return Err(format!("unknown voice overlay event '{other}'")),
        }
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        *self.inner.voice.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let running = self
            .inner
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(r) = running {
            r.stop.store(true, Ordering::Relaxed);
            // The loop sleeps at most TICK (100 ms) between checks, so the
            // join is short -- and this runs on a socket thread, where a long
            // block would stall the daemon's API.
            let _ = r.handle.join();
        }
        // Leave the ring in its off state: white at the lowest intensity. A
        // failure here is logged by the daemon's toggle and still counts as
        // disabled (the user's intent wins).
        let frame = blank_frame(self.inner.cfg.led_count);
        write_frame(&self.inner.cfg, &frame)?;
        Ok(())
    }
}

/// The disabled frame: every LED at DIM_WHITE. Pure so the tests can pin it
/// (stop() writes it through the helper; a test must not touch the ring).
fn blank_frame(led_count: usize) -> Vec<u32> {
    vec![DIM_WHITE; led_count]
}

/// The animation thread: advance the rotation and the blink from its own
/// clock, read the latest snapshot for the router state and the box stats,
/// and write the ring only when the frame changed. Exits when `stop` is set
/// (the runtime disable): at most one TICK later.
fn run(inner: Arc<Inner>, stop: Arc<AtomicBool>) {
    let cfg = &inner.cfg;
    let mut rotation = 0_u32;
    let mut step_phase = 0.0_f64;
    let mut last_tick = Instant::now();
    let mut toggle_phase = false;
    let mut next_toggle = Instant::now() + TOGGLE;
    let mut written: Vec<u32> = Vec::new();
    let mut last_summary = String::new();
    // None until the first failure is logged: the daemon starts at boot, and
    // `Instant::now() - FAIL_LOG_EVERY` would underflow on a box that has
    // been up less than a minute (los.service starts seconds after boot).
    let mut last_fail_log: Option<Instant> = None;

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        std::thread::sleep(TICK);
        let now = Instant::now();
        let elapsed = now.duration_since(last_tick).as_secs_f64();
        last_tick = now;

        // ---- the state the frame renders ----------------------------------
        let snap = inner
            .latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let (router_up, busy, total) = match &snap {
            Some(s) => {
                // Slots exist only for loaded models (the daemon never probes
                // a sleeper), so summing them is the whole slot picture.
                let busy: usize = s
                    .models
                    .iter()
                    .filter_map(|m| m.slots)
                    .map(|s| s.busy)
                    .sum();
                let total: usize = s
                    .models
                    .iter()
                    .filter_map(|m| m.slots)
                    .map(|s| s.total)
                    .sum();
                (s.router_up, busy, total)
            }
            None => (false, 0, 0),
        };
        let host = snap.as_ref().map(|s| s.host).unwrap_or_default();
        let gpu_busy = snap
            .as_ref()
            .and_then(|s| s.gpu.busy_pct)
            .map(|p| p as f64 / 100.0);
        let chip = hoststats::chip_utilization(host.cpu_pct, gpu_busy);
        let disk_usage = host.disk_bytes_per_s / (cfg.max_disk_mbps * 1_000_000.0);
        let network_usage = host.network_bits_per_s / (cfg.max_network_mbps * 1_000_000.0);

        // ---- the rotation follows the chip load (ported) -------------------
        match rotation_revs_per_second(chip) {
            Some(speed) => {
                step_phase += elapsed * speed * 8.0;
                let steps = step_phase as u32;
                if steps > 0 {
                    rotation = (rotation + steps) % 8;
                    step_phase -= steps as f64;
                }
            }
            None => step_phase = 0.0,
        }

        // ---- the frame -----------------------------------------------------
        let saturated = total > 0 && busy == total;
        let bright_rods = busy / 2;
        if saturated {
            if now >= next_toggle {
                toggle_phase = !toggle_phase;
                next_toggle = now + TOGGLE;
            }
        } else {
            toggle_phase = false;
            next_toggle = now + TOGGLE;
        }

        // The frame: router down is solid red; up, the pattern rotated.
        let temperature_fraction =
            ((host.temp_c - 30.0) / (cfg.max_temperature_c - 30.0)).clamp(0.0, 1.0);
        let mut colors = frame_for(
            cfg,
            &FrameState {
                router_up,
                temperature_fraction,
                bright_rods,
                saturated,
                saturated_phase: toggle_phase,
                gap: gap_color(host.ram_fraction, disk_usage, network_usage),
            },
            rotation,
        );

        // ---- a temporary overlay wins over the default pattern -------------
        // The event only recorded intent; this is where it renders. An
        // expired or finished overlay clears itself here, and the ring falls
        // back to the default pattern on the same tick.
        let overlay = inner
            .voice
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .copied();
        if let Some(state) = overlay {
            let started = match state {
                VoiceOverlay::Listening(t) | VoiceOverlay::Replying(t) => t,
                VoiceOverlay::Flashing { at: t, .. } => t,
            };
            match voice_color(state, now.saturating_duration_since(started)) {
                Some(color) => colors = vec![color; cfg.led_count],
                None => {
                    *inner.voice.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }
            }
        }

        // ---- the journal summary, without the rotation (the old daemon's
        // state string carried the rotation and logged every step; this logs
        // every meaningful change, which is the same information) ------------
        let summary = if router_up {
            format!(
                "temp {:.1}C, chip {chip:.1}%, ram {:.1}%, disk {:.1}%, network {:.1}%, {busy}/{total} slots{}",
                host.temp_c,
                host.ram_fraction * 100.0,
                disk_usage.clamp(0.0, 1.0) * 100.0,
                network_usage.clamp(0.0, 1.0) * 100.0,
                if saturated { ", saturated" } else { "" },
            )
        } else {
            "router down -- ring red".to_string()
        };
        let summary_changed = summary != last_summary;

        // ---- write only what changed ---------------------------------------
        if colors != written {
            written = colors.clone();
            match write_frame(cfg, &colors) {
                Ok(()) => {
                    // The journal summary follows the frames that made it
                    // out: a summary change with no frame change (a drift
                    // inside one rounding step) waits for the next written
                    // frame, and a failed write does not consume it.
                    if summary_changed {
                        last_summary = summary.clone();
                        util::log(&format!("framework-rgb: {summary}"));
                    }
                }
                Err(e) => {
                    if last_fail_log.is_none_or(|t| now.duration_since(t) >= FAIL_LOG_EVERY) {
                        last_fail_log = Some(now);
                        util::log(&format!("framework-rgb: could not write the ring: {e}"));
                    }
                }
            }
        }
    }
}

/// The voice overlay's color RIGHT NOW, or None once it has finished
/// (the flash ran out) or expired (listening went stale -- a crashed sender
/// can never freeze the ring in blue). Pure on elapsed time so the tests pin
/// the whole sequence without waiting for it.
fn voice_color(state: VoiceOverlay, elapsed: Duration) -> Option<u32> {
    match state {
        VoiceOverlay::Listening(_) => {
            if elapsed >= VOICE_LISTENING_MAX {
                None
            } else {
                Some(VOICE_BLUE)
            }
        }
        VoiceOverlay::Replying(_) => {
            if elapsed >= VOICE_REPLY_WINDOW {
                None
            } else {
                Some(VOICE_REPLY_BLUE)
            }
        }
        VoiceOverlay::Flashing { color, .. } => {
            // Two blinks = four half-periods: color, off, color, off.
            let halves = (VOICE_FLASH_BLINKS * 2) as u32;
            if elapsed >= VOICE_FLASH_HALF * halves {
                None
            } else {
                let half = elapsed.as_millis() / VOICE_FLASH_HALF.as_millis();
                Some(if half.is_multiple_of(2) { color } else { OFF })
            }
        }
    }
}

/// Write one frame: the dry run prints it, the real path hands the colors to
/// los-rgb-helper through `sudo -n` (one line of 0xRRGGBB tokens on stdin --
/// the sudoers rule pins the command with no arguments, so nothing else can
/// ride along).
fn write_frame(cfg: &Config, colors: &[u32]) -> Result<(), String> {
    let mut hex = String::new();
    for c in colors {
        write!(hex, "0x{c:06X} ").expect("writing to String cannot fail");
    }
    if cfg.dry_run {
        util::log(&format!("framework-rgb (dry run): {}", hex.trim_end()));
        return Ok(());
    }
    let mut child = Command::new("sudo")
        .arg("-n")
        .arg(&cfg.helper)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start sudo: {e}"))?;
    {
        let mut stdin = child.stdin.take().ok_or("sudo gave no stdin pipe")?;
        stdin
            .write_all(hex.as_bytes())
            .map_err(|e| format!("helper stdin: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("helper: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            format!("los-rgb-helper exited with {}", out.status)
        } else {
            err
        })
    }
}

// ---- the pattern (ported verbatim from the old daemon) ------------------------

fn lerp_channel(start: u32, end: u32, fraction: f64) -> u32 {
    (start as f64 + (end as f64 - start as f64) * fraction).round() as u32
}

fn lerp_color(start: u32, end: u32, fraction: f64) -> u32 {
    let fraction = fraction.clamp(0.0, 1.0);
    let red = lerp_channel((start >> 16) & 0xFF, (end >> 16) & 0xFF, fraction);
    let green = lerp_channel((start >> 8) & 0xFF, (end >> 8) & 0xFF, fraction);
    let blue = lerp_channel(start & 0xFF, end & 0xFF, fraction);
    (red << 16) | (green << 8) | blue
}

/// The 4-stop gradient the rods carry: cyan -> green -> yellow -> red over
/// the temperature fraction (30 C .. MAX_TEMPERATURE_C).
fn resource_color(fraction: f64) -> u32 {
    const STOPS: [u32; 4] = [0x66_CC_FF, 0x00_FF_00, 0xFF_FF_00, RED];
    let position = fraction.clamp(0.0, 1.0) * (STOPS.len() - 1) as f64;
    let segment = (position.floor() as usize).min(STOPS.len() - 2);
    lerp_color(
        STOPS[segment],
        STOPS[segment + 1],
        position - segment as f64,
    )
}

/// The ring's rotation speed in revolutions per second, or None when the chip
/// is idle enough to hold still: still below 5%, then three ramps up to 1
/// rev/s. Ported from the old daemon.
fn rotation_revs_per_second(cpu_percent: f64) -> Option<f64> {
    const IDLE_MAX: f64 = 5.0;
    const LOW: f64 = 1.0 / 6.0;
    const MID: f64 = 1.0 / 3.0;
    const HIGH: f64 = 1.0;
    if cpu_percent < IDLE_MAX {
        return None;
    }
    Some(if cpu_percent <= 50.0 {
        LOW + (MID - LOW) * ((cpu_percent - IDLE_MAX) / 45.0)
    } else if cpu_percent < 90.0 {
        MID + (HIGH - MID) * ((cpu_percent - 50.0) / 40.0)
    } else {
        HIGH
    })
}

fn scale_color(color: u32, fraction: f64) -> u32 {
    let fraction = fraction.clamp(0.0, 1.0);
    let channel = |shift: u32| (((color >> shift) & 0xFF) as f64 * fraction).round() as u32;
    (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

/// The gap LED: red = RAM pressure, green = network, blue = disk, each capped
/// at GAP_CAP so the gaps stay dim beside the rods. Ported from the old
/// daemon.
fn gap_color(ram: f64, disk: f64, network: f64) -> u32 {
    let channel = |fraction: f64| (fraction.clamp(0.0, 1.0) * 255.0 * GAP_CAP).round() as u32;
    let red = channel(ram);
    let green = channel(network);
    let blue = channel(disk);
    (red << 16) | (green << 8) | blue
}

/// One rod's brightness: busy slots light half the rods (busy / 2), a
/// saturated model blinks every rod, and everything else holds at 0.5.
fn rod_brightness(rod: usize, bright_rods: usize, saturated: bool, saturated_phase: bool) -> f64 {
    if saturated {
        return if saturated_phase { 1.0 } else { 0.5 };
    }
    if rod < bright_rods { 1.0 } else { 0.5 }
}

/// The 8-LED ring before rotation: rods at even indices, gaps at odd ones.
fn build_pattern(
    temperature_fraction: f64,
    bright_rods: usize,
    saturated: bool,
    saturated_phase: bool,
    gap: u32,
) -> [u32; 8] {
    let rod_color = resource_color(temperature_fraction);
    let mut pattern = [0_u32; 8];
    for rod in 0..RODS {
        pattern[rod * 2] = scale_color(
            rod_color,
            rod_brightness(rod, bright_rods, saturated, saturated_phase),
        );
    }
    for gap_index in 0..RODS {
        pattern[gap_index * 2 + 1] = gap;
    }
    pattern
}

/// Shift the ring clockwise by `offset` LEDs. Ported from the old daemon.
fn rotate(base: &[u32; 8], offset: u32) -> [u32; 8] {
    let offset = (offset % 8) as usize;
    let mut out = [0_u32; 8];
    for index in 0..8 {
        out[index] = base[(index + 8 - offset) % 8];
    }
    out
}

/// What one frame encodes: the router's reach and the pattern's inputs. The
/// thread builds one from the latest snapshot; the tests build one directly.
struct FrameState {
    router_up: bool,
    temperature_fraction: f64,
    bright_rods: usize,
    saturated: bool,
    saturated_phase: bool,
    gap: u32,
}

/// The whole frame for one instant, pure so the tests can pin it: router down
/// is solid red on every LED (issue #5; the old daemon's "down" was a dim
/// pattern -- see the file header); up, the 8-LED pattern rotated by
/// `rotation`, with the LEDs past the ring dark.
fn frame_for(cfg: &Config, state: &FrameState, rotation: u32) -> Vec<u32> {
    let mut colors = vec![OFF; cfg.led_count];
    if state.router_up {
        let base = build_pattern(
            state.temperature_fraction,
            state.bright_rods,
            state.saturated,
            state.saturated_phase,
            state.gap,
        );
        let ring = rotate(&base, rotation);
        colors[..RING].copy_from_slice(&ring);
    } else {
        for c in colors.iter_mut() {
            *c = RED;
        }
    }
    colors
}

#[cfg(test)]
mod tests {
    use super::*;

    // The pattern tests ported from the old daemon (framework-rgb's
    // rods_dim_by_busy_slots, rotation_speed_follows_cpu,
    // gap_channels_are_capped_and_mapped, rotation_shifts_clockwise,
    // scales_color_channels, pattern_alternates_rods_and_gaps,
    // resource_palette_has_expected_stops). The polling tests it carried
    // (percent_encode, chunked decoding, the model/slot filters) went with
    // the poll loop: los's router.rs owns those paths now.

    #[test]
    fn the_disabled_frame_is_dim_white_on_every_led() {
        // stop() writes this frame (white at the lowest intensity, not black:
        // black would read as "no power"). Pinned on the pure frame; the
        // write itself goes through the helper and a test must not touch the
        // real ring.
        let frame = blank_frame(RING + 2);
        assert_eq!(frame.len(), RING + 2);
        assert!(frame.iter().all(|c| *c == DIM_WHITE), "{frame:#010x?}");
        assert_eq!(DIM_WHITE, 0x01_01_01);
    }

    #[test]
    fn the_voice_overlay_sequence_is_blue_then_two_verdict_flashes() {
        use std::time::Duration as D;
        // Listening: solid blue until the expiry (a crashed sender can never
        // freeze the ring).
        let listening = VoiceOverlay::Listening(Instant::now());
        assert_eq!(voice_color(listening, D::ZERO), Some(VOICE_BLUE));
        assert_eq!(
            voice_color(listening, VOICE_LISTENING_MAX - D::from_millis(1)),
            Some(VOICE_BLUE)
        );
        assert_eq!(voice_color(listening, VOICE_LISTENING_MAX), None);
        // The reply window: dim blue while it lasts, then self-clear back to
        // the default pattern.
        let replying = VoiceOverlay::Replying(Instant::now());
        assert_eq!(voice_color(replying, D::ZERO), Some(VOICE_REPLY_BLUE));
        assert_eq!(
            voice_color(replying, VOICE_REPLY_WINDOW - D::from_millis(1)),
            Some(VOICE_REPLY_BLUE)
        );
        assert_eq!(voice_color(replying, VOICE_REPLY_WINDOW), None);
        // The verdict flash: two blinks in its own color, 200 ms each half,
        // then self-clear. Green passes the gate, red drops it.
        for verdict in [VOICE_PASS, RED] {
            let flashing = VoiceOverlay::Flashing {
                at: Instant::now(),
                color: verdict,
            };
            assert_eq!(voice_color(flashing, D::ZERO), Some(verdict));
            assert_eq!(voice_color(flashing, D::from_millis(200)), Some(OFF));
            assert_eq!(voice_color(flashing, D::from_millis(400)), Some(verdict));
            assert_eq!(voice_color(flashing, D::from_millis(600)), Some(OFF));
            assert_eq!(voice_color(flashing, D::from_millis(800)), None);
        }
    }

    #[test]
    fn rods_dim_by_busy_slots() {
        assert_eq!(rod_brightness(0, 0, false, false), 0.5);
        assert_eq!(rod_brightness(0, 1, false, false), 1.0);
        assert_eq!(rod_brightness(1, 1, false, false), 0.5);
        assert_eq!(rod_brightness(2, 3, false, false), 1.0);
        assert_eq!(rod_brightness(3, 3, false, false), 0.5);
        assert_eq!(rod_brightness(0, 0, true, true), 1.0);
        assert_eq!(rod_brightness(3, 4, true, false), 0.5);
    }

    #[test]
    fn rotation_speed_follows_cpu() {
        assert!(rotation_revs_per_second(4.9).is_none());
        assert!((rotation_revs_per_second(5.0).unwrap() - 1.0 / 6.0).abs() < 1e-9);
        assert!((rotation_revs_per_second(50.0).unwrap() - 1.0 / 3.0).abs() < 1e-9);
        assert!((rotation_revs_per_second(90.0).unwrap() - 1.0).abs() < 1e-9);
        assert!((rotation_revs_per_second(100.0).unwrap() - 1.0).abs() < 1e-9);
        let mid = rotation_revs_per_second(27.5).unwrap();
        assert!(mid > 1.0 / 6.0 && mid < 1.0 / 3.0);
    }

    #[test]
    fn gap_channels_are_capped_and_mapped() {
        assert_eq!(gap_color(1.0, 1.0, 1.0), 0x59_59_59);
        assert_eq!(gap_color(1.0, 0.0, 0.0), 0x59_00_00);
        assert_eq!(gap_color(0.0, 0.0, 1.0), 0x00_59_00);
        assert_eq!(gap_color(0.0, 1.0, 0.0), 0x00_00_59);
    }

    #[test]
    fn rotation_shifts_clockwise() {
        let base = [1, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(rotate(&base, 1), [8, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(rotate(&base, 7), [2, 3, 4, 5, 6, 7, 8, 1]);
        assert_eq!(rotate(&base, 8), [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn scales_color_channels() {
        assert_eq!(scale_color(0xFF_80_00, 0.5), 0x80_40_00);
        assert_eq!(scale_color(0x59_59_59, 1.0), 0x59_59_59);
    }

    #[test]
    fn pattern_alternates_rods_and_gaps() {
        let rod = resource_color(0.0);
        let dim = scale_color(rod, 0.5);
        let pattern = build_pattern(0.0, 2, false, false, 0x59_59_59);
        assert_eq!(pattern[0], rod);
        assert_eq!(pattern[2], rod);
        assert_eq!(pattern[4], dim);
        assert_eq!(pattern[6], dim);
        assert_eq!(pattern[1], 0x59_59_59);
        assert_eq!(pattern[3], 0x59_59_59);
        assert_eq!(pattern[5], 0x59_59_59);
        assert_eq!(pattern[7], 0x59_59_59);
    }

    #[test]
    fn resource_palette_has_expected_stops() {
        assert_eq!(resource_color(0.0), 0x66_CC_FF);
        assert_eq!(resource_color(1.0 / 3.0), 0x00_FF_00);
        assert_eq!(resource_color(2.0 / 3.0), 0xFF_FF_00);
        assert_eq!(resource_color(1.0), RED);
    }

    #[test]
    fn the_down_frame_is_solid_red_and_the_up_frame_is_the_rotated_ring() {
        // Issue #5: router down shows solid red on every LED, LEDs past the
        // ring included. Up, the frame is the pattern rotated, ring only.
        let cfg = Config {
            led_count: RING + 2,
            ..Config::from_env()
        };
        let state = |router_up: bool, bright_rods: usize| FrameState {
            router_up,
            temperature_fraction: 0.0,
            bright_rods,
            saturated: false,
            saturated_phase: false,
            gap: 0x59_59_59,
        };
        let down = frame_for(&cfg, &state(false, 0), 3);
        assert_eq!(down.len(), RING + 2);
        assert!(down.iter().all(|c| *c == RED), "{down:?}");
        let up = frame_for(&cfg, &state(true, 2), 1);
        let base = build_pattern(0.0, 2, false, false, 0x59_59_59);
        let ring = rotate(&base, 1);
        assert_eq!(&up[..RING], &ring[..]);
        assert!(up[RING..].iter().all(|c| *c == OFF));
    }
}
