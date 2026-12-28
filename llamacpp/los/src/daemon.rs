// The daemon: one process that watches the router, keeps the two intent files
// (resident snapshot, measured footprints), replays them when the router comes
// up empty, feeds herdr, and answers the control API.
//
// What it replaced, and why they are all here now:
//   * the python snapshot inside the `los` fzf menu (gather),
//   * the los-status python reporter (herdr tab label + sidebar tokens),
//   * los-snapshot.timer + los-snapshot.service (the resident snapshot),
//   * llama-router-restore.service + the los-restore planner (the replay).
// One poll loop instead of three processes polling the same router on their own
// cadences, and one place where "the router restarted" is actually detected
// (the router process's start time), instead of a systemd Wants= hook.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{BufRead, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::util::log;
use crate::remotes::{Remote, RemotePool, RemoteState};
use crate::{
    addons, api, config, fmt, gpu, herdr, hoststats, http, mem, metrics, overrides, proxy, remotes,
    restore, router, state, tts,
};

// ---- the snapshot every view renders -----------------------------------------

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    pub ts: u64,
    pub router_url: String,
    pub router_up: bool,
    pub models: Vec<router::Model>,
    pub gpu: gpu::Gpu,
    pub tts: Option<tts::Tts>,
    pub free_gtt: Option<u64>,
    pub measured: BTreeMap<String, u64>,
    /// True when this snapshot came from the daemon (vs a direct client read).
    pub from_daemon: bool,
    /// Operations in flight right now: loads, unloads and the router restart,
    /// started through the control API from ANY client (the TUI, `los load` in
    /// a shell). The TUI renders these as transient row states, so an op it did
    /// not start itself still shows. Empty when nothing is running.
    #[serde(default)]
    pub ops: Vec<OpInfo>,
    /// Generation speed across the loaded models, tokens/s, from the delta of
    /// the router's cumulative metrics counters. None when the router runs
    /// without --metrics, or nothing has been generated since the last probe.
    #[serde(default)]
    pub tok_s: Option<f64>,
    /// The generation speed history, one sample per daemon loop iteration
    /// (about one per second while something is loaded), oldest first: the
    /// TUI header's sparkline. Empty without --metrics or while nothing is
    /// loaded.
    #[serde(default)]
    pub tok_s_history: Vec<f64>,
    /// The models generating right now and their speed: the TUI header's
    /// slowest/fastest readout. Empty when nothing generates.
    #[serde(default)]
    pub sessions: Vec<SessionSpeed>,
    /// The TUI's warnings panel, filled on every full gather. One detector is
    /// implemented: the rising swap (mem.rs). The rest are planned
    /// (specs/los.md, "Warnings"); the panel reserves its space regardless, so
    /// the layout is final. The TUI's direct-read fallback (daemon down) has
    /// no sample history and therefore no warnings.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// The box-level stats (CPU, RAM, disk, network, temperature) the daemon's
    /// own sampler fills on every full gather -- the raw material the
    /// hardware-feedback addons render (specs/los.md, "Addons"). Zeros on a
    /// direct read that skips the sampler (the TUI's fallback, a client's
    /// gather): only the daemon's tick feeds addons, and it always fills this.
    #[serde(default)]
    pub host: hoststats::Host,
    /// The federated pool (remote-los-federation): one entry per configured
    /// remote los, as the last poll saw it. Empty when no remotes are
    /// configured, or on a direct read that skips the poller (the TUI's
    /// fallback). The daemon fills it every full gather; the request path
    /// (:7080) reads the same data from the shared pool.
    #[serde(default)]
    pub remotes: Vec<RemoteState>,
}

/// One generating model and its current speed, for the TUI's slowest/fastest
/// readout.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct SessionSpeed {
    pub id: String,
    pub tok_s: f64,
}

/// One operation in flight, as the TUI shows it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct OpInfo {
    /// The model id; "" for the router-wide restart, stop and start.
    pub model: String,
    /// loading | unloading | restarting | stopping | starting
    pub phase: String,
    /// Unix seconds when it started -- the TUI shows the elapsed time.
    pub started: u64,
}

fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// One full observation of the box: the router's model list, the GPU sysfs, the
/// Kokoro socket -- probed together, because a slow router must not delay the
/// GPU numbers -- and then the per-model /slots probes (the slow part of a tick)
/// for every loaded model, also together.
pub fn gather(url: &str) -> Snapshot {
    let (models_res, gpu_res, tts_res) = std::thread::scope(|s| {
        let a = s.spawn(|| router::models(url, Duration::from_secs(3)));
        let b = s.spawn(gpu::probe);
        let c = s.spawn(tts::status);
        (
            a.join().ok().flatten(),
            b.join().unwrap_or_default(),
            c.join().ok().flatten(),
        )
    });
    let now = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut snap = Snapshot {
        ts: now,
        router_url: url.to_string(),
        router_up: models_res.is_some(),
        models: models_res.unwrap_or_default(),
        gpu: gpu_res,
        tts: tts_res,
        free_gtt: None,
        measured: state::read_measured(),
        from_daemon: true,
        ops: Vec::new(),
        tok_s: None,
        tok_s_history: Vec::new(),
        sessions: Vec::new(),
        warnings: Vec::new(),
        host: hoststats::Host::default(),
        remotes: Vec::new(),
    };
    snap.free_gtt = gpu::free_gtt(&snap.gpu);

    // Resident GTT in one /proc pass (Linux; empty elsewhere).
    let gtt_map = gpu::resident_gtt_map();
    for m in &mut snap.models {
        m.gtt = gtt_map.get(&m.id).copied().unwrap_or(0);
        m.bytes = m
            .meta_size
            .unwrap_or_else(|| router::weights_bytes(&m.args));
        // The fit verdict needs the measured figure the moment a model is seen
        // resident, not only from the next daemon start on.
        if m.gtt > 0 {
            snap.measured.insert(m.id.clone(), m.gtt);
        }
    }

    // /slots only for models that report "loaded": a probe on a sleeping model
    // would RELOAD its weights (autoload=false guards the unload race, not sleep).
    let loaded: Vec<(usize, String)> = snap
        .models
        .iter()
        .enumerate()
        .filter(|(_, m)| m.state == "loaded")
        .map(|(i, m)| (i, m.id.clone()))
        .collect();
    let probed: Vec<Option<router::Slots>> = std::thread::scope(|s| {
        let handles: Vec<_> = loaded
            .iter()
            .map(|(_, id)| s.spawn(|| router::probe_slots(url, id, Duration::from_secs(3))))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or(None))
            .collect()
    });
    for ((i, _), slots) in loaded.iter().zip(probed) {
        snap.models[*i].slots = slots;
    }
    snap
}

/// Poll every enabled remote's /v1/peers and build the pool state the daemon
/// stores and the request path reads. Runs on every full gather, in parallel
/// with the local observation: a slow remote (a 5 s connect timeout) must not
/// delay the local snapshot. One entry per enabled remote -- up, unsupported
/// (an old los with no /v1/peers) or down -- so the TUI shows a remote that
/// stopped answering instead of dropping it silently.
fn poll_remotes(prev: &[RemoteState]) -> Vec<RemoteState> {
    let configured = remotes::read();
    let enabled: Vec<Remote> = configured
        .remotes
        .into_iter()
        .filter(|r| r.enabled)
        .collect();
    if enabled.is_empty() {
        return Vec::new();
    }
    let now = unix_now() as u64;
    std::thread::scope(|s| {
        let handles: Vec<_> = enabled
            .into_iter()
            .map(|r| {
                let url = r.url.clone();
                let name = r.name();
                s.spawn(move || {
                    let result = remotes::poll(&url, Duration::from_secs(5));
                    (name, url, result)
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .map(|(name, url, result)| {
                let (status, models, free_gtt) = match result {
                    remotes::PollResult::Up { models, free_gtt } => ("up".to_string(), models, free_gtt),
                    remotes::PollResult::Unsupported => ("unsupported".to_string(), Vec::new(), None),
                    remotes::PollResult::Down(e) => {
                        log(&format!("remote {name} ({url}): down -- {e}"));
                        // Keep the last-known list so the TUI keeps the rows,
                        // greyed and badged "down", until the box answers
                        // again. resolve_pool skips down remotes, so the
                        // request path and /v1/models are unaffected.
                        let last = prev
                            .iter()
                            .find(|p| p.name == name)
                            .map(|p| p.models.clone())
                            .unwrap_or_default();
                        ("down".to_string(), last, None)
                    }
                };
                RemoteState {
                    name,
                    url,
                    status,
                    models,
                    free_gtt,
                    last_poll: Some(now),
                }
            })
            .collect()
    })
}

// ---- the load gate ------------------------------------------------------------

/// Bounds how many loads a batch may run at once (LOS_LOAD_PARALLEL). A std
/// counting semaphore: the router parallelizes loads whether we do or not; this
/// only keeps tens-of-GiB pulls from racing each other for RAM and disk.
pub struct LoadGate {
    state: Mutex<usize>,
    cv: Condvar,
}

impl LoadGate {
    pub fn new(permits: usize) -> Self {
        LoadGate {
            state: Mutex::new(permits.max(1)),
            cv: Condvar::new(),
        }
    }
    pub fn acquire(&self) {
        let mut n = self.state.lock().unwrap();
        while *n == 0 {
            n = self.cv.wait(n).unwrap_or_else(|e| e.into_inner());
        }
        *n -= 1;
    }
    pub fn release(&self) {
        let mut n = self.state.lock().unwrap();
        *n += 1;
        self.cv.notify_one();
    }
}

// ---- the daemon ----------------------------------------------------------------

pub struct Daemon {
    pub url: String,
    pub latest: Mutex<Option<Snapshot>>,
    pub gate: LoadGate,
    /// Set while the replay runs: the snapshot file must not record the
    /// (deliberately) empty router mid-replay -- that would erase the very set
    /// the replay is loading.
    pub restoring: AtomicBool,
    pub measured: Mutex<BTreeMap<String, u64>>,
    last_snapshot: Mutex<Option<Vec<String>>>,
    /// What the previous tick saw, for the restart detection: reachable?, the
    /// router process's start time, nothing resident?
    prev: Mutex<Option<(bool, Option<u64>, bool)>>,
    first_tick_done: AtomicBool,
    /// Operations in flight (load/unload/restart), merged into every `status`
    /// reply so a TUI shows ops started from any shell.
    pub ops: Mutex<Vec<OpInfo>>,
    /// The generation speeds: the current total, the per-model rates, the
    /// history for the TUI's sparkline and the generating models. Refreshed
    /// every loop iteration (about one second) by sample_speed, merged into
    /// every `status` reply.
    speed: Mutex<Speed>,
    /// Swap samples for the rising-swap warning: (unix secs, used, total),
    /// pruned to mem::WINDOW_SECS on every gather.
    swap_samples: Mutex<VecDeque<mem::Sample>>,
    /// The box-level sampler (CPU and the disk/network rates need the previous
    /// sample): one instance, advanced on every full gather; its result rides
    /// in the snapshot's `host` field for the addons.
    host_sampler: Mutex<hoststats::Sampler>,
    /// The compiled-in hardware-feedback addons (features; empty on a build
    /// without them). Started once in run(); every gather hands them the
    /// snapshot.
    pub addons: Vec<Box<dyn addons::HardwareAddon>>,
    /// The addons that are OFF right now: disabled at runtime (the TUI's
    /// plugins popup, `los addon <name> off`) or the ones whose start()
    /// failed. Loaded from the prefs file at startup; every explicit toggle
    /// rewrites it, so the state survives a daemon restart. The tick skips
    /// these in on_tick (see tick()).
    pub disabled: Mutex<HashSet<String>>,
    /// The SSE subscription's wake-up: set on every model event (and on every
    /// reconnect, because the router may have restarted while the feed was
    /// down). The main loop drains it; a set flag means "gather now".
    pub sse_wake: Arc<AtomicBool>,
    /// The federated pool (remote-los-federation): the last poll of every
    /// enabled remote los, refreshed on every full gather. The request path
    /// (:7080) reads it through a clone of this Arc, so the TUI, /v1/models
    /// and the forward target never disagree about who serves a model.
    pub pool: Arc<Mutex<RemotePool>>,
}

/// The speed sampler's state. One sample per loop iteration: the router's
/// cumulative `tokens_predicted_total` counters, diffed per model against the
/// previous sample. Per-model diffs (not one summed counter) so a model coming
/// or going only resets THAT model's rate -- the old summed rule dropped the
/// whole readout whenever the loaded set changed.
#[derive(Default)]
struct Speed {
    /// id -> (unix secs, predicted tokens) at the previous sample.
    prev: BTreeMap<String, (f64, u64)>,
    /// id -> (unix secs, decoded tokens summed over the busy slots) at the
    /// previous sample: the live `n_decoded` readout from /slots, which
    /// advances DURING generation. The prometheus counters above only move
    /// when a request ends (llama.cpp flushes them on slot release), so the
    /// live readout is the rate source while a model generates -- thinking
    /// tokens included.
    slot_prev: BTreeMap<String, (f64, u64)>,
    /// The current per-model rate, tokens/s.
    rates: BTreeMap<String, f64>,
    /// The total rate history, oldest first (capped at HISTORY_CAP).
    history: VecDeque<f64>,
    total: Option<f64>,
    /// The generating models (busy slots) and their rates, for the TUI.
    sessions: Vec<SessionSpeed>,
}

/// How many speed samples the history keeps (about one minute at the one
/// second cadence): the TUI's sparkline shows the tail of it.
const HISTORY_CAP: usize = 60;

impl Daemon {
    fn op_begin(&self, model: &str, phase: &str) {
        let mut ops = self.ops.lock().unwrap();
        ops.retain(|o| o.model != model);
        ops.push(OpInfo {
            model: model.to_string(),
            phase: phase.to_string(),
            started: unix_now() as u64,
        });
    }
    fn op_end(&self, model: &str) {
        self.ops.lock().unwrap().retain(|o| o.model != model);
    }
    /// Whether an addon is ON: the disabled set (runtime toggles + prefs file)
    /// is the single source of truth, consulted by the tick and by the addon
    /// ops.
    fn addon_enabled(&self, name: &str) -> bool {
        !self.disabled.lock().unwrap().contains(name)
    }
}

fn resident_ids(snap: &Snapshot) -> Vec<String> {
    snap.models
        .iter()
        .filter(|m| router::is_resident(&m.state))
        .map(|m| m.id.clone())
        .collect()
}

/// One full gather plus every background job that hangs off the observation.
/// The main loop calls this on an SSE event, a slot flip, or the heartbeat --
/// not blindly on a timer.
fn tick(d: &Arc<Daemon>) {
    // The local observation and the remote polls run together: a slow remote
    // must not delay the local snapshot (remote-los-federation).
    let url = d.url.clone();
    // The previous pool, so a remote that just went down keeps its last-known
    // model list for the TUI's greyed rows (specs/los.md, Remote los).
    let prev = { d.pool.lock().unwrap().remotes.clone() };
    let (mut snap, remote_states) = std::thread::scope(|s| {
        let g = s.spawn(move || gather(&url));
        let p = s.spawn(move || poll_remotes(&prev));
        (g.join().expect("gather thread"), p.join().unwrap_or_default())
    });
    // The shared pool the request path (:7080) reads: one source of truth for
    // who serves a model, so the TUI, /v1/models and the forward target agree.
    {
        let mut pool = d.pool.lock().unwrap();
        pool.remotes = remote_states.clone();
    }
    snap.remotes = remote_states;
    let resident = resident_ids(&snap);

    // Measured footprints: every model seen resident records what it pinned.
    if snap.router_up {
        let mut changed = false;
        {
            let mut measured = d.measured.lock().unwrap();
            for m in &snap.models {
                if m.gtt > 0 && measured.get(&m.id).copied() != Some(m.gtt) {
                    measured.insert(m.id.clone(), m.gtt);
                    changed = true;
                }
            }
        }
        if changed {
            state::write_measured(&d.measured.lock().unwrap());
        }
    }

    // The resident snapshot. A router that does not ANSWER is not a router that
    // was drained: writing an empty file through a kill or a restart window
    // would erase the very thing to resume.
    if snap.router_up && !d.restoring.load(Ordering::Relaxed) {
        let prev = d.last_snapshot.lock().unwrap().clone();
        if prev.as_deref() != Some(resident.as_slice()) {
            state::write_snapshot(&resident);
            *d.last_snapshot.lock().unwrap() = Some(resident.clone());
            let desc = if resident.is_empty() {
                "nothing".to_string()
            } else {
                resident.join(", ")
            };
            log(&format!(
                "snapshot: {} -> {}",
                config::state_file().display(),
                desc
            ));
        }
    }

    // The replay: when the router comes up with nothing resident, load the
    // profile plus the recorded set. Three triggers, one meaning ("it restarted
    // or we just arrived"):
    //   * the router process's start time changed (Linux),
    //   * it was unreachable last tick and answers now,
    //   * this is the daemon's first tick and the router already answers.
    let nothing_resident = resident.is_empty();
    let prev_state = *d.prev.lock().unwrap();
    let router_gen = gpu::router_generation();
    let gen_changed = match (&prev_state, router_gen) {
        (Some((_, Some(was_gen), _)), Some(now)) => was_gen != &now,
        _ => false,
    };
    let came_up = snap.router_up && prev_state.as_ref().map(|(up, _, _)| !up).unwrap_or(false);
    let first_arrival = !d.first_tick_done.load(Ordering::Relaxed) && snap.router_up;
    let restarted = gen_changed || came_up || first_arrival;
    if snap.router_up
        && nothing_resident
        && restarted
        && config::restore_enabled()
        && !d.restoring.load(Ordering::Relaxed)
    {
        d.restoring.store(true, Ordering::Relaxed);
        log("router came up empty -- replaying the startup profile + snapshot");
        let (lines, ok) = restore::run(&d.url);
        for l in &lines {
            log(l);
        }
        if !ok {
            log(
                "replay finished with failures -- the box is out of memory or the router is unhealthy",
            );
        }
        d.restoring.store(false, Ordering::Relaxed);
        // The replay changed the resident set; take a fresh observation so the
        // next tick does not read the replay as "still empty" and start over.
        let after = gather(&d.url);
        let ids = resident_ids(&after);
        state::write_snapshot(&ids);
        *d.last_snapshot.lock().unwrap() = Some(ids);
    }
    d.first_tick_done.store(true, Ordering::Relaxed);
    *d.prev.lock().unwrap() = Some((snap.router_up, router_gen, nothing_resident));

    // The speed sampler runs on its own cadence (every loop iteration, see
    // sample_speed); the snapshot carries the last gather's ops.
    snap.ops = d.ops.lock().unwrap().clone();

    // The box stats (CPU, RAM, disk, network, temperature) and the live speed
    // ride in the stored snapshot: the addons render them, and `los status`
    // would re-merge the speed anyway (op_status), so merging here keeps one
    // set of values for every reader. The sampler diffs against its own
    // previous sample, so the gather cadence (SSE wake, slot flip, heartbeat)
    // only changes the window the rates cover.
    snap.host = d.host_sampler.lock().unwrap().sample();
    {
        let speed = d.speed.lock().unwrap();
        snap.tok_s = speed.total;
        snap.tok_s_history = speed.history.iter().copied().collect();
        snap.sessions = speed.sessions.clone();
    }

    // The swap warning (specs/los.md, Warnings #3): keep one minute of swap
    // samples and warn when the box's swap usage is climbing -- a static
    // footprint never fires, only the rise within the window does.
    {
        let now = unix_now() as u64;
        let mut samples = d.swap_samples.lock().unwrap();
        samples.retain(|(t, _, _)| now.saturating_sub(*t) <= mem::WINDOW_SECS);
        if let Some(sw) = mem::read() {
            samples.push_back((now, sw.used, sw.total));
        }
        if let Some(w) = mem::rising_warning(&samples, now) {
            snap.warnings = vec![w];
        }
    }

    *d.latest.lock().unwrap() = Some(snap.clone());

    // herdr: tab label + sidebar tokens. Best-effort; herdr::report no-ops when
    // there is no herdr binary or no session. The TTL is 5x the heartbeat: a
    // quiet box refreshes on the heartbeat alone, and slot flips wake a full
    // gather (and therefore a report) sooner.
    herdr::report(&snap, config::heartbeat());

    // The addons: hardware feedback (keyboard LEDs, LCDs, ...) renders the
    // same snapshot. Best-effort by contract (src/addons.rs): an addon keeps
    // its on_tick cheap and gives heavy work to a thread it owns; a panicking
    // addon is a bug in the addon, not something the daemon can catch. The
    // disabled ones (runtime toggles, prefs file, failed starts) are skipped:
    // "off" means no ticks, not ticks the addon must filter itself.
    for a in &d.addons {
        if d.addon_enabled(a.name()) {
            a.on_tick(&snap);
        }
    }
}

/// The generation speed sampler, run on EVERY loop iteration (about one
/// second): the router's cumulative `tokens_predicted_total` counters, diffed
/// per loaded model against the previous sample. The per-model rate feeds the
/// total (the TUI header's tok/s and sparkline) and the slowest/fastest
/// readout (the models with busy slots). None when the router runs without
/// --metrics (every probe fails): the last readout stays rather than flicker.
fn sample_speed(d: &Arc<Daemon>) {
    // The loaded set and the busy set from the latest snapshot, cloned under
    // their lock and released before anything else runs.
    let (loaded, busy): (Vec<String>, Vec<String>) = {
        let latest = d.latest.lock().unwrap();
        let models = latest
            .as_ref()
            .map(|s| s.models.as_slice())
            .unwrap_or_default();
        (
            models
                .iter()
                .filter(|m| m.state == "loaded")
                .map(|m| m.id.clone())
                .collect(),
            models
                .iter()
                .filter(|m| m.is_generating())
                .map(|m| m.id.clone())
                .collect(),
        )
    };
    // The probes run BEFORE the speed lock is taken: each is an HTTP call of
    // up to 2 s and the sampler runs every loop iteration, so a status reader
    // (the "status" op below, the TUI) must not queue behind them.
    let samples: Vec<(String, Option<metrics::Totals>)> = std::thread::scope(|s| {
        let handles: Vec<_> = loaded
            .iter()
            .map(|id| {
                let url = d.url.clone();
                let id = id.clone();
                s.spawn(move || {
                    let totals = metrics::fetch(&url, &id, Duration::from_secs(2));
                    (id, totals)
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    // The live decoded counts for the busy models, probed the same way: the
    // prometheus counters are flat during generation, so the rate while a
    // model generates comes from the slots' n_decoded diff.
    let live: Vec<(String, Option<u64>)> = std::thread::scope(|s| {
        let handles: Vec<_> = busy
            .iter()
            .map(|id| {
                let url = d.url.clone();
                let id = id.clone();
                s.spawn(move || {
                    let n = router::live_decoded(&url, &id, Duration::from_secs(2));
                    (id, n)
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let mut speed = d.speed.lock().unwrap();
    if loaded.is_empty() {
        speed.prev.clear();
        speed.slot_prev.clear();
        // Nothing loaded: the sampler is idle, keep the readouts empty.
        speed.rates.clear();
        speed.total = None;
        speed.sessions.clear();
        return;
    }
    let now = unix_now();
    let mut answered = false;
    let mut prev = BTreeMap::new();
    let mut rates: BTreeMap<String, f64> = BTreeMap::new();
    for (id, totals) in samples {
        let Some(t) = totals else { continue };
        answered = true;
        prev.insert(id.clone(), (now, t.predicted));
        if let Some((was_ts, was_predicted)) = speed.prev.get(&id) {
            let dt = now - was_ts;
            // A counter that went backwards is a child restart, not a speed.
            if dt > 0.5 && t.predicted >= *was_predicted {
                rates.insert(id, (t.predicted - was_predicted) as f64 / dt);
            }
        }
    }
    if !answered {
        // No model answered /metrics: the router runs without --metrics, or it
        // is mid-restart. Keep the last readout rather than flickering it away.
        return;
    }
    // The live rates for the busy models replace the flat counter diffs: the
    // n_decoded sum that went backwards means a new request started on the
    // slot (the count resets per request), not a speed -- re-baseline and let
    // the next sample read it.
    let mut slot_prev = BTreeMap::new();
    for (id, n) in live {
        let Some(n) = n else { continue };
        if let Some((was_ts, was_n)) = speed.slot_prev.get(&id) {
            let dt = now - was_ts;
            if dt > 0.5 && n >= *was_n {
                rates.insert(id.clone(), (n - *was_n) as f64 / dt);
            }
        }
        slot_prev.insert(id, (now, n));
    }
    speed.slot_prev = slot_prev;
    let total: f64 = rates.values().sum();
    speed.prev = prev;
    speed.rates = rates.clone();
    speed.total = Some(total);
    speed.history.push_back(total);
    while speed.history.len() > HISTORY_CAP {
        speed.history.pop_front();
    }
    speed.sessions = busy
        .iter()
        .filter_map(|id| {
            rates.get(id).map(|v| SessionSpeed {
                id: id.clone(),
                tok_s: *v,
            })
        })
        .collect();
}

/// The daemon's dispatch table: one named op function per arm, so each op
/// can be read, reviewed and tested on its own. The closure is only the
/// routing layer.
fn dispatch(d: Arc<Daemon>) -> impl Fn(Value) -> Value + Send + Sync {
    move |req: Value| -> Value {
        let op = req.get("op").and_then(|v| v.as_str()).unwrap_or("");
        match op {
            "ping" => api::ok_reply(),
            "status" => op_status(&d),
            "load" => op_load(&d, &req),
            "unload" => op_unload(&d, &req),
            "delete" => op_delete(&d, &req),
            "drain" => drain(&d.url, false),
            "drain-idle" => drain(&d.url, true),
            "restart" => op_restart(&d),
            "router-stop" => op_router_stop(&d),
            "router-start" => op_router_start(&d),
            "snapshot" => op_snapshot(&d),
            "tts" => op_tts(&req),
            "check" => op_check(&d),
            "addons" => op_addons(&d),
            "addon" => op_addon(&d, &req),
            "overlay" => op_overlay(&d, &req),
            "monitoring" => op_monitoring(&d, &req),
            "voice" => op_voice(&d, &req),
            "huggingface" => op_huggingface(&d, &req),
            _ => api::error_reply(format!("unknown op: {op}")),
        }
    }
}

/// The latest snapshot plus the live ops and the live speed: what every
/// `los status` reader sees, merged at reply time so a TUI never shows a
/// stale "loading".
fn op_status(d: &Daemon) -> Value {
    let latest = d.latest.lock().unwrap().clone();
    match latest {
        Some(mut s) => {
            // Ops change on the API threads, between gathers: merge
            // the live ones (and the live speed) into the reply so a
            // TUI never shows a stale "loading" or misses one. The
            // speed samples every second, so it is merged live too.
            s.ops = d.ops.lock().unwrap().clone();
            let speed = d.speed.lock().unwrap();
            s.tok_s = speed.total;
            s.tok_s_history = speed.history.iter().copied().collect();
            s.sessions = speed.sessions.clone();
            drop(speed);
            json!({"ok": true, "snapshot": s, "version": crate::VERSION, "build_secs": crate::build_secs()})
        }
        None => api::error_reply("the daemon has not observed the router yet"),
    }
}

/// The compiled-in addons and their runtime state, in registration order:
/// what the TUI's ^P palette (plugins entry) and `los addons` list.
fn op_addons(d: &Daemon) -> Value {
    let disabled = d.disabled.lock().unwrap();
    let addons: Vec<Value> = d
        .addons
        .iter()
        .map(|a| json!({"name": a.name(), "enabled": !disabled.contains(a.name())}))
        .collect();
    json!({"ok": true, "addons": addons})
}

/// Enable or disable one addon by name. Enabling starts it (a start failure
/// refuses the toggle and leaves it disabled); disabling stops it -- a stop
/// failure is logged but still counts as disabled, the user's intent wins.
/// Every explicit toggle rewrites the prefs file, so the state survives a
/// daemon restart.
fn op_addon(d: &Daemon, req: &Value) -> Value {
    let name = req.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let Some(enable) = req.get("enable").and_then(|v| v.as_bool()) else {
        return api::error_reply("no enable flag given");
    };
    let Some(a) = d.addons.iter().find(|a| a.name() == name) else {
        return api::error_reply(format!("no addon '{name}' in this build"));
    };
    if enable {
        if !d.addon_enabled(name) {
            match a.start() {
                Ok(()) => {}
                Err(e) => {
                    log(&format!("addon {name} still disabled: {e}"));
                    return api::error_reply(e);
                }
            }
        }
        d.disabled.lock().unwrap().remove(name);
    } else {
        if let Err(e) = a.stop() {
            log(&format!("addon {name} stop failed: {e}"));
        }
        d.disabled.lock().unwrap().insert(name.to_string());
    }
    state::write_disabled_addons(&d.disabled.lock().unwrap().clone());
    log(&format!(
        "addon {name} {}",
        if enable { "enabled" } else { "disabled" }
    ));
    json!({"ok": true})
}

/// The huggingface addon's control surface (specs/huggingface.md): search,
/// details, download, job, cancel. An addon that is off (the plugins popup)
/// refuses the request; one that is not compiled in says so.
fn op_huggingface(d: &Daemon, req: &Value) -> Value {
    for addon in d.addons.iter() {
        if addon.name() == "huggingface" {
            if !d.addon_enabled("huggingface") {
                return api::error_reply(
                    "the huggingface addon is off -- enable it in the plugins popup (^P)",
                );
            }
            return match addon.api(req) {
                Some(reply) => reply,
                None => api::error_reply("the huggingface addon is off"),
            };
        }
    }
    api::error_reply("the huggingface addon is not compiled into this build")
}

/// The monitoring addon's control surface (`los monitoring`, and the TUI's
/// monitoring view): route the request to the addon named "monitoring" and
/// reply with whatever it returns. When the addon is not compiled in (the
/// feature is off) or is off, say so -- the view degrades to a notice, never
/// a crash. See specs/monitoring.md.
fn op_monitoring(d: &Daemon, req: &Value) -> Value {
    for addon in d.addons.iter() {
        if addon.name() == "monitoring" {
            return match addon.api(req) {
                Some(reply) => reply,
                None => api::error_reply("the monitoring addon is off"),
            };
        }
    }
    api::error_reply("monitoring is not compiled into this build")
}

/// The voice addon's control surface (`los voice`, specs/voice.md): route the
/// request to the addon named "voice" and reply with whatever it returns.
/// When the addon is not compiled in (the feature is off), say so -- the CLI
/// reports the error, never a crash.
fn op_voice(d: &Daemon, req: &Value) -> Value {
    for addon in d.addons.iter() {
        if addon.name() == "voice" {
            return match addon.api(req) {
                Some(reply) => reply,
                None => api::error_reply("the voice addon is off"),
            };
        }
    }
    api::error_reply("no addon 'voice' in this build")
}

/// Push one overlay event to every compiled-in addon (`los overlay <event>`).
/// The addons own their own animations; the event only records intent
/// (see HardwareAddon::on_overlay). An event no addon understands is refused:
/// every addon's rejection is collected into the reply. The voice sequence is
/// the first sender -- micd drives `listening` / `done` / `clear`.
fn op_overlay(d: &Daemon, req: &Value) -> Value {
    let event = req.get("event").and_then(|v| v.as_str()).unwrap_or("");
    if event.is_empty() {
        return api::error_reply("no overlay event given");
    }
    let mut refused: Vec<String> = Vec::new();
    let mut sent: Vec<String> = Vec::new();
    for a in d.addons.iter() {
        // Disabled addons are off end to end ("off" means no ticks): an
        // overlay event must not wake one up or pretend to render.
        if !d.addon_enabled(a.name()) {
            continue;
        }
        match a.on_overlay(event) {
            Ok(()) => sent.push(a.name().to_string()),
            Err(e) => refused.push(format!("{}: {e}", a.name())),
        }
    }
    if sent.is_empty() {
        if refused.is_empty() {
            return api::error_reply("no addon is enabled to receive the event");
        }
        return api::error_reply(refused.join("; "));
    }
    // Partial refusals are logged, not failed -- one addon missing the
    // event must not hide the others' success.
    for r in &refused {
        log(&format!("overlay {event}: refused by {r}"));
    }
    log(&format!("overlay {event} -> {}", sent.join(", ")));
    json!({"ok": true})
}

/// Load one model through the load gate and wait for the router's verdict.
/// Where this id is served from, by the same resolution as the request path:
/// the local router plus every up remote, the serve-from pin applied. None
/// when no box lists the id. The daemon's pool may lag the request path's by
/// one tick; for a load decision that is fine.
fn merged_serve(d: &Daemon, id: &str) -> Option<remotes::Serve> {
    let local = d
        .latest
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.models.clone())
        .unwrap_or_default();
    let pool = d.pool.lock().unwrap().clone();
    let pins: HashMap<String, String> = overrides::read().serve_from.into_iter().collect();
    remotes::resolve_pool(&local, &d.url, &config::local_name(), &pool, &pins)
        .into_iter()
        .find(|s| s.id == id)
}

fn op_load(d: &Daemon, req: &Value) -> Value {
    let id = req.get("model").and_then(|v| v.as_str()).unwrap_or("");
    if id.is_empty() {
        return api::error_reply("no model given");
    }
    // A model a remote box serves: the serving box decides. Load it there --
    // the hub holds no files for it, and its slots are not the remote's, so
    // the local load gate is not taken. The remote los applies its own gate.
    if let Some(serve) = merged_serve(d, id) {
        if serve.peer.is_some() {
            d.op_begin(id, "loading");
            let result: Result<String, String> = (|| {
                router::load(&serve.url, id, Duration::from_secs(30))?;
                router::wait_loaded(&serve.url, id, Duration::from_secs(5))
            })();
            d.op_end(id);
            return match result {
                Ok(s) => {
                    log(&format!("op: load {id} on {} -> {s}", serve.label()));
                    json!({"ok": true, "state": s})
                }
                Err(e) => {
                    log(&format!("op: load {id} on {} FAILED: {e}", serve.label()));
                    api::error_reply(e)
                }
            };
        }
    }
    d.op_begin(id, "loading");
    d.gate.acquire();
    let result: Result<String, String> = (|| {
        router::load(&d.url, id, Duration::from_secs(30))?;
        let final_state = router::wait_loaded(&d.url, id, Duration::from_secs(5))?;
        Ok(final_state)
    })();
    d.gate.release();
    d.op_end(id);
    match result {
        Ok(s) => {
            log(&format!("op: load {id} -> {s}"));
            json!({"ok": true, "state": s})
        }
        Err(e) => {
            log(&format!("op: load {id} FAILED: {e}"));
            api::error_reply(e)
        }
    }
}

/// Unload one model; the refusal reason (if any) is the reply's error.
fn op_unload(d: &Daemon, req: &Value) -> Value {
    let id = req.get("model").and_then(|v| v.as_str()).unwrap_or("");
    // A model a remote box serves: unload it there. The hub holds no files for
    // it; the serving box decides.
    if let Some(serve) = merged_serve(d, id) {
        if serve.peer.is_some() {
            d.op_begin(id, "unloading");
            let result = router::unload(&serve.url, id, Duration::from_secs(30));
            d.op_end(id);
            return match result {
                Ok(()) => {
                    log(&format!("op: unload {id} on {} -> ok", serve.label()));
                    api::ok_reply()
                }
                Err(e) => {
                    log(&format!("op: unload {id} on {} FAILED: {e}", serve.label()));
                    api::error_reply(e)
                }
            };
        }
    }
    d.op_begin(id, "unloading");
    let result = router::unload(&d.url, id, Duration::from_secs(30));
    d.op_end(id);
    match result {
        Ok(()) => {
            log(&format!("op: unload {id} -> ok"));
            api::ok_reply()
        }
        Err(e) => {
            log(&format!("op: unload {id} FAILED: {e}"));
            api::error_reply(e)
        }
    }
}

/// The delete chain: unload a resident model, delete the files, drop the
/// preset section, forget the id in the snapshot, the measured cache and the
/// overrides, then rescan. Every step that can fail is reported; the id only
/// leaves the intent files once the files and the section are gone.
fn op_delete(d: &Daemon, req: &Value) -> Value {
    let id = req.get("model").and_then(|v| v.as_str()).unwrap_or("");
    if id.is_empty() {
        return api::error_reply("no model given");
    }
    // A fresh observation: the busy check reads the probed slots,
    // and the card carries the --model path the files resolve from.
    let snap = gather(&d.url);
    let Some(m) = snap.models.iter().find(|m| m.id == id).cloned() else {
        return api::error_reply(format!("the router does not serve {id}"));
    };
    // Generating: the delete would kill the request in flight.
    if m.is_generating() {
        return api::error_reply(format!(
            "{id} is generating -- wait for the request to finish"
        ));
    }
    // Resident: the child goes first, or the router keeps a deleted
    // inode. A busy model the gather missed refuses the unload here,
    // and that refusal is the delete's refusal.
    if router::is_resident(&m.state) {
        d.op_begin(id, "unloading");
        let r = router::unload(&d.url, id, Duration::from_secs(30));
        d.op_end(id);
        if let Err(e) = r {
            log(&format!("op: delete {id} FAILED (unload): {e}"));
            return api::error_reply(format!("unload failed ({e}) -- nothing deleted"));
        }
    }
    d.op_begin(id, "deleting");
    let files_res = router::delete_model_files(&m.args, id);
    // The preset section goes with the files: the router lists every
    // section even without a file, so leaving it would keep the id
    // served (the 2026-12-18 gpt-oss case).
    let section_res = config::remove_preset_section(id);
    d.op_end(id);
    let mut errors: Vec<String> = Vec::new();
    let freed = match files_res {
        Ok(n) => n,
        Err(e) => {
            errors.push(e);
            0
        }
    };
    let section_removed = match section_res {
        Ok(b) => b,
        Err(e) => {
            errors.push(e);
            false
        }
    };
    if !errors.is_empty() {
        log(&format!("op: delete {id} FAILED: {}", errors.join("; ")));
        return api::error_reply(errors.join("; "));
    }
    // The id is gone from disk and from the ini: drop it from the
    // resident snapshot NOW (the next tick would rewrite it anyway,
    // but a router restart in this window must not replay a model
    // whose files are gone -- a failed load stops the whole replay),
    // and from the measured cache and the autorouter overrides, so
    // nothing loads it back.
    if let Some(ids) = state::read_snapshot()
        && ids.iter().any(|x| x == id)
    {
        let kept: Vec<String> = ids.into_iter().filter(|x| x != id).collect();
        state::write_snapshot(&kept);
        *d.last_snapshot.lock().unwrap() = Some(kept);
    }
    {
        let mut measured = d.measured.lock().unwrap();
        if measured.remove(id).is_some() {
            state::write_measured(&measured);
        }
    }
    overrides::forget(id);
    // Let the router drop the id from its list. Best effort: the
    // next rescan or restart picks the model up as gone either way.
    if let Err(e) = router::reload(&d.url, Duration::from_secs(15)) {
        log(&format!("op: delete {id} -- rescan skipped: {e}"));
    }
    log(&format!(
        "op: delete {id} -> {}{}",
        if freed > 0 {
            format!("freed {}", fmt::gib(freed))
        } else {
            "nothing left on disk".to_string()
        },
        if section_removed {
            " (preset section removed)"
        } else {
            ""
        }
    ));
    json!({"ok": true, "freed": freed})
}

/// Restart the router unit and wait for it to answer again.
fn op_restart(d: &Daemon) -> Value {
    d.op_begin("", "restarting");
    let result = restart_router();
    d.op_end("");
    match result {
        Ok(()) => {
            log(&format!("op: restart {} -> ok", config::router_unit()));
            api::ok_reply()
        }
        Err(e) => {
            log(&format!("op: restart FAILED: {e}"));
            api::error_reply(e)
        }
    }
}

/// Force a fresh observation and record the resident set in the snapshot
/// file NOW (the next tick would rewrite it anyway).
fn op_snapshot(d: &Daemon) -> Value {
    let snap = gather(&d.url);
    if snap.router_up {
        let ids = resident_ids(&snap);
        state::write_snapshot(&ids);
        *d.last_snapshot.lock().unwrap() = Some(ids.clone());
        json!({"ok": true, "resident": ids})
    } else {
        api::error_reply(format!("{} did not answer /v1/models", d.url))
    }
}

/// The Kokoro sub-API: status, load, unload.
fn op_tts(req: &Value) -> Value {
    let action = req
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("status");
    match action {
        "status" => match tts::status() {
            Some(t) => json!({"ok": true, "tts": t}),
            None => api::error_reply("no kokoro daemon on this box"),
        },
        "load" | "unload" => match tts::control(action) {
            Ok(()) => api::ok_reply(),
            Err(e) => api::error_reply(e),
        },
        _ => api::error_reply(format!("unknown tts action: {action}")),
    }
}

/// The preset ini vs the router's list: ids the ini serves without files
/// (dead) and files the router serves without a section (sectionless).
fn op_check(d: &Daemon) -> Value {
    let ini = config::preset_ini();
    let sections = gpu::ini_sections(&ini);
    let Some(entries) = router::list(&d.url, Duration::from_secs(5)) else {
        return api::error_reply(format!("{} did not answer /v1/models", d.url));
    };
    let mut ids: Vec<String> = entries
        .iter()
        .filter_map(|e| e.get("id").and_then(|v| v.as_str()).map(String::from))
        .collect();
    ids.sort();
    let mut dead: Vec<String> = sections
        .iter()
        .filter(|s| !ids.contains(s))
        .cloned()
        .collect();
    dead.sort();
    let mut sectionless: Vec<String> = ids
        .iter()
        .filter(|i| !sections.contains(i))
        .cloned()
        .collect();
    sectionless.sort();
    json!({"ok": true, "ini": ini.display().to_string(), "dead": dead, "sectionless": sectionless})
}

/// Both drain ops, one body: the target list is the only difference --
/// `drain` unloads everything resident, `drain-idle` only the loaded models
/// whose slots are all free (a generating model and an unknown slot state are
/// left alone). Kokoro rides along when nothing is speaking, in both.
///
/// A refused unload keeps its reason (`{model}: {reason}`) in both: the old
/// drain-idle collected bare ids wrapped in "could not unload", and dropped a
/// failed kokoro unload entirely -- a silent failure is worse than a refused
/// op.
fn drain(url: &str, idle: bool) -> Value {
    let snap = gather(url);
    let targets: Vec<String> = if idle {
        snap.models
            .iter()
            .filter(|m| m.state == "loaded" && m.slots.map(|s| s.busy == 0).unwrap_or(false))
            .map(|m| m.id.clone())
            .collect()
    } else {
        resident_ids(&snap)
    };
    let mut errors = Vec::new();
    let mut drained = 0usize;
    let mut names: Vec<String> = Vec::new();
    for m in &targets {
        match router::unload(url, m, Duration::from_secs(30)) {
            Ok(()) => {
                drained += 1;
                names.push(m.clone());
            }
            Err(e) => errors.push(format!("{m}: {e}")),
        }
    }
    // Kokoro: one sentence at a time, so it owns a single slot; unload it
    // only when nothing is speaking.
    if let Some(t) = &snap.tts
        && t.loaded
        && t.busy == 0
    {
        match tts::control("unload") {
            Ok(()) => {
                drained += 1;
                names.push("kokoro".into());
            }
            Err(e) => errors.push(format!("kokoro: {e}")),
        }
    }
    // The one line that answers "what drained the box" -- kokoro included:
    // without it, an unload from a drain left no trace.
    log(&format!(
        "op: {}{} -> {} ({})",
        if idle { "drain-idle" } else { "drain" },
        if errors.is_empty() {
            ""
        } else {
            " with errors"
        },
        drained,
        names.join(", ")
    ));
    if errors.is_empty() {
        json!({"ok": true, "drained": drained})
    } else {
        api::error_reply(errors.join("; "))
    }
}

/// Restart the router daemon, reachable or not -- the way to bring back a router
/// the header lists as unreachable, or to pick up an editable .ini. Every model is
/// unloaded by this: in-flight requests die and all cached contexts are gone.
fn restart_router() -> Result<(), String> {
    config::restart_service(config::router_unit())?;
    wait_router_up("restart")
}

/// Wait for the router to answer /v1/models again (the old menu waited up to
/// 30 s). `after` names the action in the error (restart, start).
fn wait_router_up(after: &str) -> Result<(), String> {
    let url = config::router_url();
    for _ in 0..60 {
        if router::list(&url, Duration::from_secs(2)).is_some() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(format!(
        "the router did not answer /v1/models within 30 s of the {after}"
    ))
}

/// Stop the router unit. The los daemon itself keeps running by design: it
/// records the intent and replays it when the router comes back (see the
/// replay triggers). Stopping an already-stopped router is a success.
fn op_router_stop(d: &Daemon) -> Value {
    d.op_begin("", "stopping");
    let result = config::stop_service(config::router_unit());
    d.op_end("");
    match result {
        Ok(()) => {
            log(&format!("op: stop {} -> ok", config::router_unit()));
            api::ok_reply()
        }
        Err(e) => {
            log(&format!("op: stop FAILED: {e}"));
            api::error_reply(e)
        }
    }
}

/// Start the router unit and wait for it to answer again, like the restart
/// op. Starting an already-running router is a success.
fn op_router_start(d: &Daemon) -> Value {
    d.op_begin("", "starting");
    let result =
        config::start_service(config::router_unit()).and_then(|()| wait_router_up("start"));
    d.op_end("");
    match result {
        Ok(()) => {
            log(&format!("op: start {} -> ok", config::router_unit()));
            api::ok_reply()
        }
        Err(e) => {
            log(&format!("op: start FAILED: {e}"));
            api::error_reply(e)
        }
    }
}

pub fn run() -> i32 {
    let url = config::router_url();
    let socket = config::socket_path();
    log(&format!(
        "los {} starting -- router {url}, socket {}",
        crate::VERSION,
        socket.display()
    ));
    // The disabled set first: the addon startup below consults it, and the
    // prefs file is the user's intent (the TUI's ^P palette, `los addon ...
    // on|off`), so a disable survives this restart.
    let disabled = Mutex::new(state::read_disabled_addons());
    let addons = {
        // The compiled-in hardware-feedback addons (features; empty on a box
        // built without them). A start() failure disables that addon and is
        // logged: the daemon runs on without it. Addons the prefs file
        // disables are not started at all.
        //
        // LOS_NO_ADDONS is the hermetic-test escape hatch: the autorouter suite
        // spawns this daemon against a fake upstream and must not touch real
        // hardware (the keyboard LEDs), so it sets this and starts no
        // addon at all. On a normal box the variable is unset and every
        // compiled-in addon starts as usual.
        let addons: Vec<Box<dyn addons::HardwareAddon>> =
            if std::env::var_os("LOS_NO_ADDONS").is_some() {
                Vec::new()
            } else {
                addons::registry()
            };
        for a in &addons {
            if disabled.lock().unwrap().contains(a.name()) {
                log(&format!("addon {} disabled (preference)", a.name()));
                continue;
            }
            match a.start() {
                Ok(()) => log(&format!("addon {} started", a.name())),
                Err(e) => {
                    log(&format!("addon {} disabled: {e}", a.name()));
                    // In the runtime set (the TUI shows it off and can retry
                    // the toggle); the prefs file keeps the user's intent.
                    disabled.lock().unwrap().insert(a.name().to_string());
                }
            }
        }
        addons
    };
    // The federated pool: created here, shared with the request path (:7080)
    // through a clone, refreshed by the daemon's gather. One source of truth
    // for who serves a model (remote-los-federation).
    let pool = Arc::new(Mutex::new(RemotePool::default()));
    let d = Arc::new(Daemon {
        url: url.clone(),
        latest: Mutex::new(None),
        gate: LoadGate::new(config::load_parallel()),
        restoring: AtomicBool::new(false),
        measured: Mutex::new(state::read_measured()),
        last_snapshot: Mutex::new(None),
        prev: Mutex::new(None),
        first_tick_done: AtomicBool::new(false),
        ops: Mutex::new(Vec::new()),
        speed: Mutex::new(Speed::default()),
        swap_samples: Mutex::new(VecDeque::new()),
        host_sampler: Mutex::new(hoststats::Sampler::default()),
        addons,
        disabled,
        sse_wake: Arc::new(AtomicBool::new(false)),
        pool: pool.clone(),
    });

    // The request path (:7080): the `auto` alias, the tiers, the slot leases
    // and the request log. Its own thread; a port it cannot bind costs the
    // request path only, the daemon keeps watching the router.
    let proxy_url = url.clone();
    let proxy_pool = pool.clone();
    std::thread::spawn(move || proxy::run(&proxy_url, proxy_pool));

    let handler = Arc::new(dispatch(d.clone()));
    let socket_for_server = socket.clone();
    std::thread::spawn(move || api::serve(&socket_for_server, handler));

    // The event subscription: one open GET /models/sse; every model event sets
    // the wake flag the loop below drains. Reconnects with backoff on its own.
    let wake = d.sse_wake.clone();
    let sse_url = url.clone();
    std::thread::spawn(move || sse_listen(&sse_url, wake));

    // The loop: a full gather on an SSE wake, a slot flip, or the heartbeat;
    // a /slots-only refresh in between -- the one thing SSE does not cover.
    // The 1 s sleep is the slots-poll cadence and the wake latency.
    let heartbeat = config::heartbeat();
    let mut next_full = Instant::now() - heartbeat; // the first round is a full gather
    loop {
        std::thread::sleep(Duration::from_secs(1));
        // The speed sampler runs every second, whatever the gather cadence:
        // the TUI's tok/s and sparkline move with the generation, not with
        // the heartbeat.
        sample_speed(&d);
        let woken = d.sse_wake.swap(false, Ordering::Relaxed);
        if woken || Instant::now() >= next_full {
            next_full = Instant::now() + heartbeat;
            tick(&d);
        } else if slots_poll(&d) {
            // A slot was taken or freed: gather now, so the snapshot file,
            // herdr and the measured cache see it without waiting out the
            // heartbeat.
            next_full = Instant::now() + heartbeat;
            tick(&d);
        }
    }
}

// ---- the event subscription ------------------------------------------------------

/// Hold GET /models/sse open and set the wake flag on every model event. The
/// router broadcasts status_change, model_status, model_memory, model_remove
/// and the download events; the daemon only needs "something changed", so
/// every frame sets the flag. This replaces the blind poll for model state:
/// a model loading, unloading, sleeping or evicted is noticed when it happens.
fn sse_listen(url: &str, wake: Arc<AtomicBool>) {
    let sse_url = format!("{url}/models/sse");
    let mut backoff = Duration::from_secs(1);
    loop {
        let started = Instant::now();
        match http::request_stream(&sse_url, "text/event-stream", Duration::from_secs(5)) {
            Ok(reader) => {
                read_sse(reader, &wake);
                // A connection that outlived the backoff window was a real
                // subscription: the next drop starts from 1 s again.
                if started.elapsed() >= backoff {
                    backoff = Duration::from_secs(1);
                }
            }
            Err(e) => {
                log(&format!("sse: {e} -- retrying in {}s", backoff.as_secs()));
            }
        }
        // Whatever ended the connection, wake once: the router may be back up
        // (or changed) by the time the reconnect lands, and the heartbeat
        // alone would take up to LOS_HEARTBEAT seconds to notice.
        wake.store(true, Ordering::Relaxed);
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

/// The SSE feed's read caps. The router's events are small JSON (a status
/// change, a memory update, a download-progress line), so these are generous;
/// but the feed is a network stream -- the router can be a LAN box -- and a
/// peer that never sends a newline, or a frame that never ends, must not grow
/// this thread's buffers without bound: an allocation failure aborts the whole
/// daemon. The cap binds DURING the read (take stops at the cap), the same rule
/// the request parser and the control socket follow. A line or frame past its
/// cap ends the stream, and sse_listen reconnects.
const MAX_SSE_LINE: usize = 64 * 1024;
const MAX_SSE_FRAME: usize = 1024 * 1024;

/// Read SSE frames off the stream until it ends (router restart, kill, or a
/// line or frame past its cap): each frame is "data: <json>" lines up to a
/// blank line; the payload carries {"model": ..., "event": ...}. The read blocks
/// with no timeout -- silence on the feed is normal, and nothing else in the
/// daemon waits on this thread. Generic over BufRead so the caps are testable
/// without a socket.
fn read_sse<R: BufRead>(mut reader: R, wake: &AtomicBool) {
    let mut frame = String::new();
    loop {
        frame.clear();
        loop {
            let mut line = String::new();
            // The cap binds during the read: read_line alone would grow the
            // buffer without bound for a line that never ends.
            match (&mut reader)
                .take(MAX_SSE_LINE as u64 + 1)
                .read_line(&mut line)
            {
                Ok(0) => return,  // the stream closed: reconnect
                Err(_) => return, // a read error: reconnect
                Ok(_) => {}
            }
            if line.len() > MAX_SSE_LINE {
                return; // a line past the cap: a broken peer, reconnect
            }
            if line == "\n" || line == "\r\n" {
                if !frame.is_empty() {
                    sse_frame(&frame, wake);
                }
                break; // the blank line ended the frame; next one starts
            }
            frame.push_str(&line);
            if frame.len() > MAX_SSE_FRAME {
                return; // a frame that never ends: a broken peer, reconnect
            }
        }
    }
}

fn sse_frame(frame: &str, wake: &AtomicBool) {
    // Collect the data: payload; comment lines (":" ...) and other fields are
    // not events.
    let mut data = String::new();
    for line in frame.lines() {
        if let Some(payload) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(payload.trim_start());
        }
    }
    if data.is_empty() {
        return;
    }
    let Ok(v) = serde_json::from_str::<Value>(&data) else {
        return;
    };
    let event = v.get("event").and_then(|e| e.as_str()).unwrap_or("?");
    let model = v.get("model").and_then(|m| m.as_str()).unwrap_or("?");
    // The chatty kinds (download progress, memory updates during a load) stay
    // out of the journal; everything else is worth a line.
    if event != "download_progress" && event != "model_memory" {
        log(&format!("router event: {event} {model}"));
    }
    wake.store(true, Ordering::Relaxed);
}

// ---- the slots poll ------------------------------------------------------------------

/// The /slots-only refresh between full gathers: a request starting or
/// finishing should move the TUI's bars within a second, and SSE does not
/// cover slot state. Returns true when a slot's state changed -- a flip means
/// "full gather now", so the snapshot file, herdr and the measured cache see
/// it without waiting out the heartbeat.
fn slots_poll(d: &Arc<Daemon>) -> bool {
    // The loaded list under the lock, the probes without it: a slow router
    // must not hold the snapshot (and every `los status` reader) for seconds.
    let loaded: Vec<String> = {
        let latest = d.latest.lock().unwrap();
        latest
            .as_ref()
            .map(|s| {
                s.models
                    .iter()
                    .filter(|m| m.state == "loaded")
                    .map(|m| m.id.clone())
                    .collect()
            })
            .unwrap_or_default()
    };
    if loaded.is_empty() {
        return false;
    }
    let url = d.url.clone();
    let probed: Vec<Option<router::Slots>> = std::thread::scope(|s| {
        let handles: Vec<_> = loaded
            .iter()
            .map(|id| {
                let url = url.clone();
                s.spawn(move || router::probe_slots(&url, id, Duration::from_secs(2)))
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or(None))
            .collect()
    });
    let mut flipped = false;
    let mut latest = d.latest.lock().unwrap();
    let Some(snap) = latest.as_mut() else {
        return false;
    };
    for (id, slots) in loaded.iter().zip(probed) {
        let Some(slots) = slots else { continue };
        if let Some(m) = snap.models.iter_mut().find(|m| &m.id == id)
            && m.slots != Some(slots)
        {
            flipped = true;
            m.slots = Some(slots);
        }
    }
    flipped
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A well-formed frame wakes the daemon: sse_frame parses the payload and
    /// sets the flag the loop drains.
    #[test]
    fn a_frame_sets_the_wake_flag() {
        let feed = "data: {\"model\":\"m1\",\"event\":\"status_change\"}\n\n";
        let mut cursor = Cursor::new(feed.as_bytes().to_vec());
        let wake = AtomicBool::new(false);
        read_sse(&mut cursor, &wake);
        assert!(wake.load(Ordering::Relaxed));
    }

    /// A line with no newline, far past the cap: the read stops at the cap (the
    /// take limit) instead of pulling the whole line into memory. The Cursor
    /// keeps the rest, so its position proves the read was bounded.
    #[test]
    fn a_line_past_the_cap_ends_the_read_instead_of_growing_the_buffer() {
        let payload = vec![b'a'; MAX_SSE_LINE * 4];
        let mut cursor = Cursor::new(payload);
        let wake = AtomicBool::new(false);
        read_sse(&mut cursor, &wake);
        let read = cursor.position();
        assert!(
            read <= MAX_SSE_LINE as u64 + 1,
            "the read grew past the line cap: {read} bytes"
        );
        // An over-cap line is never a frame: nothing was dispatched.
        assert!(!wake.load(Ordering::Relaxed));
    }

    /// Lines each under the line cap but a frame that never ends (no blank
    /// line): the frame cap stops the accumulation instead of letting the frame
    /// grow without bound.
    #[test]
    fn a_frame_past_the_cap_ends_the_read_instead_of_growing_the_buffer() {
        // 4 KiB data lines, each well under the line cap; together past the frame cap.
        let line = format!("data: {}\n", "x".repeat(4096 - 8));
        let feed = line.repeat(512);
        let total = feed.len();
        let mut cursor = Cursor::new(feed.into_bytes());
        let wake = AtomicBool::new(false);
        read_sse(&mut cursor, &wake);
        let read = cursor.position();
        assert!(
            read < total as u64,
            "the read consumed the whole feed ({read} of {total}): the frame cap did not fire"
        );
        assert!(
            read >= MAX_SSE_FRAME as u64,
            "the read stopped before the frame cap: {read} bytes"
        );
        assert!(!wake.load(Ordering::Relaxed));
    }
}
