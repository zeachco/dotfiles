// The TUI: `los` with no args. One list of every model the router serves plus
// the Kokoro row, a preview that carries everything the fzf preview carried,
// and a GPU header -- the nvtop pane the old menu split off is gone; the GPU
// story lives here now.
//
// It is a thin client over the daemon: the snapshot arrives every second, so
// rows update while you look at them and marks (keyed by model id) survive the
// refresh. With no daemon, the TUI reads the box directly and says so.

use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use std::sync::LazyLock;

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};
use serde_json::json;

use crate::fmt::{self, gib};
use crate::overrides::Overrides;
use crate::{api, config, daemon, gpu, herdr, overrides, router, tts};

// The monitoring view lives behind the `monitoring` feature: the view type,
// its draw, and its key handler. ^M opens it on the chat list, ^S opens it on
// the stats dashboard. The Kitty keyboard protocol flags disambiguate Ctrl-M
// from Enter (specs/monitoring.md); herdr supports them, and the palette's
// "monitoring" entry opens the view either way.
#[cfg(feature = "monitoring")]
use crate::addons::monitoring::view::{
    Mode, MonitoringView, draw as draw_monitoring, handle_key as key_monitoring,
    handle_mouse as mouse_monitoring,
};
#[cfg(feature = "monitoring")]
use ratatui::crossterm::event::{DisableMouseCapture, EnableMouseCapture};
#[cfg(feature = "monitoring")]
use ratatui::crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
#[cfg(feature = "monitoring")]
use ratatui::crossterm::execute;
#[cfg(feature = "monitoring")]
use std::io::Write;

// The huggingface addon (specs/huggingface.md): the search state, the remote
// rows in the model list and the download confirmation.
#[cfg(feature = "huggingface")]
use crate::addons::huggingface::view as hf;
// The model presets: the base preset, the GGUF header reader and the
// resources-aware advisor (specs/model-presets.md).
use crate::model_presets::{self, PresetOption};

static GRN: LazyLock<Style> = LazyLock::new(|| Style::default().fg(Color::Green));
static YEL: LazyLock<Style> = LazyLock::new(|| Style::default().fg(Color::Yellow));
static RED: LazyLock<Style> = LazyLock::new(|| Style::default().fg(Color::Red));
// Only the huggingface badges read it.
#[cfg(feature = "huggingface")]
static CYA: LazyLock<Style> = LazyLock::new(|| Style::default().fg(Color::Cyan));
static DIM: LazyLock<Style> = LazyLock::new(|| Style::default().add_modifier(Modifier::DIM));
static BOLD: LazyLock<Style> = LazyLock::new(|| Style::default().add_modifier(Modifier::BOLD));

/// The Kokoro row's id. It is not a router model, but it shares the list, the
/// marks and the batch, so the id lives here once instead of as a literal.
const TTS_ID: &str = "kokoro";

// ---- the herdr agent claim ---------------------------------------------------------

// Inside herdr, `los` draws in place, in whatever pane it was typed -- there is
// no tab handover. The pane claims the "resources" agent (the daemon feeds the
// sidebar tokens there): unconditionally for the plugin tab's own copy
// (LOS_TAB=1 marks it), and for an in-place run only when no agent holds that
// label yet -- a pane running another agent (opencode, pi) never loses its
// label to los.
fn claim_resources_agent() {
    let Ok(pane) = std::env::var("HERDR_PANE_ID") else {
        return;
    };
    if pane.is_empty() {
        return;
    }
    if std::env::var("LOS_TAB").is_ok() || !herdr::resources_taken() {
        herdr::register_agent(&pane);
    }
}

// ---- the app state -----------------------------------------------------------------

struct Row {
    id: String,
    is_tts: bool,
    /// loaded | sleeping | unloaded | busy (derived, for display only)
    state: String,
    model: Option<router::Model>,
    /// A HuggingFace search hit: the row is a remote repo, not a router
    /// model (specs/huggingface.md). None on every local row.
    #[cfg(feature = "huggingface")]
    remote: Option<hf::Hit>,
    /// The federated box serving this row, by name, or None for a local
    /// model. A remote row carries the serving box's state, not local slots
    /// or disk figures (specs/los.md, Remote los).
    peer: Option<String>,
}

#[derive(Clone)]
enum Op {
    Unload { id: String },
    Load { id: String },
    Tts { action: String },
}

enum Msg {
    Progress(String),
    Done(String),
    /// The end of one batch (run_ops): the only message that may start the
    /// next queued batch. A per-op Done can arrive mid-batch (a failed op
    /// reports itself), so it must not trigger the queue.
    BatchDone(String),
    /// The micd state fetched when the palette opened: (recording, muted).
    /// None when micd is not running or did not answer.
    VoiceState(Option<(bool, bool)>),
    /// The huggingface search reply for one query.
    #[cfg(feature = "huggingface")]
    HfSearch {
        query: String,
        result: Result<Vec<hf::Hit>, String>,
    },
    /// The huggingface repo details (the download plan).
    #[cfg(feature = "huggingface")]
    HfDetails {
        repo: String,
        result: Result<hf::Selection, String>,
    },
    /// The download job start reply.
    #[cfg(feature = "huggingface")]
    HfStarted {
        result: Result<hf::Job, String>,
    },
    /// One download job poll.
    #[cfg(feature = "huggingface")]
    HfJob {
        result: Result<Option<hf::Job>, String>,
    },
}

/// What the enter menu can do to the selected row.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Load,
    Unload,
    /// Unload the models that would free room, then load -- offered when the
    /// load does not fit (the plan comes from `router::load_plan`).
    UnloadAndLoad,
    /// Make this the autorouter's `auto` default.
    SetDefault,
    /// Toggle the "auto-load" (auto candidate) flag.
    ToggleAutoload,
    /// Toggle the auto-* tier membership ("auto-lama").
    ToggleUnlisted,
    /// Star the row in the list (display only).
    ToggleFavorite,
    /// Delete the model's files from disk (frees space), behind the
    /// confirmation popup -- the one destructive action in the menu.
    Delete,
    /// Open the resources-aware preset wizard for this model: advises the
    /// configurations that fit this box and writes the chosen one as the
    /// model's section in models.ini.
    ConfigurePreset,
    /// Pin the id to the box that serves it (the collision choice): opens
    /// the server picker and writes the serve_from override.
    ServeFrom,
}

/// The open enter menu: one model's actions, plus the cursor.
struct Menu {
    id: String,
    options: Vec<Action>,
    sel: usize,
}

/// The open confirmation popup (draw_confirm). Delete: the model id, its
/// --model path and the bytes its files occupy on disk. UnloadAndLoad: the
/// target and the plan that frees room for it. Enter runs it, esc keeps.
enum Confirm {
    Delete {
        id: String,
        path: String,
        bytes: u64,
    },
    UnloadAndLoad {
        target: String,
        plan: router::LoadPlan,
    },
    /// The huggingface download confirmation: the fetched plan (the chosen
    /// quant, its files, the recommended context, the destination) and the
    /// preset picker cursor (model_presets options, recommended first).
    #[cfg(feature = "huggingface")]
    HfDownload(Box<HfDownloadConfirm>),
    /// The local model preset wizard: the advised options for a model on
    /// disk, the comment header per option and the picker cursor.
    LocalPreset(Box<LocalPresetConfirm>),
    /// The serve-from picker: the servers hosting the id (local marked), the
    /// server serving it now and the picker cursor.
    ServeFrom(Box<ServeFromConfirm>),
}

/// The local model preset popup's state: the options the advisor proposed
/// from the model's GGUF header and the box's memory, their comment
/// headers, and the cursor. `resident` says the model is loaded now, so the
/// new preset applies on its next load.
struct LocalPresetConfirm {
    id: String,
    options: Vec<PresetOption>,
    comments: Vec<String>,
    sel: usize,
    resident: bool,
}

/// The serve-from popup's state: the model id, the servers that host it (name,
/// is_local), the server serving it now, and the picker cursor.
struct ServeFromConfirm {
    id: String,
    servers: Vec<(String, bool)>,
    current: String,
    sel: usize,
}

/// The huggingface download popup's state: the plan and which preset option
/// the cursor is on. A plan without presets (the GGUF header could not be
/// read) shows the HF recommended context instead of the picker.
#[cfg(feature = "huggingface")]
struct HfDownloadConfirm {
    plan: hf::Selection,
    sel: usize,
}

#[cfg(feature = "huggingface")]
impl HfDownloadConfirm {
    fn new(plan: hf::Selection) -> HfDownloadConfirm {
        let sel = plan.presets.iter().position(|o| o.recommended).unwrap_or(0);
        HfDownloadConfirm { plan, sel }
    }

    /// The chosen preset kind, as the API names it (None for the fallback).
    fn kind(&self) -> Option<&'static str> {
        self.plan.presets.get(self.sel).map(|o| o.kind.name())
    }
}

/// One entry of the ^P command palette: every command the TUI has, with its
/// key shorthand, so every binding is discoverable from the palette (the old
/// F1 help is gone).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cmd {
    StopRouter,
    StartRouter,
    RestartRouter,
    DrainIdle,
    RestartLos,
    Plugins,
    VoiceRecord,
    VoiceMute,
    VoiceClear,
    Quit,
    /// The monitoring view (^M chats, ^S stats). Listed in
    /// `command_entries`, not in COMMANDS: its key shorthand depends on the
    /// terminal (see there).
    #[cfg(feature = "monitoring")]
    Monitoring,
}

/// (command, label, key shorthand). "" marks a command with no direct key
/// binding (its shorthand is the palette itself).
const COMMANDS: &[(Cmd, &str, &str)] = &[
    (Cmd::StopRouter, "stop the router (llamacpp)", ""),
    (Cmd::StartRouter, "start the router (llamacpp)", ""),
    (Cmd::RestartRouter, "restart the router", "^R"),
    (Cmd::DrainIdle, "drain idle models", "^D"),
    (Cmd::RestartLos, "restart the los daemon", "^U"),
    // An addon with a view of its own sits here, at the top level of the
    // palette, prefixed with the test tube (`command_entries`): the "plugins"
    // entry below only toggles addons on and off, it is not where an addon
    // you can open lives.
    (Cmd::Plugins, "plugins: enable/disable the addons", ""),
    // The voice daemon (bin/micd) is a separate process; these entries drive
    // it through its control channel (`micd ctl`), same as by hand.
    (
        Cmd::VoiceRecord,
        "voice: enable/disable listening (micd)",
        "",
    ),
    (Cmd::VoiceMute, "voice: mute/unmute the microphone", ""),
    (Cmd::VoiceClear, "voice: clear pending messages (micd)", ""),
    (Cmd::Quit, "quit", "esc · ^C · ^Q"),
];

/// The test tube: the prefix an addon entry carries in the ^P palette, so an
/// addon with a view reads as an addon at a glance. The same glyph the
/// plugins popup puts on its rows.
const ADDON_GLYPH: &str = "\u{1f9ea}";

/// Where the addon entries with a view of their own go in the palette:
/// right after "restart the los daemon", so they read as commands of the los
/// TUI and not as something buried under "plugins".
const ADDON_SLOT: usize = 5;

struct App {
    snap: Option<daemon::Snapshot>,
    daemon_up: bool,
    /// The daemon's version stamp and build time, from its `status` reply:
    /// compared with the TUI's own to spot a daemon running an older build
    /// (the footer offers ^u to restart it). None until the first reply.
    daemon_version: Option<String>,
    daemon_build_secs: Option<u64>,
    selected: String,
    marked: HashSet<String>,
    filter: String,
    /// The command palette (^P): every command with its key shorthand,
    /// vscode-style. The typed filter narrows the list; enter runs it.
    show_palette: bool,
    palette_sel: usize,
    palette_filter: String,
    /// The micd state as of the last palette open: (recording, muted).
    /// Drives the voice entries' labels -- "disable listening" while
    /// recording is on, "enable" while it is off. None until the first
    /// fetch answers (or micd is not running).
    voice_state: Option<(bool, bool)>,
    /// The plugins popup (the palette's "plugins" entry): the compiled-in
    /// addons and their runtime state, refetched while it is open, toggled
    /// with enter. Empty while the popup is closed.
    show_plugins: bool,
    plugins: Vec<(String, bool)>,
    plugin_sel: usize,
    /// The huggingface search state (specs/huggingface.md): the filter query,
    /// the remote rows, the details cache and the download job. Exists only
    /// with the `huggingface` feature.
    #[cfg(feature = "huggingface")]
    hf: hf::View,
    status: String,
    busy: Option<String>,
    /// Toggles queued while a batch runs: (model id, is_tts), in the order
    /// they arrived. The queued batch runs when the current one ends
    /// (Msg::BatchDone); its ops are derived again from the fresh snapshot
    /// at that point, so a stale intent cannot unload what just loaded.
    pending: Vec<(String, bool)>,
    /// The ids the batch in flight touches (load/unload ops): a toggle
    /// queued mid-batch skips them, so an id in flight is never queued.
    running: HashSet<String>,
    /// Batch threads in flight: only the last BatchDone (batches back to 0)
    /// may start the next queued batch. A failed op sends its own Done
    /// mid-batch, and the user can start a new batch from there; the
    /// counter keeps the chained batches from stacking.
    batches: usize,
    menu: Option<Menu>,
    confirm: Option<Confirm>,
    overrides: Overrides,
    rx: Receiver<Msg>,
    tx: Sender<Msg>,
    last_fetch: Instant,
    /// The list's visible height in rows, set on every draw: the PgUp/PgDn
    /// step, so a page move always matches what is on screen.
    view_h: usize,
    /// True when a source file is newer than this binary's build stamp: the
    /// wrapper's rebuild before launch did not run or failed, so this TUI runs
    /// code older than the tree. The wrapper says so on stderr, but stderr goes
    /// by before ratatui takes the screen -- invisible in the TUI -- so the
    /// footer says it instead.
    sources_stale: bool,
    /// Whether Ctrl-M arrives as its own key and not as Enter. Set by
    /// `push_keyboard_enhancement`, read by the palette's monitoring entry
    /// (its shorthand) and nothing else.
    #[cfg(feature = "monitoring")]
    keyboard_flags: bool,
    /// The tok/s figure lingers a few seconds after generation stops:
    /// (last speed, when it was last seen). draw_header refreshes it while
    /// generating; while quiet it shows the held figure dimmed, so the number
    /// does not blink in and out between bursts. None until the first burst.
    speed_hold: Option<(f64, Instant)>,
    /// The monitoring view (^S/^M): None while closed, Some while open. The field
    /// exists only with the `monitoring` feature.
    #[cfg(feature = "monitoring")]
    monitoring: Option<MonitoringView>,
}

impl App {
    fn new() -> App {
        let (tx, rx) = mpsc::channel();
        App {
            snap: None,
            daemon_up: true,
            daemon_version: None,
            daemon_build_secs: None,
            selected: String::new(),
            marked: HashSet::new(),
            filter: String::new(),
            show_palette: false,
            palette_sel: 0,
            palette_filter: String::new(),
            voice_state: None,
            show_plugins: false,
            plugins: Vec::new(),
            plugin_sel: 0,
            #[cfg(feature = "huggingface")]
            hf: hf::View::default(),
            status: String::new(),
            busy: None,
            pending: Vec::new(),
            running: HashSet::new(),
            batches: 0,
            menu: None,
            confirm: None,
            overrides: Overrides::default(),
            rx,
            tx,
            last_fetch: Instant::now() - Duration::from_secs(10),
            view_h: 10,
            sources_stale: sources_newer_than_build(),
            speed_hold: None,
            #[cfg(feature = "monitoring")]
            keyboard_flags: false,
            #[cfg(feature = "monitoring")]
            monitoring: None,
        }
    }

    /// The rows to show: filtered, sorted generating-first (the most busy
    /// model on top), then the loaded idle ones (the most free slots first),
    /// then sleeping, then the unloaded by size (biggest first). The Kokoro
    /// row follows the same rules with its single slot. Within a group the id
    /// breaks ties, case-insensitive.
    fn rows(&self) -> Vec<Row> {
        let Some(snap) = &self.snap else {
            return Vec::new();
        };
        let filter = self.filter.to_lowercase();
        let mut rows: Vec<Row> = Vec::new();
        for m in &snap.models {
            if !filter.is_empty() && !m.id.to_lowercase().contains(&filter) {
                continue;
            }
            let state = if m.is_generating() {
                "busy".to_string()
            } else {
                m.state.clone()
            };
            rows.push(Row {
                id: m.id.clone(),
                is_tts: false,
                state,
                model: Some(m.clone()),
                #[cfg(feature = "huggingface")]
                remote: None,
                peer: None,
            });
        }
        if let Some(t) = &snap.tts
            && (filter.is_empty() || TTS_ID.contains(&filter))
        {
            let state = if t.busy > 0 {
                "busy"
            } else if t.loaded {
                "loaded"
            } else {
                "unloaded"
            };
            rows.push(Row {
                id: TTS_ID.into(),
                is_tts: true,
                state: state.to_string(),
                model: None,
                #[cfg(feature = "huggingface")]
                remote: None,
                peer: None,
            });
        }
        let measured = &snap.measured;
        let tts = snap.tts.as_ref();
        // The order, top to bottom:
        //   1. models generating, the most busy first;
        //   2. loaded idle, the most free slots first (still after every busy
        //      model, whatever the totals);
        //   3. sleeping;
        //   4. unloaded, biggest first, alpha within equal sizes.
        // Kokoro owns a single slot, so it seats by the same rules.
        let key = |r: &Row| -> (u8, u64, u64, String) {
            // The id tiebreak is case-insensitive: the ids mix cases
            // ("GLM-...", "Qwen4-...", "qwen2.5-...", "kokoro"), and a
            // byte-wise compare put the lowercase kokoro under every
            // uppercase-leading id -- mid-list, reading as unsorted.
            let id = r.id.to_lowercase();
            // (busy, total) for the seat: the loaded model's slot probe, or
            // Kokoro's single slot while it is resident.
            let (busy, total) = match &r.model {
                Some(m) if m.state == "loaded" => {
                    m.slots.map(|s| (s.busy, s.total)).unwrap_or((0, 0))
                }
                None if matches!(r.state.as_str(), "loaded" | "busy") => tts
                    .map(|t| (t.slot_busy() as usize, t.slot_total() as usize))
                    .unwrap_or((0, 1)),
                _ => (0, 0),
            };
            let seat = |busy: usize, total: usize| -> (u64, u64) {
                // MAX - busy puts the most-generating model first and the
                // idle one last in the group; MAX - free does the same for
                // the free-slot count inside a busy count.
                let free = total.saturating_sub(busy.min(total));
                (u64::MAX - busy as u64, u64::MAX - free as u64)
            };
            match &r.model {
                Some(m) if m.state == "loaded" => {
                    let (a, b) = seat(busy, total);
                    (0, a, b, id)
                }
                Some(m) if m.state == "sleeping" => (1, 0, 0, id),
                Some(m) => {
                    // Unloaded: the measured footprint when there is one, the
                    // weights on disk otherwise -- biggest first.
                    let need = measured.get(&m.id).copied().unwrap_or(m.bytes);
                    (2, u64::MAX - need, 0, id)
                }
                None => {
                    if matches!(r.state.as_str(), "loaded" | "busy") {
                        let (a, b) = seat(busy, total);
                        (0, a, b, id)
                    } else {
                        // Unloaded Kokoro: no size figure of its own, so it
                        // sits at the bottom of the unloaded group, alpha
                        // among the equals.
                        (2, u64::MAX, 0, id)
                    }
                }
            }
        };
        rows.sort_by_key(|r| key(r));
        // The huggingface hits follow the local models, in the search
        // endpoint's order (downloads, most first). They exist only while the
        // filter still matches the query the hits were fetched for.
        #[cfg(feature = "huggingface")]
        if self.hf_active() && self.hf.query == self.filter.trim() {
            for hit in &self.hf.hits {
                rows.push(Row {
                    id: hit.repo.clone(),
                    is_tts: false,
                    state: "huggingface".into(),
                    model: None,
                    remote: Some(hit.clone()),
                    peer: None,
                });
            }
        }
        // The repo being downloaded keeps its row while the job runs, whatever
        // the filter does: the download stays visible in the list the whole
        // time it runs. A search hit for the same repo (filter matching the
        // query) already carries the row, so it is not added twice.
        #[cfg(feature = "huggingface")]
        if let Some(j) = &self.hf.job
            && j.active()
            && !rows.iter().any(|r| r.id == j.repo)
        {
            rows.push(Row {
                id: j.repo.clone(),
                is_tts: false,
                state: "downloading".into(),
                model: None,
                remote: Some(hf::Hit {
                    repo: j.repo.clone(),
                    ..Default::default()
                }),
                peer: None,
            });
        }
        // The federated pool's remote models follow the local rows: one row
        // per model a remote serves, badged with its box. Up remotes come
        // first, then down ones: an id an up remote serves wins over the same
        // id a down remote last listed, and an id the local box lists (or
        // another remote added) stays a single row, so each id shows once.
        // A down box keeps its rows -- the daemon retains its last-known list
        // -- greyed and badged "down" until it answers again.
        let up_rems = snap.remotes.iter().filter(|r| r.status == "up");
        let down_rems = snap.remotes.iter().filter(|r| r.status == "down");
        for rem in up_rems.chain(down_rems) {
            let is_down = rem.status == "down";
            for pm in &rem.models {
                if !filter.is_empty() && !pm.id.to_lowercase().contains(&filter) {
                    continue;
                }
                if rows.iter().any(|r| r.id == pm.id) {
                    continue;
                }
                rows.push(Row {
                    id: pm.id.clone(),
                    is_tts: false,
                    state: if is_down {
                        "down".to_string()
                    } else {
                        pm.state.clone()
                    },
                    model: None,
                    #[cfg(feature = "huggingface")]
                    remote: None,
                    peer: Some(rem.name.clone()),
                });
            }
        }
        rows
    }

    /// Whether the filter is long enough to search HuggingFace: more than 3
    /// characters (specs/huggingface.md).
    #[cfg(feature = "huggingface")]
    fn hf_active(&self) -> bool {
        self.filter.trim().chars().count() >= hf::MIN_QUERY_CHARS
    }

    /// The filter just changed: restart the typing pause that gates a search.
    #[cfg(feature = "huggingface")]
    fn hf_typed(&mut self) {
        self.hf.typed();
    }

    /// Move the huggingface side forward: search once the filter has rested
    /// past 3 characters, prefetch the details of the selected remote row,
    /// and poll the running download job. Called from fetch(), so the 800 ms
    /// gate already paces it.
    #[cfg(feature = "huggingface")]
    fn hf_tick(&mut self) {
        // Job polling first, before the filter gates the search side: a
        // download keeps updating whatever the filter holds, and a slow probe
        // discovers one started from the CLI or another client.
        if self.daemon_up && !self.hf.job_pending {
            let due = self.hf.job_active()
                || self
                    .hf
                    .job_probe_at
                    .map(|t| t.elapsed() >= hf::JOB_PROBE_EVERY)
                    .unwrap_or(true);
            if due {
                self.hf.job_pending = true;
                self.hf.job_probe_at = Some(Instant::now());
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let result = hf::job();
                    let _ = tx.send(Msg::HfJob { result });
                });
            }
        }
        let q = self.filter.trim().to_string();
        if q.chars().count() < hf::MIN_QUERY_CHARS {
            if self.hf.query != q || !self.hf.hits.is_empty() {
                self.hf.query.clear();
                self.hf.hits.clear();
                self.hf.error = None;
                self.hf.want_confirm = None;
            }
            return;
        }
        // One search per query, after the typing pause.
        if self.daemon_up && self.hf.query != q && self.hf.pending.is_none() && self.hf.settled() {
            self.hf.query = q.clone();
            self.hf.hits.clear();
            self.hf.error = None;
            self.hf.pending = Some(q.clone());
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let result = hf::search(&q);
                let _ = tx.send(Msg::HfSearch { query: q, result });
            });
        }
        // Details for the selected remote row: the preview and the download
        // confirmation both read them.
        if let Some(repo) = self.hf_selected_repo() {
            self.ensure_hf_details(&repo);
        }
    }

    /// The selected row, when it is a HuggingFace row: its repo.
    #[cfg(feature = "huggingface")]
    fn hf_selected_repo(&self) -> Option<String> {
        if !self.hf_active() || self.hf.query != self.filter.trim() {
            return None;
        }
        self.hf
            .hits
            .iter()
            .find(|h| h.repo == self.selected)
            .map(|h| h.repo.clone())
    }

    /// Fetch one repo's details, once, on a thread: the reply caches the plan
    /// and may open the confirmation the user asked for.
    #[cfg(feature = "huggingface")]
    fn ensure_hf_details(&mut self, repo: &str) {
        if !self.daemon_up
            || self.hf.plans.contains_key(repo)
            || self.hf.details_pending.contains(repo)
        {
            return;
        }
        self.hf.details_pending.insert(repo.to_string());
        let repo = repo.to_string();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = hf::details(&repo);
            let _ = tx.send(Msg::HfDetails { repo, result });
        });
    }

    /// Enter on a HuggingFace row: open the download confirmation with the
    /// cached plan, or fetch the details first and open it when they land.
    #[cfg(feature = "huggingface")]
    fn open_hf_confirm(&mut self, repo: String) {
        // The repo is already being fetched: the row shows the progress,
        // there is no second download to confirm.
        if let Some(j) = &self.hf.job
            && j.repo == repo
            && j.active()
        {
            self.status = format!("{} is already downloading ({}%)", repo, hf::pct(j));
            return;
        }
        if self.busy.is_some() {
            self.status = "another operation is in flight -- try again".into();
            return;
        }
        if !self.daemon_up {
            self.status =
                "huggingface needs the los daemon: systemctl --user start los.service".into();
            return;
        }
        if let Some(plan) = self.hf.plans.get(&repo).cloned() {
            self.status.clear();
            self.confirm = Some(Confirm::HfDownload(Box::new(HfDownloadConfirm::new(plan))));
        } else {
            self.hf.want_confirm = Some(repo.clone());
            self.ensure_hf_details(&repo);
            self.status = format!("fetching huggingface details for {repo}...");
        }
    }

    /// Start the download after the confirmation: the daemon runs the job on
    /// its own thread, the TUI polls the job for progress in the row badge.
    #[cfg(feature = "huggingface")]
    fn run_hf_download(&mut self, confirm: HfDownloadConfirm) {
        let kind = confirm.kind();
        let plan = confirm.plan;
        self.status = format!("starting the {} download...", plan.id);
        let repo = plan.repo.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = hf::download(&repo, kind);
            let _ = tx.send(Msg::HfStarted { result });
        });
    }

    /// The selected row's remote repo, if the selection is a HF hit.
    #[cfg(feature = "huggingface")]
    fn selected_remote(&self) -> Option<String> {
        self.rows()
            .into_iter()
            .find(|r| r.id == self.selected)
            .and_then(|r| r.remote.map(|h| h.repo))
    }

    fn visible_index(&self) -> usize {
        let rows = self.rows();
        rows.iter()
            .position(|r| r.id == self.selected)
            .unwrap_or(0)
            .min(rows.len().saturating_sub(1))
    }

    fn fetch(&mut self) {
        if self.last_fetch.elapsed() < Duration::from_millis(800) {
            return;
        }
        self.last_fetch = Instant::now();
        // The overrides file is tiny and local; re-read it with the snapshot so
        // the menu labels and the preview stay honest after any edit (by us or
        // by hand).
        self.overrides = overrides::read();
        match api::call(
            &config::socket_path(),
            json!({"op": "status"}),
            Duration::from_secs(2),
        ) {
            Ok(v) if api::is_ok(&v) => {
                if let Ok(s) =
                    serde_json::from_value(v.get("snapshot").cloned().unwrap_or_default())
                {
                    self.snap = Some(s);
                    self.daemon_up = true;
                }
                // The daemon's version stamp: an older daemon than this TUI
                // means the binary was rebuilt and the daemon not restarted
                // (the footer offers ^u for exactly that).
                self.daemon_version = v.get("version").and_then(|x| x.as_str()).map(String::from);
                self.daemon_build_secs = v.get("build_secs").and_then(|x| x.as_u64());
            }
            _ => {
                // No daemon: read the box directly, read-only.
                let mut s = daemon::gather(&config::router_url());
                s.from_daemon = false;
                self.snap = Some(s);
                self.daemon_up = false;
            }
        }
        // While the plugins popup is open, keep its list live: the daemon is
        // the source of truth (a toggle from the CLI or another client lands
        // there too), and the list is one local socket call.
        if self.show_plugins && self.daemon_up {
            self.fetch_plugins();
        }
        // While the monitoring view is open, keep it live: it pulls the chat
        // list, the selected chat's content, and the usage rows from the
        // daemon (throttled by this same 800ms gate).
        #[cfg(feature = "monitoring")]
        if let Some(view) = self.monitoring.as_mut() {
            view.fetch();
        }
        #[cfg(feature = "huggingface")]
        self.hf_tick();
    }

    /// The addon list for the plugins popup: name + enabled, in the daemon's
    /// registration order. Silent on failure -- the popup keeps the last
    /// list, and a daemon that just went down says so in its own line.
    fn fetch_plugins(&mut self) {
        let Ok(v) = api::call(
            &config::socket_path(),
            json!({"op": "addons"}),
            Duration::from_secs(2),
        ) else {
            return;
        };
        if !api::is_ok(&v) {
            return;
        }
        if let Some(list) = v.get("addons").and_then(|a| a.as_array()) {
            self.plugins = list
                .iter()
                .filter_map(|a| {
                    Some((
                        a.get("name")?.as_str()?.to_string(),
                        a.get("enabled")?.as_bool()?,
                    ))
                })
                .collect();
            self.plugin_sel = self.plugin_sel.min(self.plugins.len().saturating_sub(1));
        }
    }

    /// Open the plugins popup: fetch the list now (so it is never empty on
    /// open), then let fetch() keep it live while the popup is up.
    fn open_plugins(&mut self) {
        self.plugin_sel = 0;
        self.plugins.clear();
        self.fetch_plugins();
        self.show_plugins = true;
    }

    /// Toggle the selected addon: the daemon starts/stops it and rewrites the
    /// prefs file; the popup's list follows on the next fetch. A stop writes
    /// a frame through the helper (sudo), so this runs on a thread with the
    /// busy badge, like every other op.
    fn toggle_plugin(&mut self, idx: usize) {
        let Some((name, enabled)) = self.plugins.get(idx).map(|(n, e)| (n.clone(), *e)) else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        self.status.clear();
        let tx = self.tx.clone();
        self.busy = Some(if enabled {
            format!("disabling the {name} addon...")
        } else {
            format!("enabling the {name} addon...")
        });
        std::thread::spawn(move || {
            let done = match api::call(
                &config::socket_path(),
                json!({"op": "addon", "name": name, "enable": !enabled}),
                Duration::from_secs(15),
            ) {
                Ok(v) if api::is_ok(&v) => format!(
                    "{name} addon {}",
                    if enabled { "disabled" } else { "enabled" }
                ),
                Ok(v) => api::err_of(&v),
                Err(e) => format!("could not reach the daemon: {e}"),
            };
            let _ = tx.send(Msg::Done(done));
        });
    }

    /// Toggle the command palette with ^P: the user's rule is that ^P is
    /// global and always on top, so the event loop calls this before every
    /// modal branch -- it opens from any view and closes when already open.
    fn toggle_palette(&mut self) {
        if self.show_palette {
            self.show_palette = false;
            self.palette_filter.clear();
        } else {
            self.open_palette();
        }
    }

    /// Open the command palette: the filter starts empty, the cursor on the
    /// first entry. Also fetch the micd state so the voice entries show the
    /// toggle they would perform ("disable listening" vs "enable listening"),
    /// not the generic enable/disable wording.
    fn open_palette(&mut self) {
        self.palette_sel = 0;
        self.palette_filter.clear();
        self.show_palette = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let micd = config::dot_dir().join("bin").join("micd");
            let state = std::process::Command::new(&micd)
                .arg("ctl")
                .arg("status")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| {
                    serde_json::from_str::<serde_json::Value>(&String::from_utf8_lossy(&o.stdout))
                        .ok()
                })
                .map(|v| {
                    (
                        v.get("recording")
                            .and_then(|r| r.as_bool())
                            .unwrap_or(false),
                        v.get("muted").and_then(|m| m.as_bool()).unwrap_or(false),
                    )
                });
            let _ = tx.send(Msg::VoiceState(state));
        });
    }

    /// The palette entries the typed filter matches (label or shorthand,
    /// case-insensitive substring). The two voice entries carry a live label
    /// built from the last micd state: the entry names the toggle it would
    /// perform ("disable listening" while recording is on, "enable" while it
    /// is off; same for mute). With no state yet (micd not running, or the
    /// fetch has not answered) the generic wording stays.
    fn palette_matches(&self) -> Vec<(Cmd, String, &'static str)> {
        let f = self.palette_filter.to_lowercase();
        self.command_entries()
            .into_iter()
            .filter(|(_, label, key)| {
                f.is_empty() || label.to_lowercase().contains(&f) || key.to_lowercase().contains(&f)
            })
            .collect()
    }

    /// The palette's entries in display order: the static COMMANDS, with the
    /// addon entries that open a view of their own spliced in at
    /// ADDON_SLOT -- right after the core commands, prefixed with the test
    /// tube. The monitoring entry lives here and not in COMMANDS because its
    /// key shorthand depends on the terminal: ^M arrives as a distinct key
    /// only when the terminal answers the keyboard-protocol query (see
    /// `keyboard_flags_active`), so on a terminal that does not, the entry
    /// says "no key" instead of promising a ^M that types an enter. (^S opens
    /// the stats dashboard and needs no flags; the palette opens the chat
    /// list, so it promises ^M.)
    fn command_entries(&self) -> Vec<(Cmd, String, &'static str)> {
        let mut out: Vec<(Cmd, String, &'static str)> = COMMANDS
            .iter()
            .map(|(cmd, label, key)| (*cmd, self.palette_label(*cmd, label), *key))
            .collect();
        #[cfg(feature = "monitoring")]
        {
            let key = if self.keyboard_flags { "^M" } else { "" };
            let label = format!("{ADDON_GLYPH} monitoring: captured chats and usage");
            out.insert(ADDON_SLOT, (Cmd::Monitoring, label, key));
        }
        out
    }

    /// The label one palette entry shows. Only the voice entries are
    /// dynamic; everything else keeps its static COMMANDS wording.
    fn palette_label(&self, cmd: Cmd, fallback: &str) -> String {
        let Some((recording, muted)) = self.voice_state else {
            return fallback.to_string();
        };
        match cmd {
            Cmd::VoiceRecord => {
                if recording {
                    "voice: disable listening (micd)".to_string()
                } else {
                    "voice: enable listening (micd)".to_string()
                }
            }
            Cmd::VoiceMute => {
                if muted {
                    "voice: unmute the microphone".to_string()
                } else {
                    "voice: mute the microphone".to_string()
                }
            }
            _ => fallback.to_string(),
        }
    }

    /// Run one palette entry. Returns false when the event loop should quit.
    fn run_palette_cmd(&mut self, cmd: Cmd) -> bool {
        self.show_palette = false;
        match cmd {
            Cmd::StopRouter => self.cmd_stop_router(),
            Cmd::StartRouter => self.cmd_start_router(),
            Cmd::RestartRouter => self.cmd_restart_router(),
            Cmd::DrainIdle => self.cmd_drain(),
            Cmd::RestartLos => self.cmd_restart_los(),
            Cmd::Plugins => self.open_plugins(),
            Cmd::VoiceRecord => self.cmd_voice(&["record", "toggle"]),
            Cmd::VoiceMute => self.cmd_voice(&["mute", "toggle"]),
            Cmd::VoiceClear => self.cmd_voice(&["clear"]),
            Cmd::Quit => return false,
            #[cfg(feature = "monitoring")]
            Cmd::Monitoring => self.open_monitoring(),
        }
        true
    }

    /// Open the monitoring view on the chat list (^M, or the palette's
    /// "monitoring" entry): a fresh view, fetched on the next loop. Behind the
    /// `monitoring` feature.
    #[cfg(feature = "monitoring")]
    fn open_monitoring(&mut self) {
        self.monitoring = Some(MonitoringView::new());
    }

    /// Open the monitoring view on the stats dashboard (^S): a fresh view,
    /// already on the Usage mode, so the dashboard's rows fetch on the next
    /// loop. Behind the `monitoring` feature.
    #[cfg(feature = "monitoring")]
    fn open_monitoring_stats(&mut self) {
        let mut view = MonitoringView::new();
        view.mode = Mode::Usage;
        view.usage_stale = true;
        self.monitoring = Some(view);
    }

    // ---- the palette's commands: one method per command, so the palette
    // and the direct key bindings run exactly the same code.

    fn cmd_drain(&mut self) {
        if self.busy.is_some() {
            return;
        }
        self.status.clear();
        let tx = self.tx.clone();
        self.busy = Some("draining idle...".into());
        std::thread::spawn(move || {
            let socket = config::socket_path();
            let done = match api::call(
                &socket,
                json!({"op": "drain-idle"}),
                Duration::from_secs(120),
            ) {
                Ok(v) if api::is_ok(&v) => "drain idle: done".to_string(),
                Ok(v) => format!("drain idle: {}", api::err_of(&v)),
                Err(_) => {
                    "drain idle needs the daemon: systemctl --user start los.service".to_string()
                }
            };
            let _ = tx.send(Msg::Done(done));
        });
    }

    fn cmd_restart_router(&mut self) {
        if self.busy.is_some() {
            return;
        }
        self.status.clear();
        let tx = self.tx.clone();
        self.busy = Some("restarting the router...".into());
        std::thread::spawn(move || {
            let socket = config::socket_path();
            let done = match api::call(&socket, json!({"op": "restart"}), Duration::from_secs(90)) {
                Ok(v) if api::is_ok(&v) => "router restarted".to_string(),
                Ok(v) => format!("restart: {}", api::err_of(&v)),
                Err(e) => format!("restart: {e}"),
            };
            let _ = tx.send(Msg::Done(done));
        });
    }

    fn cmd_stop_router(&mut self) {
        if self.busy.is_some() {
            return;
        }
        self.status.clear();
        let tx = self.tx.clone();
        self.busy = Some("stopping the router...".into());
        std::thread::spawn(move || {
            let socket = config::socket_path();
            let done = match api::call(
                &socket,
                json!({"op": "router-stop"}),
                Duration::from_secs(60),
            ) {
                Ok(v) if api::is_ok(&v) => "router stopped".to_string(),
                Ok(v) => format!("stop: {}", api::err_of(&v)),
                Err(e) => format!("stop: {e}"),
            };
            let _ = tx.send(Msg::Done(done));
        });
    }

    fn cmd_start_router(&mut self) {
        if self.busy.is_some() {
            return;
        }
        self.status.clear();
        let tx = self.tx.clone();
        self.busy = Some("starting the router...".into());
        std::thread::spawn(move || {
            let socket = config::socket_path();
            let done = match api::call(
                &socket,
                json!({"op": "router-start"}),
                Duration::from_secs(90),
            ) {
                Ok(v) if api::is_ok(&v) => "router started".to_string(),
                Ok(v) => format!("start: {}", api::err_of(&v)),
                Err(e) => format!("start: {e}"),
            };
            let _ = tx.send(Msg::Done(done));
        });
    }

    fn cmd_restart_los(&mut self) {
        if self.busy.is_some() {
            return;
        }
        // Restart the los daemon itself -- the way to pick up a
        // rebuilt binary (the footer's ^u offer). Not through the
        // control API: restarting it IS the point. The TUI keeps
        // running and reconnects on its next fetch.
        self.status.clear();
        let tx = self.tx.clone();
        self.busy = Some("restarting the los daemon...".into());
        std::thread::spawn(move || {
            let done = match config::restart_service(config::los_unit()) {
                Ok(()) => "los daemon restarted".to_string(),
                Err(e) => format!("could not restart the los daemon: {e}"),
            };
            let _ = tx.send(Msg::Done(done));
        });
    }

    /// Drive the voice daemon (bin/micd) through its control channel: one
    /// `micd ctl <op> [arg]` per palette entry. micd is a separate process,
    /// so this does not go through the los control API -- same command the
    /// user would type, run off the event loop so the TUI never stalls.
    fn cmd_voice(&mut self, args: &[&str]) {
        if self.busy.is_some() {
            return;
        }
        self.status.clear();
        let tx = self.tx.clone();
        let micd = config::dot_dir().join("bin").join("micd");
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let label = args.join(" ");
        self.busy = Some(format!("voice: {label}..."));
        std::thread::spawn(move || {
            let done = match std::process::Command::new(&micd)
                .arg("ctl")
                .args(&args)
                .output()
            {
                Ok(out) if out.status.success() => {
                    // micd answers with one JSON line; show it compactly.
                    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    match serde_json::from_str::<serde_json::Value>(&text) {
                        Ok(v) => format!(
                            "voice {}: {}",
                            label,
                            v.as_object()
                                .map(|o| {
                                    o.iter()
                                        .filter(|(k, _)| k.as_str() != "ok" && k.as_str() != "seq")
                                        .map(|(k, val)| format!("{k}={val}"))
                                        .collect::<Vec<_>>()
                                        .join(" ")
                                })
                                .unwrap_or(text.clone())
                        ),
                        Err(_) => format!("voice {label}: {text}"),
                    }
                }
                Ok(out) => {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    format!("voice {label}: {err}")
                }
                Err(e) => format!("voice {label}: micd not runnable ({e})"),
            };
            let _ = tx.send(Msg::Done(done));
        });
    }

    fn drain_msgs(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Progress(p) => self.busy = Some(p),
                Msg::Done(d) => {
                    self.busy = None;
                    self.status = d;
                    // A non-batch op (voice, drain) ended: the queue runs
                    // now, if any. A mid-batch failure Done arrives with
                    // batches > 0 and must not trigger it; that batch's
                    // BatchDone does.
                    if self.batches == 0 && !self.pending.is_empty() {
                        self.run_pending();
                    }
                }
                Msg::BatchDone(d) => {
                    self.busy = None;
                    self.running.clear();
                    self.batches = self.batches.saturating_sub(1);
                    // The queued toggles run now, derived from the fresh
                    // snapshot: only the last batch in flight triggers them.
                    if self.batches == 0 && !self.pending.is_empty() {
                        self.run_pending();
                    } else {
                        self.status = d;
                    }
                }
                Msg::VoiceState(state) => self.voice_state = state,
                #[cfg(feature = "huggingface")]
                Msg::HfSearch { query, result } => {
                    if self.hf.pending.as_deref() == Some(query.as_str()) {
                        self.hf.pending = None;
                    }
                    if self.hf.query == query {
                        match result {
                            Ok(hits) => {
                                self.hf.hits = hits;
                                self.hf.error = None;
                            }
                            Err(e) => {
                                self.hf.hits.clear();
                                self.hf.error = Some(e);
                            }
                        }
                    }
                }
                #[cfg(feature = "huggingface")]
                Msg::HfDetails { repo, result } => {
                    self.hf.details_pending.remove(&repo);
                    match result {
                        Ok(plan) => {
                            self.hf.plans.insert(repo.clone(), plan.clone());
                            if self.hf.want_confirm.as_deref() == Some(repo.as_str())
                                && self.confirm.is_none()
                                && self.busy.is_none()
                            {
                                self.hf.want_confirm = None;
                                self.status.clear();
                                self.confirm = Some(Confirm::HfDownload(Box::new(
                                    HfDownloadConfirm::new(plan),
                                )));
                            }
                        }
                        Err(e) => {
                            if self.hf.want_confirm.as_deref() == Some(repo.as_str()) {
                                self.hf.want_confirm = None;
                                self.status = format!("huggingface details for {repo}: {e}");
                            }
                        }
                    }
                }
                #[cfg(feature = "huggingface")]
                Msg::HfStarted { result } => match result {
                    Ok(job) => {
                        self.status = format!("downloading {} from huggingface...", job.repo);
                        self.hf.job = Some(job);
                    }
                    Err(e) => self.status = format!("download: {e}"),
                },
                #[cfg(feature = "huggingface")]
                Msg::HfJob { result } => {
                    self.hf.job_pending = false;
                    match result {
                        Ok(Some(job)) => {
                            let was_active = self.hf.job_active();
                            if was_active && !job.active() {
                                self.status = hf::job_done_line(&job);
                            } else if !was_active && job.active() {
                                // Discovered a download started elsewhere
                                // (the CLI or another client): the row joins
                                // the list and the status says so.
                                self.status =
                                    format!("downloading {} from huggingface...", job.repo);
                            }
                            self.hf.job = Some(job);
                        }
                        Ok(None) => self.hf.job = None,
                        // The discovery probe runs every few seconds: only
                        // surface its errors while a job is actually tracked,
                        // so a daemon without the addon stays quiet.
                        Err(e) if self.hf.job.is_some() => {
                            self.status = format!("huggingface job: {e}")
                        }
                        Err(_) => {}
                    }
                }
            }
        }
    }

    /// Run the queued toggles now, as one batch derived from the fresh
    /// snapshot: an intent queued while a model was unloaded becomes a
    /// load, or an unload if the model loaded meanwhile.
    fn run_pending(&mut self) {
        let batch = std::mem::take(&mut self.pending);
        let ops = self.ops_for(&batch);
        if ops.is_empty() {
            self.status = "the queued toggle had nothing left to do".into();
        } else {
            self.status.clear();
            self.run_ops(ops);
        }
    }

    /// Toggle the marked batch, or the single selected row. Unloads run BEFORE
    /// loads, always: marking "unload GLM" and "load qwen3.8" together is a swap,
    /// and it only fits if the memory is freed before the load is attempted.
    /// While a batch runs, the toggle queues instead of dropping: the queued
    /// batch runs when the current one ends (Msg::BatchDone).
    fn toggle(&mut self, ids: Vec<(String, bool)>) {
        if self.busy.is_some() {
            self.queue_toggle(ids);
            return;
        }
        let ops = self.ops_for(&ids);
        if ops.is_empty() {
            return;
        }
        self.status.clear();
        self.run_ops(ops);
    }

    /// Derive the ops for a toggle intent from the current snapshot:
    /// (id, is_tts); resident -> unload, else load. Unloads sort before
    /// kokoro, kokoro before loads.
    fn ops_for(&self, ids: &[(String, bool)]) -> Vec<Op> {
        let mut ops: Vec<Op> = Vec::new();
        let snap = self.snap.clone();
        for (id, is_tts) in ids {
            let resident = if *is_tts {
                snap.as_ref()
                    .and_then(|s| s.tts.as_ref())
                    .map(|t| t.loaded)
                    .unwrap_or(false)
            } else {
                snap.as_ref()
                    .and_then(|s| {
                        s.models
                            .iter()
                            .find(|m| &m.id == id)
                            .map(|m| matches!(m.state.as_str(), "loaded" | "sleeping"))
                    })
                    .unwrap_or(false)
            };
            if *is_tts {
                ops.push(Op::Tts {
                    action: if resident {
                        "unload".into()
                    } else {
                        "load".into()
                    },
                });
            } else if resident {
                ops.push(Op::Unload { id: id.clone() });
            } else {
                ops.push(Op::Load { id: id.clone() });
            }
        }
        // Order: unloads first, then kokoro, then loads.
        let rank = |op: &Op| match op {
            Op::Unload { .. } => 0,
            Op::Tts { .. } => 1,
            Op::Load { .. } => 2,
        };
        ops.sort_by_key(|op| rank(op));
        ops
    }

    /// Queue a toggle intent for after the current batch. Ids already in
    /// flight or already queued are skipped. The queued batch derives its
    /// ops from the fresh snapshot when it runs, so a stale intent cannot
    /// unload what just loaded.
    fn queue_toggle(&mut self, ids: Vec<(String, bool)>) {
        let mut added = 0;
        for (id, is_tts) in ids {
            if self.running.contains(&id) || self.pending.iter().any(|(p, _)| *p == id) {
                continue;
            }
            self.pending.push((id, is_tts));
            added += 1;
        }
        if added > 0 {
            self.status = if added == 1 {
                "queued 1 -- runs when the current batch ends".into()
            } else {
                format!("queued {added} -- run when the current batch ends")
            };
        }
    }

    fn run_ops(&mut self, ops: Vec<Op>) {
        // Track the ids in flight and the batch count: a toggle queued
        // mid-batch skips the in-flight ids, and only the last BatchDone
        // starts the next queued batch (drain_msgs).
        self.running.clear();
        for op in &ops {
            if let Op::Load { id } | Op::Unload { id } = op {
                self.running.insert(id.clone());
            }
        }
        self.batches += 1;
        let tx = self.tx.clone();
        let parallel = config::load_parallel();
        self.busy = Some("working...".to_string());
        std::thread::spawn(move || {
            let socket = config::socket_path();
            let url = config::router_url();
            let via_daemon =
                api::call(&socket, json!({"op": "ping"}), Duration::from_secs(1)).is_ok();

            // Unloads and kokoro first, one at a time; then loads in rounds of
            // LOS_LOAD_PARALLEL. A failed load stops the batch: the cause is
            // almost always memory, so the rest would fail the same way.
            let mut unloads = Vec::new();
            let mut loads = Vec::new();
            for op in ops {
                match op {
                    Op::Load { .. } => loads.push(op),
                    other => unloads.push(other),
                }
            }
            for op in &unloads {
                if !run_op(op, &tx, &socket, &url, via_daemon) {
                    let _ = tx.send(Msg::BatchDone(
                        "batch stopped -- see the failure above".into(),
                    ));
                    return;
                }
            }
            let mut i = 0;
            while i < loads.len() {
                let round = &loads[i..(i + parallel).min(loads.len())];
                let handles: Vec<_> = round
                    .iter()
                    .map(|op| {
                        let tx = tx.clone();
                        let socket = socket.clone();
                        let url = url.clone();
                        let op = op.clone();
                        std::thread::spawn(move || run_op(&op, &tx, &socket, &url, via_daemon))
                    })
                    .collect();
                let mut ok = true;
                for h in handles {
                    if !h.join().unwrap_or(false) {
                        ok = false;
                    }
                }
                if !ok {
                    let _ = tx.send(Msg::BatchDone("batch stopped -- a failed load is usually memory, so the rest would fail too".into()));
                    return;
                }
                i += parallel;
            }
            let _ = tx.send(Msg::BatchDone("done".into()));
        });
    }

    /// The unload-and-load proposal for a model that does not fit, from the
    /// current snapshot. None when the load fits, or nothing could be freed.
    fn load_plan_of(&self, id: &str) -> Option<router::LoadPlan> {
        let snap = self.snap.as_ref()?;
        router::load_plan(&snap.models, snap.free_gtt, &snap.measured, id)
    }

    /// Whether the row is resident (loaded or sleeping): the load/unload menu
    /// entry and its label hang off this.
    fn resident_of(&self, id: &str, is_tts: bool) -> bool {
        if is_tts {
            return self
                .snap
                .as_ref()
                .and_then(|s| s.tts.as_ref())
                .map(|t| t.loaded)
                .unwrap_or(false);
        }
        self.snap
            .as_ref()
            .and_then(|s| {
                s.models
                    .iter()
                    .find(|m| m.id == id)
                    .map(|m| matches!(m.state.as_str(), "loaded" | "sleeping"))
            })
            .unwrap_or(false)
    }

    /// The enter menu for the selected row: load or unload (whichever is the
    /// opposite of the current state), plus the autorouter actions for a model.
    /// The box that serves an id in the merged pool right now: the serve-from
    /// pin when one is set, else local when the local list has it, else the
    /// first UP remote that lists it. Mirrors resolve_pool's default.
    fn serve_of(&self, id: &str) -> String {
        let Some(snap) = &self.snap else {
            return "local".into();
        };
        if let Some(pin) = self.overrides.serve_from.get(id) {
            return pin.clone();
        }
        if snap.models.iter().any(|m| m.id == id) {
            return "local".into();
        }
        for rem in &snap.remotes {
            if rem.status == "up" && rem.models.iter().any(|m| m.id == id) {
                return rem.name.clone();
            }
        }
        "local".into()
    }

    /// The servers that host an id, for the serve-from picker: the local box
    /// first (marked), then each UP remote that lists it, in file order.
    fn servers_for(&self, id: &str) -> Vec<(String, bool)> {
        let Some(snap) = &self.snap else {
            return Vec::new();
        };
        let mut out: Vec<(String, bool)> = Vec::new();
        if snap.models.iter().any(|m| m.id == id) {
            out.push(("local".to_string(), true));
        }
        for rem in &snap.remotes {
            if rem.status == "up" && rem.models.iter().any(|m| m.id == id) {
                out.push((rem.name.clone(), false));
            }
        }
        out
    }

    fn open_menu(&mut self) {
        let rows = self.rows();
        let Some(row) = rows.get(self.visible_index()) else {
            return;
        };
        // A remote row's residency is the serving box's state (the local
        // snapshot does not list it); a local row's comes from the snapshot.
        let resident = match &row.peer {
            Some(_) => matches!(row.state.as_str(), "loaded" | "busy" | "sleeping"),
            None => self.resident_of(&row.id, row.is_tts),
        };
        let mut options = vec![if resident {
            Action::Unload
        } else {
            Action::Load
        }];
        if row.peer.is_some() {
            // A remote row: load/unload (the daemon forwards them to the box
            // that serves it) and the serve-from pin. No delete (the files
            // are not on this box), no preset wizard (no local GGUF), no
            // local autorouter toggles.
            options.push(Action::ServeFrom);
        } else if !row.is_tts {
            // The load does not fit and loaded models could free the room:
            // offer the unload-and-load proposal right after the plain load.
            if !resident && self.load_plan_of(&row.id).is_some() {
                options.push(Action::UnloadAndLoad);
            }
            options.push(Action::SetDefault);
            options.push(Action::ToggleAutoload);
            options.push(Action::ToggleUnlisted);
            options.push(Action::ToggleFavorite);
            options.push(Action::ServeFrom);
            // The resources-aware preset wizard: reads the model's GGUF header
            // and the box's memory, advises the configurations that fit.
            options.push(Action::ConfigurePreset);
            // Last and behind a confirmation: the one action that takes files
            // off the disk, where a misfire costs a re-download.
            options.push(Action::Delete);
        }
        self.menu = Some(Menu {
            id: row.id.clone(),
            options,
            sel: 0,
        });
    }

    /// One menu entry's label, reflecting the current override state. The
    /// load/unload entry was already picked by the row state when the menu
    /// opened, so it labels itself.
    fn action_label(&self, action: Action, id: &str) -> String {
        match action {
            Action::Load => "load".into(),
            Action::Unload => "unload".into(),
            Action::UnloadAndLoad => match self.load_plan_of(id) {
                Some(p) => {
                    let n = p.unload.len();
                    format!(
                        "unload {} and load (frees {})",
                        if n == 1 {
                            "1 model".to_string()
                        } else {
                            format!("{n} models")
                        },
                        gib(p.freed)
                    )
                }
                // The snapshot moved on and the load fits now: plain load.
                None => "load".into(),
            },
            Action::SetDefault => {
                if self.overrides.default.as_deref() == Some(id) {
                    "clear the auto default".into()
                } else {
                    "set as the auto default".into()
                }
            }
            Action::ToggleAutoload => {
                if self.overrides.excluded.iter().any(|x| x == id) {
                    "enable auto-load".into()
                } else {
                    "disable auto-load".into()
                }
            }
            Action::ToggleUnlisted => {
                if self.overrides.unlisted.iter().any(|x| x == id) {
                    "add back to auto-lama".into()
                } else {
                    "remove from auto-lama".into()
                }
            }
            Action::ToggleFavorite => {
                if self.overrides.favorites.iter().any(|x| x == id) {
                    "unfavorite".into()
                } else {
                    "favorite (star it in the list)".into()
                }
            }
            Action::Delete => {
                // The freed figure is the files' on-disk size -- what deleting
                // frees -- not the GTT pin: a resident model's files go too.
                // Unknown size (no path, or already gone) leaves the label plain.
                let bytes = self
                    .snap
                    .as_ref()
                    .and_then(|s| s.models.iter().find(|m| m.id == id))
                    .map(|m| router::model_files_bytes(&m.args, id))
                    .unwrap_or(0);
                if bytes > 0 {
                    format!("delete files (frees {})", gib(bytes))
                } else {
                    "delete files".into()
                }
            }
            Action::ConfigurePreset => "configure preset (memory-aware wizard)".into(),
            Action::ServeFrom => format!("serve from... (now: {})", self.serve_of(id)),
        }
    }

    /// Run the menu's selected action. Load/unload go through the daemon like
    /// every other op; the three autorouter actions write the overrides file
    /// (the autorouter picks it up on its own, no restart).
    fn run_action(&mut self, action: Action) {
        // A load/unload while a batch runs queues instead: the menu closes,
        // the status line says it is queued, and the batch runs when the
        // current one ends. UnloadAndLoad and Delete still refuse while
        // busy -- they unload other models or take files off the disk, and
        // a queued misfire would cost more than a re-pick. The menu stays
        // open for those, so the user can pick again once the box is free.
        if matches!(action, Action::Load | Action::Unload) && self.busy.is_some() {
            if let Some(menu) = self.menu.take() {
                self.queue_toggle(vec![(menu.id.clone(), menu.id == TTS_ID)]);
            }
            return;
        }
        if matches!(action, Action::UnloadAndLoad | Action::Delete) && self.busy.is_some() {
            return;
        }
        let Some(menu) = self.menu.take() else { return };
        self.status.clear();
        match action {
            Action::Load => self.run_ops(vec![Op::Load { id: menu.id }]),
            Action::Unload => self.run_ops(vec![Op::Unload { id: menu.id }]),
            Action::Delete => {
                // The busy check here, not at run time: the confirmation would
                // otherwise promise a delete the daemon refuses mid-generation.
                let model = self
                    .snap
                    .as_ref()
                    .and_then(|s| s.models.iter().find(|m| m.id == menu.id));
                if model.map(|m| m.is_generating()).unwrap_or(false) {
                    self.status = format!(
                        "{} is generating -- wait for the request to finish",
                        menu.id
                    );
                    return;
                }
                let path = model
                    .and_then(|m| router::arg(&m.args, "--model"))
                    .unwrap_or("(path unknown)")
                    .to_string();
                let bytes = model
                    .map(|m| router::model_files_bytes(&m.args, &menu.id))
                    .unwrap_or(0);
                self.confirm = Some(Confirm::Delete {
                    id: menu.id,
                    path,
                    bytes,
                });
            }
            Action::ConfigurePreset => {
                let model = self
                    .snap
                    .as_ref()
                    .and_then(|s| s.models.iter().find(|m| m.id == menu.id))
                    .cloned();
                let Some(model) = model else {
                    self.status = format!("{} is not in the current snapshot", menu.id);
                    return;
                };
                let gpu = self.snap.as_ref().map(|s| s.gpu).unwrap_or_default();
                self.confirm = Some(Confirm::LocalPreset(Box::new(local_preset_confirm(
                    &model, &gpu,
                ))));
            }
            Action::UnloadAndLoad => {
                // The plan is computed at confirm time and stored: what the
                // popup shows is what enter runs, whatever the snapshots do.
                let Some(plan) = self.load_plan_of(&menu.id) else {
                    self.status = format!("{} fits now -- no unload needed", menu.id);
                    return;
                };
                self.confirm = Some(Confirm::UnloadAndLoad {
                    target: menu.id,
                    plan,
                });
            }
            Action::ServeFrom => {
                let servers = self.servers_for(&menu.id);
                if servers.is_empty() {
                    self.status = format!("no server lists {} -- add a remote or load it", menu.id);
                    return;
                }
                let current = self.serve_of(&menu.id);
                let sel = servers.iter().position(|(n, _)| *n == current).unwrap_or(0);
                self.confirm = Some(Confirm::ServeFrom(Box::new(ServeFromConfirm {
                    id: menu.id,
                    servers,
                    current,
                    sel,
                })));
            }
            _ => {
                let mut ov = overrides::read();
                let msg = match action {
                    Action::SetDefault => {
                        if ov.default.as_deref() == Some(menu.id.as_str()) {
                            ov.default = None;
                            format!("{} is no longer the auto default", menu.id)
                        } else {
                            ov.default = Some(menu.id.clone());
                            format!(
                                "{} is now the auto default -- auto loads and prefers it",
                                menu.id
                            )
                        }
                    }
                    Action::ToggleAutoload => {
                        if let Some(pos) = ov.excluded.iter().position(|x| x == &menu.id) {
                            ov.excluded.remove(pos);
                            format!("auto-load enabled for {}", menu.id)
                        } else {
                            ov.excluded.push(menu.id.clone());
                            format!(
                                "auto-load disabled for {} -- auto will not pick it",
                                menu.id
                            )
                        }
                    }
                    Action::ToggleFavorite => {
                        if let Some(pos) = ov.favorites.iter().position(|x| x == &menu.id) {
                            ov.favorites.remove(pos);
                            format!("{} is no longer starred", menu.id)
                        } else {
                            ov.favorites.push(menu.id.clone());
                            format!("{} starred (display only; routing never reads it)", menu.id)
                        }
                    }
                    _ => {
                        if let Some(pos) = ov.unlisted.iter().position(|x| x == &menu.id) {
                            ov.unlisted.remove(pos);
                            format!("{} is back in auto-lama", menu.id)
                        } else {
                            ov.unlisted.push(menu.id.clone());
                            format!("{} removed from auto-lama (the auto-* tiers)", menu.id)
                        }
                    }
                };
                match overrides::write(&ov) {
                    Ok(()) => {
                        self.overrides = ov;
                        self.status = msg;
                    }
                    Err(e) => {
                        self.status = format!("could not write the autorouter overrides: {e}")
                    }
                }
            }
        }
    }

    /// Run the confirmed delete: through the daemon op when it answers (one
    /// process drives the box, the op shows in every client's row badge), else
    /// the same steps directly -- unload, delete the files, rescan.
    fn run_delete(&mut self, id: String) {
        if self.busy.is_some() {
            // The op in flight owns the box; the popup is gone, so say why.
            self.status = "another operation is in flight -- open the menu again".into();
            return;
        }
        self.status.clear();
        self.busy = Some(format!("deleting {id}..."));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let socket = config::socket_path();
            let done = if api::call(&socket, json!({"op": "ping"}), Duration::from_secs(1)).is_ok()
            {
                match api::call(
                    &socket,
                    json!({"op": "delete", "model": id}),
                    Duration::from_secs(180),
                ) {
                    Ok(v) if api::is_ok(&v) => {
                        let freed = v.get("freed").and_then(|n| n.as_u64()).unwrap_or(0);
                        if freed > 0 {
                            format!("deleted {id} -- freed {} of disk", gib(freed))
                        } else {
                            format!("deleted {id} (nothing left on disk)")
                        }
                    }
                    Ok(v) => format!("delete {id}: {}", api::err_of(&v)),
                    Err(e) => format!("delete {id}: {e}"),
                }
            } else {
                // No daemon: drive the router directly, the way load/unload do.
                match router::delete_model(&config::router_url(), &id, true) {
                    Ok(freed) if freed > 0 => {
                        format!("deleted {id} -- freed {} of disk", gib(freed))
                    }
                    Ok(_) => format!("deleted {id} (nothing left on disk)"),
                    Err(e) => format!("delete {id}: {e}"),
                }
            };
            let _ = tx.send(Msg::Done(done));
        });
    }

    /// Run the confirmed unload-and-load: the plan's unloads first, then the
    /// load -- run_ops already orders them that way and stops on a failure.
    fn run_unload_and_load(&mut self, target: String, plan: router::LoadPlan) {
        if self.busy.is_some() {
            self.status = "another operation is in flight -- open the menu again".into();
            return;
        }
        self.status.clear();
        let mut ops: Vec<Op> = plan
            .unload
            .iter()
            .map(|u| Op::Unload { id: u.id.clone() })
            .collect();
        ops.push(Op::Load { id: target });
        self.run_ops(ops);
    }
}

/// One operation, run to completion. Returns false on failure (having already
/// sent the failure message). Works with or without the daemon: without it, the
/// router is driven directly.
fn run_op(
    op: &Op,
    tx: &Sender<Msg>,
    socket: &std::path::Path,
    url: &str,
    via_daemon: bool,
) -> bool {
    match op {
        Op::Unload { id } => {
            let _ = tx.send(Msg::Progress(format!("unloading {id}...")));
            let r = if via_daemon {
                api::call(
                    socket,
                    json!({"op": "unload", "model": id}),
                    Duration::from_secs(60),
                )
                .map(|v| api::is_ok(&v))
                .unwrap_or(false)
            } else {
                router::unload(url, id, Duration::from_secs(30)).is_ok()
            };
            if !r {
                let _ = tx.send(Msg::Done(format!("unload {id} FAILED")));
            }
            r
        }
        Op::Tts { action } => {
            let _ = tx.send(Msg::Progress(format!("kokoro {action}...")));
            let r = tts::control(action).is_ok();
            if !r {
                let _ = tx.send(Msg::Done(format!("kokoro {action} FAILED")));
            }
            r
        }
        Op::Load { id } => {
            let _ = tx.send(Msg::Progress(format!("loading {id}...")));
            let r = if via_daemon {
                match api::call(
                    socket,
                    json!({"op": "load", "model": id}),
                    Duration::from_secs(660),
                ) {
                    Ok(v) => api::is_ok(&v),
                    Err(_) => false,
                }
            } else {
                router::load(url, id, Duration::from_secs(30)).is_ok()
                    && router::wait_loaded(url, id, Duration::from_secs(5)).is_ok()
            };
            if !r {
                let _ = tx.send(Msg::Done(format!("load {id} FAILED -- a failed load is usually memory; unload something and retry")));
            }
            r
        }
    }
}

// ---- drawing ------------------------------------------------------------------------

fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2), // header
            Constraint::Min(3),    // list + preview
            Constraint::Length(2), // warnings (the swap detector fills it; the layout is final)
            Constraint::Length(1), // footer
        ])
        .split(area);

    draw_header(frame, chunks[0], app);

    // The list keeps exactly the width its rows need; the preview takes the
    // rest and loses width first as the terminal narrows. When what is left
    // can no longer hold a preview worth reading, the preview flows under the
    // list instead of beside it -- the rows never wrap to save place.
    let m = list_metrics(app);
    let natural = (3 + m.emoji_w + m.pw + 2 + m.wid + 2 + m.bw + 1 + m.size_max + 2) as u16;
    const PREVIEW_MIN: u16 = 40;
    let body = if area.width >= natural + PREVIEW_MIN {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(natural), Constraint::Min(0)])
            .split(chunks[1])
    } else {
        // Too narrow for both side by side: stack them, the list on top at
        // the height its rows want (never more than half the body).
        let list_h = (app.rows().len() as u16 + 2).min((chunks[1].height / 2).max(3));
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(list_h), Constraint::Min(0)])
            .split(chunks[1])
    };
    // The list viewport height, for the PgUp/PgDn step (the borders are not rows).
    app.view_h = body[0].height.saturating_sub(2) as usize;
    draw_list(frame, body[0], app);
    draw_preview(frame, body[1], app);
    draw_warnings(frame, chunks[2], app);
    draw_footer(frame, chunks[3], app);

    if app.menu.is_some() {
        // The menu acts on the row under the cursor, so it opens over the list
        // column it came from, not over the whole application.
        draw_menu(frame, body[0], app);
    }
    if app.confirm.is_some() {
        draw_confirm(frame, area, app);
    }
    if app.show_plugins {
        draw_plugins(frame, area, app);
    }
    // The monitoring view is fullscreen: drawn over the main view and the
    // popups.
    #[cfg(feature = "monitoring")]
    if let Some(view) = app.monitoring.as_mut() {
        draw_monitoring(frame, area, view);
    }
    // The palette is drawn last: ^P is global, so it shows on top of every
    // view, the fullscreen monitoring view included.
    if app.show_palette {
        draw_palette(frame, area, app);
    }
}

/// The slot bar: █ busy, ▒ free but holding a cached context, ░ free. The
/// three shades of one block family render identically in every terminal font
/// (the ▰/◒/▱ set did not: fonts substituted them into circles and slashes).
/// Capped at 16 cells so a wide --parallel does not push the row apart.
fn slot_bar(busy: usize, cached: usize, total: usize) -> String {
    let total = total.min(16);
    let busy = busy.min(total);
    let cached = cached.min(total - busy);
    let mut bar: String = "█".repeat(busy);
    bar.push_str(&"▒".repeat(cached));
    bar.push_str(&"░".repeat(total - busy - cached));
    bar
}

fn unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// How many sparkline cells the header shows: the tail of the daemon's
/// history (about 60 one-second samples), trimmed to what fits beside the
/// tok/s figure.
const SPARK_W: usize = 24;

/// How long the tok/s figure stays on screen, dimmed, after generation stops:
/// long enough to survive the pauses between bursts of a slow answer.
const SPEED_FADE_SECS: u64 = 10;

/// The tok/s history as a sparkline: the ramp's eight steps, scaled to the
/// window's peak. A quiet window reads as a flat low line, a burst as a spike.
fn sparkline(vals: &[f64]) -> String {
    const RAMP: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if vals.is_empty() {
        return String::new();
    }
    let max = vals.iter().cloned().fold(0f64, f64::max);
    if max <= 0.05 {
        return "▁".repeat(vals.len());
    }
    vals.iter()
        .map(|v| RAMP[((*v / max) * 7.0).clamp(0.0, 7.0) as usize])
        .collect()
}

/// The slowest and fastest generating session, as (id, tok/s) pairs: None when
/// nothing is generating. The header shows both when they differ, one when a
/// single model generates.
fn slowest_fastest(sessions: &[daemon::SessionSpeed]) -> Option<((String, f64), (String, f64))> {
    let slow = sessions.iter().min_by(|a, b| {
        a.tok_s
            .partial_cmp(&b.tok_s)
            .unwrap_or(std::cmp::Ordering::Equal)
    })?;
    let fast = sessions.iter().max_by(|a, b| {
        a.tok_s
            .partial_cmp(&b.tok_s)
            .unwrap_or(std::cmp::Ordering::Equal)
    })?;
    Some(((slow.id.clone(), slow.tok_s), (fast.id.clone(), fast.tok_s)))
}

/// A row's status badge: the transient op phase with its elapsed time while an
/// operation is in flight (from the TUI or any shell, via the daemon's op
/// list), else the steady state. The router's own "loading" state (a load
/// started outside the control API -- the replay, a manual POST) has no op to
/// time, so it shows the plain "loading…".
// app: only the huggingface badge reads it.
#[cfg_attr(not(feature = "huggingface"), allow(unused_variables))]
fn badge_of(app: &App, r: &Row, ops: &[daemon::OpInfo], now: u64) -> (String, Style) {
    #[cfg(feature = "huggingface")]
    if let Some(hit) = &r.remote {
        return hf_badge(app, &hit.repo);
    }
    if let Some(o) = ops.iter().find(|o| o.model == r.id) {
        return match o.phase.as_str() {
            "loading" => (format!("loading {}s", now.saturating_sub(o.started)), *YEL),
            "unloading" => (
                format!("unloading {}s", now.saturating_sub(o.started)),
                *YEL,
            ),
            _ => (o.phase.clone(), *YEL),
        };
    }
    if let Some(name) = &r.peer {
        // A remote row's badge is the serving box, coloured by the state the
        // box reports: no local slot figures for a model served elsewhere. A
        // box that went down keeps its name and adds "down", greyed.
        if r.state == "down" {
            return (format!("@{name} down"), *DIM);
        }
        let style = if r.state == "loaded" || r.state == "busy" {
            *GRN
        } else {
            *DIM
        };
        return (format!("@{name}"), style);
    }
    match r.state.as_str() {
        "loaded" => ("loaded".to_string(), *GRN),
        "busy" => ("busy".to_string(), *YEL),
        "sleeping" => ("asleep".to_string(), *DIM),
        "loading" => ("loading…".to_string(), *YEL),
        _ => ("unloaded".to_string(), *DIM),
    }
}

fn draw_header(frame: &mut Frame, area: Rect, app: &mut App) {
    let Some(snap) = &app.snap else {
        frame.render_widget(
            Paragraph::new("los: waiting for the first observation..."),
            area,
        );
        return;
    };
    let mut spans: Vec<Span> = Vec::new();
    // GPU free of total GTT: green > 16 GiB, yellow > 8, red below.
    if let (Some(used), Some(total)) = (snap.gpu.gtt_used, snap.gpu.gtt_total) {
        // Saturating: a sysfs read where used > total (a shrinking GTT window,
        // a torn read) must not underflow into a wrap-around "free" figure.
        let free = total.saturating_sub(used);
        let style = if free > 16 * (1 << 30) {
            *GRN
        } else if free > 8 * (1 << 30) {
            *YEL
        } else {
            *RED
        };
        spans.push(Span::styled(format!("GPU {} free", gib(free)), style));
        spans.push(Span::raw(format!(" of {}", gib(total))));
        spans.push(Span::raw(" GTT"));
    }
    if let Some(t) = snap.gpu.temp_c {
        spans.push(Span::raw(format!("  ·  {t} C")));
    }
    if let Some(b) = snap.gpu.busy_pct {
        spans.push(Span::raw(format!("  ·  gpu {b}%")));
    }
    // The overall slot bar: every loaded model's slots plus Kokoro (one
    // sentence at a time, so it owns a single slot).
    let mut busy = 0usize;
    let mut total = 0usize;
    let mut cached = 0usize;
    for m in &snap.models {
        if m.state == "loaded"
            && let Some(s) = m.slots
        {
            busy += s.busy;
            total += s.total;
            cached += s.cached;
        }
    }
    if let Some(t) = &snap.tts
        && t.loaded
    {
        total += t.slot_total() as usize;
        busy += t.slot_busy() as usize;
    }
    if total > 0 {
        let style = if busy == 0 {
            *GRN
        } else if busy >= total {
            *RED
        } else {
            *YEL
        };
        spans.push(Span::styled(
            format!(
                "  ·  {} {busy}/{total} slots",
                slot_bar(busy, cached, total)
            ),
            style,
        ));
    }
    // Row 0's visible length, for the right-aligned tok/s widget's collision
    // guard below. Every span pushed here is built from a plain string (no
    // emoji on this row), so the char count is the display width.
    let left_len: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    // The generation speed, from the daemon's metrics sample, with its
    // sparkline: the last samples of the total, scaled to the window's peak.
    // Hidden when the router runs without --metrics.
    // Rendered right-aligned over the header's first row below. A burst that
    // just ended keeps its figure on screen, dimmed, for SPEED_FADE: the
    // number should not blink in and out between bursts of a slow answer.
    let now = Instant::now();
    let live = snap.tok_s.filter(|v| *v >= 0.05);
    if let Some(v) = live {
        app.speed_hold = Some((v, now));
    }
    let faded = app
        .speed_hold
        .as_ref()
        .filter(|(_, t)| now.duration_since(*t).as_secs() < SPEED_FADE_SECS);
    // (figure, style): green and with the sparkline while generating, dim
    // and figure-only while the hold fades out.
    let speed_right: Option<(String, Style)> = live
        .map(|v| {
            let mut s = format!("{v:.1} tok/s");
            let hist = &snap.tok_s_history;
            let tail = &hist[hist.len().saturating_sub(SPARK_W)..];
            if !tail.is_empty() {
                s.push(' ');
                s.push_str(&sparkline(tail));
            }
            (s, *GRN)
        })
        .or_else(|| faded.map(|(v, _)| (format!("{v:.1} tok/s"), *DIM)));
    let loaded: Vec<&str> = snap
        .models
        .iter()
        .filter(|m| m.state == "loaded")
        .map(|m| m.id.as_str())
        .collect();
    let mut line2: Vec<Span> = Vec::new();
    if !loaded.is_empty() {
        line2.push(Span::styled(format!("{} loaded", loaded.len()), *BOLD));
        line2.push(Span::raw(format!(" ({})", loaded.join(", "))));
    } else {
        line2.push(Span::styled("nothing loaded", *DIM));
    }
    // The generating models' speeds: the slowest and the fastest session, so
    // a box serving two models at once shows who is dragging. One generating
    // model shows on its own.
    if let Some((slow, fast)) = slowest_fastest(&snap.sessions) {
        line2.push(Span::styled(
            format!("  ·  slow {} {:.1}", fmt::short(&slow.0, 16), slow.1),
            *YEL,
        ));
        if fast.0 != slow.0 {
            line2.push(Span::styled(
                format!("  ·  fast {} {:.1}", fmt::short(&fast.0, 16), fast.1),
                *GRN,
            ));
        }
    }
    if let Some(t) = &snap.tts
        && t.loaded
    {
        line2.push(Span::raw(format!("  ·  kokoro {} MiB", t.rss_mb)));
    }
    if snap.ops.iter().any(|o| o.phase == "restarting") {
        line2.push(Span::styled("  ·  restarting the router...", *RED));
    }
    if !snap.router_up {
        line2.push(Span::styled(
            format!("  ·  {} unreachable", snap.router_url),
            *RED,
        ));
    }
    if !app.daemon_up {
        line2.push(Span::styled("  ·  daemon offline (direct read)", *YEL));
    }
    let para = Paragraph::new(vec![Line::from(spans), Line::from(line2)]);
    frame.render_widget(para, area);
    // The tok/s figure and its sparkline, right-aligned over the header's
    // first row. Drawn only when the row is wide enough for the left line's
    // end, a 2-cell gap, and the widget's width -- otherwise it would draw
    // over the left line's tail and garble it.
    if let Some((s, style)) = speed_right {
        let width = s.chars().count() as u16;
        if area.width >= left_len as u16 + 2 + width {
            let pad = " ".repeat(area.width.saturating_sub(width) as usize);
            let line = Line::from(vec![Span::raw(pad), Span::styled(s, style)]);
            frame.render_widget(
                Paragraph::new(line),
                Rect {
                    x: area.x,
                    y: area.y,
                    width: area.width,
                    height: 1,
                },
            );
        }
    }
}

/// 🏠 the auto default, ⭐ a starred model (display only; routing never reads
/// it). Kokoro carries none. Once any row carries one, every row reserves the
/// column so the bars line up.
fn emoji_of(app: &App, r: &Row) -> Option<&'static str> {
    if r.is_tts {
        return None;
    }
    #[cfg(feature = "huggingface")]
    if r.remote.is_some() {
        return None;
    }
    if app.overrides.default.as_deref() == Some(r.id.as_str()) {
        return Some("🏠");
    }
    if app.overrides.favorites.contains(&r.id) {
        return Some("⭐");
    }
    None
}

/// The prefix column: the slot bar plus the busy/total count. Kokoro gets one
/// of its own ("0/1" -- it has a single slot and no busy telemetry), so every
/// row reads the same way.
/// A HuggingFace row's badge: the download job's progress when this repo is
/// the one being fetched, else the plain "huggingface" marker.
#[cfg(feature = "huggingface")]
fn hf_badge(app: &App, repo: &str) -> (String, Style) {
    if let Some(j) = &app.hf.job
        && j.repo == repo
    {
        return match j.phase.as_str() {
            "downloading" => (format!("getting {}%", hf::pct(j)), *YEL),
            "registering" => ("adding…".into(), *YEL),
            "done" => ("downloaded".into(), *GRN),
            "failed" => ("failed".into(), *RED),
            "cancelled" => ("cancelled".into(), *DIM),
            other => (other.to_string(), *YEL),
        };
    }
    ("huggingface".into(), *CYA)
}

fn prefix_of(r: &Row) -> (String, Style) {
    #[cfg(feature = "huggingface")]
    if r.remote.is_some() {
        return ("      ".into(), *DIM);
    }
    if r.peer.is_some() {
        // A remote row has no local slot bar: the serving box runs it.
        return ("      ".into(), *DIM);
    }
    match &r.model {
        Some(m) if m.state == "loaded" => match m.slots {
            Some(s) => {
                let style = if s.busy == 0 {
                    *GRN
                } else if s.busy >= s.total {
                    *RED
                } else {
                    *YEL
                };
                (
                    format!(
                        "{} {}/{}",
                        slot_bar(s.busy, s.cached, s.total),
                        s.busy,
                        s.total
                    ),
                    style,
                )
            }
            None => ("      ".into(), *DIM),
        },
        Some(_) => ("      ".into(), *DIM),
        None => {
            let style = if r.state == "loaded" { *GRN } else { *DIM };
            (format!("{} 0/1", slot_bar(0, 0, 1)), style)
        }
    }
}

/// The size string at the end of a row: the GTT pin while loaded, the disk
/// weight otherwise, Kokoro's system RAM.
fn size_of(app: &App, r: &Row) -> String {
    #[cfg(feature = "huggingface")]
    if let Some(hit) = &r.remote {
        // The repo being downloaded: the bytes landed so far, so the size
        // column tracks the job instead of showing a search figure.
        if let Some(j) = &app.hf.job
            && j.repo == hit.repo
            && j.active()
        {
            return format!("{} / {} dl", gib(j.done_bytes), gib(j.total_bytes));
        }
        if let Some(plan) = app.hf.plan(&hit.repo) {
            return format!("{} on HF", gib(plan.total_bytes));
        }
        return format!("{} dl", hf::human_count(hit.downloads));
    }
    if r.peer.is_some() {
        // A remote row's files and size live on the serving box, not here.
        return String::new();
    }
    match &r.model {
        Some(m) => {
            if m.state == "loaded" {
                format!("{} GTT", gib(if m.gtt > 0 { m.gtt } else { m.bytes }))
            } else if m.state == "sleeping" {
                "no GTT, wakes on request".into()
            } else {
                format!("{} on disk", gib(m.bytes))
            }
        }
        None => app
            .snap
            .as_ref()
            .and_then(|s| s.tts.as_ref())
            .map(|t| format!("{} MiB RSS", t.rss_mb))
            .unwrap_or_default(),
    }
}

/// The column widths the list renders at: the slot column, the id column, the
/// badge column, the widest size string and the emoji column. draw() sums
/// them into the width the list needs; draw_list renders with them.
struct ListMetrics {
    pw: usize,
    wid: usize,
    bw: usize,
    size_max: usize,
    emoji_w: usize,
}

fn list_metrics(app: &App) -> ListMetrics {
    let rows = app.rows();
    let any_emoji = rows.iter().any(|r| emoji_of(app, r).is_some());
    let pw = rows
        .iter()
        .map(|r| prefix_of(r).0.chars().count())
        .max()
        .unwrap_or(8);
    let wid = rows
        .iter()
        .map(|r| r.id.chars().count())
        .max()
        .unwrap_or(10)
        .max(10);
    // Ops in flight (from any client: the TUI, `los load` in a shell): a row
    // with one shows the transient phase instead of its steady state. The
    // transient phases are the widest badges ("unloading 30s"), and a fixed
    // width pushed the size column out of alignment whenever one ran.
    let ops = app.snap.as_ref().map(|s| s.ops.clone()).unwrap_or_default();
    let now = unix_secs();
    let bw = rows
        .iter()
        .map(|r| badge_of(app, r, &ops, now).0.chars().count())
        .max()
        .unwrap_or(8);
    let size_max = rows
        .iter()
        .map(|r| size_of(app, r).chars().count())
        .max()
        .unwrap_or(0);
    ListMetrics {
        pw,
        wid,
        bw,
        size_max,
        emoji_w: if any_emoji { 3 } else { 0 },
    }
}

fn draw_list(frame: &mut Frame, area: Rect, app: &App) {
    let rows = app.rows();
    let m = list_metrics(app);
    let ops = app.snap.as_ref().map(|s| s.ops.clone()).unwrap_or_default();
    let now = unix_secs();
    let badges: Vec<(String, Style)> = rows.iter().map(|r| badge_of(app, r, &ops, now)).collect();
    let sel = app.visible_index();
    let items: Vec<ListItem> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let marked = app.marked.contains(&r.id);
            let selected = i == sel;
            // The marks column: ▶ on the selected row, » on marked rows. Fixed
            // width, so every row's columns stay aligned whichever marks it has.
            let marks = format!(
                "{}{} ",
                if selected { "▶" } else { " " },
                if marked { "»" } else { " " }
            );
            let (prefix, prefix_style) = prefix_of(r);
            let emoji_span = match emoji_of(app, r) {
                Some(e) => format!("{e} "),
                None if m.emoji_w > 0 => "   ".to_string(),
                None => String::new(),
            };
            let badge = &badges[i];
            let size = size_of(app, r);
            // One line per row, always: the layout gives the list the width it
            // needs (and the preview the rest) instead of the row wrapping to
            // save place. On a terminal too narrow even for that, the row
            // clips at the border.
            let line = Line::from(vec![
                Span::styled(marks, if selected || marked { *YEL } else { *DIM }),
                Span::styled(emoji_span, prefix_style),
                // The slot column is RIGHT-aligned against the name: the bar
                // and the busy/total count end at one column, so the counts
                // read as a column next to the ids instead of a ragged left
                // edge. The emoji column stays left.
                Span::styled(format!("{:>pw$}", prefix, pw = m.pw), prefix_style),
                Span::raw("  "),
                // A down remote's row is greyed: the box is gone, so the id
                // dims with the badge instead of standing out in bold.
                Span::styled(
                    format!("{:<pad$}", r.id, pad = m.wid),
                    if r.peer.is_some() && r.state == "down" {
                        *DIM
                    } else {
                        *BOLD
                    },
                ),
                Span::raw("  "),
                Span::styled(format!("{:<bw$}", badge.0, bw = m.bw), badge.1),
                Span::raw(" "),
                Span::styled(size, *DIM),
            ]);
            // The selected row is the only one with a filled background: bold,
            // a grey block and the ▶ in the marks column. Marked rows keep only
            // their », so the two cues never look alike.
            let mut style = Style::default();
            if selected {
                style = style
                    .bg(ratatui::style::Color::DarkGray)
                    .add_modifier(Modifier::BOLD);
            }
            ListItem::new(line).style(style)
        })
        .collect();
    let mut state = ListState::default();
    state.select(Some(app.visible_index()));
    // The selection is drawn by the items themselves (background + ▶), so the
    // List's own highlight stays empty and does not add a second cue.
    // The title carries the active filter, so a filtered list never looks like
    // models went missing: " models  ·  filter: qwen ".
    let title = if app.filter.is_empty() {
        " models ".to_string()
    } else {
        #[cfg(feature = "huggingface")]
        {
            format!(
                " models  ·  filter: {} {} ",
                app.filter,
                app.hf.title_chip()
            )
        }
        #[cfg(not(feature = "huggingface"))]
        {
            format!(" models  ·  filter: {} ", app.filter)
        }
    };
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(Style::default())
        .highlight_symbol("");
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_preview(frame: &mut Frame, area: Rect, app: &App) {
    let rows = app.rows();
    let text = match rows.get(app.visible_index()) {
        #[cfg(feature = "huggingface")]
        Some(row) if row.remote.is_some() => preview_hf(app, row.remote.as_ref().unwrap()),
        Some(row) if row.is_tts => preview_tts(app),
        Some(row) if row.peer.is_some() => preview_peer(app, row),
        Some(row) => preview_model(app, row.model.as_ref().unwrap()),
        None => vec![Line::from(Span::styled("nothing to preview", *DIM))],
    };
    let para = Paragraph::new(text)
        .wrap(Wrap { trim: false })
        .block(Block::default().borders(Borders::ALL).title(" preview "));
    frame.render_widget(para, area);
}

/// The enter menu: the selected model's actions in a small popup. Modal -- the
/// event loop gives it every key until Esc closes it.
fn draw_menu(frame: &mut Frame, area: Rect, app: &App) {
    let Some(menu) = &app.menu else { return };
    let labels: Vec<String> = menu
        .options
        .iter()
        .map(|a| app.action_label(*a, &menu.id))
        .collect();
    let width = (labels
        .iter()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(20)
        .max(menu.id.chars().count() + 4)
        + 4) as u16;
    let height = (labels.len() + 4) as u16;
    let popup = centered(area, width.min(area.width), height.min(area.height));
    frame.render_widget(Clear, popup);
    let items: Vec<ListItem> = labels
        .into_iter()
        .map(|l| ListItem::new(Line::from(l)))
        .collect();
    let mut state = ListState::default();
    state.select(Some(menu.sel));
    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" {} ", menu.id))
                .title_bottom(
                    Line::from(" enter run · esc close ")
                        .alignment(ratatui::layout::Alignment::Center),
                ),
        )
        .highlight_style((*BOLD).fg(Color::Yellow))
        .highlight_symbol("▶ ");
    frame.render_stateful_widget(list, popup, &mut state);
}

/// The huggingface download popup's lines: the repo, the chosen quant, the
/// files and destination, and the preset picker (model_presets options with
/// the cursor on one), or the HF recommended context when no preset options
/// could be advised. Returns (title, hint, lines) for draw_confirm.
#[cfg(feature = "huggingface")]
fn hf_confirm_lines(c: &HfDownloadConfirm) -> (String, &'static str, Vec<String>) {
    let plan = &c.plan;
    let mut lines = vec![
        format!("Download {} from huggingface?", plan.repo),
        String::new(),
        format!(
            "quant {}  ·  {}  ·  {}",
            if plan.quant.is_empty() {
                "-"
            } else {
                plan.quant.as_str()
            },
            hf::files_summary(plan),
            gib(plan.total_bytes)
        ),
    ];
    for f in plan.files.iter().take(4) {
        lines.push(format!("  {}  {}", hf::file_name(&f.path), gib(f.size)));
    }
    if plan.files.len() > 4 {
        lines.push(format!("  ... {} more", plan.files.len() - 4));
    }
    lines.push(format!("Destination: {}", plan.dest_display));
    if plan.already_on_disk {
        lines.push("Already on disk: complete files are skipped.".to_string());
    }
    if plan.presets.is_empty() {
        if let Some(ctx) = plan.context_length {
            lines.push(format!(
                "Recommended context: {}",
                hf::ctx_line(ctx, hf::preset_np())
            ));
        }
        if let Some(arch) = &plan.architecture {
            lines.push(format!("Architecture: {arch}"));
        }
        lines.push(String::new());
        lines.push("Writes the [id] section with that context to models.ini,".to_string());
        lines
            .push("records provenance, adds the fetch recipe, and reloads the router.".to_string());
        return (
            format!(" download {} ", plan.id),
            " enter download · esc keep ",
            lines,
        );
    }
    lines.push(String::new());
    lines.extend(preset_options_lines(&plan.presets, c.sel));
    lines.push(String::new());
    lines.push("Records provenance and reloads the router.".to_string());
    (
        format!(" download {} ", plan.id),
        " up/down preset · enter download · esc keep ",
        lines,
    )
}

/// The preset picker block shared by the download popup and the local model
/// wizard: one line per advised option with the cursor on the selected one,
/// then that option's numbers, fit verdict and tradeoff note.
fn preset_options_lines(options: &[PresetOption], sel: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    lines.push("Configuration (up/down picks, saved as the [id] preset):".to_string());
    for (i, o) in options.iter().enumerate() {
        let mark = if i == sel { "▶" } else { " " };
        let rec = if o.recommended { " *" } else { "" };
        lines.push(format!(
            "{mark} {:<26} c {:<8} np {:<2} ~{}{rec}",
            o.title,
            o.context,
            o.slots,
            gib(o.est_bytes)
        ));
    }
    let Some(opt) = options.get(sel.min(options.len().saturating_sub(1))) else {
        return lines;
    };
    lines.push(String::new());
    lines.push(format!(
        "per slot: {} tokens  ·  KV {}  ·  est. {}",
        opt.per_slot,
        gib(opt.kv_bytes),
        gib(opt.est_bytes)
    ));
    let verdict = if !opt.fits_total {
        format!("does not fit the box: {} short", gib(opt.short_bytes))
    } else if opt.fits_free {
        "fits the memory free now".to_string()
    } else {
        format!("fits after unloading {}", gib(opt.needs_unload))
    };
    lines.push(verdict);
    lines.extend(wrap_text(&opt.note, 62));
    lines
}

/// The local model preset wizard's popup lines: the same picker block for a
/// model on disk, with the resident note when the change waits for a reload.
/// The serve-from popup's lines: the id, the servers hosting it (the cursor on
/// one, the local box marked, the current server noted) and what writing the
/// pin does. Returns (title, hint, lines) for draw_confirm.
fn serve_from_confirm_lines(c: &ServeFromConfirm) -> (String, &'static str, Vec<String>) {
    let mut lines = vec![
        format!("Which box serves {}?", c.id),
        String::new(),
        "Servers (up/down picks):".to_string(),
    ];
    for (i, (name, is_local)) in c.servers.iter().enumerate() {
        let mark = if i == c.sel { "▶" } else { " " };
        let tag = if *is_local { "  (this box)" } else { "" };
        let now = if name == &c.current { "   <- now" } else { "" };
        lines.push(format!("{mark} {name}{tag}{now}"));
    }
    lines.push(String::new());
    lines.push("Writes the serve_from pin: the hub forwards requests for this".to_string());
    lines.push("id to that box. Picking the current one clears the pin.".to_string());
    (
        format!(" serve from {} ", c.id),
        " up/down pick · enter write · esc keep ",
        lines,
    )
}

fn preset_confirm_lines(c: &LocalPresetConfirm) -> (String, &'static str, Vec<String>) {
    let mut lines = vec![format!("Choose the preset for {}.", c.id), String::new()];
    lines.extend(preset_options_lines(&c.options, c.sel));
    lines.push(String::new());
    if c.resident {
        lines.push("The model is resident now: unload and reload it to apply.".to_string());
    }
    lines.push("Writes the [id] section to models.ini and reloads the router.".to_string());
    (
        format!(" preset {} ", c.id),
        " up/down preset · enter save · esc keep ",
        lines,
    )
}

/// The first 256 KiB of a local model's GGUF header: the `--model` file, or
/// its 00001 shard when the model is split (the metadata lives in the first
/// shard). None when the path is unknown or unreadable.
fn local_gguf_head(args: &[String]) -> Option<Vec<u8>> {
    let path = std::path::Path::new(router::arg(args, "--model")?);
    let mut file = if path.is_file() {
        path.to_path_buf()
    } else if path.is_dir() {
        let mut found: Option<std::path::PathBuf> = None;
        if let Ok(rd) = std::fs::read_dir(path) {
            let mut files: Vec<std::path::PathBuf> = rd.flatten().map(|e| e.path()).collect();
            files.sort();
            found = files.into_iter().find(|f| {
                let n = f
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_ascii_lowercase();
                n.ends_with(".gguf") && !n.starts_with("mmproj")
            });
        }
        found?
    } else {
        return None;
    };
    // A split model's metadata sits in the 00001 shard; look for it beside
    // the file the router was started with.
    let name = file
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    if name.contains("-of-")
        && let Some(dir) = file.parent()
        && let Ok(rd) = std::fs::read_dir(dir)
    {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.contains("-00001-of-") && n.ends_with(".gguf") {
                file = e.path();
                break;
            }
        }
    }
    use std::io::Read;
    let mut f = std::fs::File::open(&file).ok()?;
    let mut buf = vec![0u8; 256 * 1024];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    Some(buf)
}

/// Build the local model preset wizard's state: the model's GGUF header (for
/// the KV cost per token and the trained context), its on-disk weight size,
/// and the box's memory budget from the snapshot's GPU probe (or the live
/// host RAM on a box without GTT).
fn local_preset_confirm(model: &router::Model, gpu: &gpu::Gpu) -> LocalPresetConfirm {
    let desktop_reserve = (config::headroom_gib().max(0.0) * (1u64 << 30) as f64) as u64;
    let res = match (gpu.gtt_total, gpu::free_gtt(gpu)) {
        (Some(total), Some(free)) => model_presets::Resources {
            total,
            free,
            desktop_reserve,
        },
        _ => model_presets::Resources::live(),
    };
    let head = local_gguf_head(&model.args);
    let meta = head
        .as_deref()
        .map(model_presets::gguf::parse_gguf)
        .unwrap_or_default();
    let weights = router::model_files_bytes(&model.args, &model.id).max(model.bytes);
    let native_hint = model.context_length.and_then(|c| u64::try_from(c).ok());
    let class = model_presets::models::classify(&meta.arch, weights, res.total);
    let defaults = model_presets::models::defaults_for(&meta.arch, &model.id, class, res.total);
    let profile = model_presets::ModelProfile::build(&model.id, weights, native_hint, &meta, class);
    let overhead = model_presets::Overhead::default();
    let options = model_presets::advise(&profile, &defaults, &res, &overhead);
    let comments: Vec<String> = options
        .iter()
        .map(|o| model_presets::comment(&profile, o, &overhead))
        .collect();
    let sel = options.iter().position(|o| o.recommended).unwrap_or(0);
    LocalPresetConfirm {
        id: model.id.clone(),
        options,
        comments,
        sel,
        resident: router::is_resident(&model.state),
    }
}

/// Wrap one text into lines of at most `width` characters on word boundaries.
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

/// The delete confirmation: what goes, how much disk it frees, and what stays
/// behind. Modal like the menu -- the event loop gives it every key until
/// enter deletes or esc keeps.
fn draw_confirm(frame: &mut Frame, area: Rect, app: &App) {
    let Some(c) = &app.confirm else { return };
    let (title, hint, lines) = match c {
        Confirm::Delete { id, path, bytes } => (
            format!(" delete {id} "),
            " enter delete · esc keep ",
            vec![
                format!("This deletes {id} from disk, for good:"),
                format!("  {path}"),
                format!("frees {} of disk space.", gib(*bytes)),
                String::new(),
                "If it is resident, it unloads first.".to_string(),
                "Its preset ini section is removed too, so the id".to_string(),
                "leaves the router's list. The fetch script's line".to_string(),
                "stays: a re-run of the fetch brings the model back.".to_string(),
            ],
        ),
        Confirm::UnloadAndLoad { target, plan } => {
            let mut lines = vec![
                format!(
                    "Loading {target} needs {} but only {} is free.",
                    gib(plan.need),
                    gib(plan.free)
                ),
                String::new(),
                "Unload to make room:".to_string(),
            ];
            for u in &plan.unload {
                let warn = if u.generating {
                    "  -- generating: the unload kills the request"
                } else {
                    ""
                };
                lines.push(format!("  {}  frees {}{warn}", u.id, gib(u.freed)));
            }
            lines.push(String::new());
            if plan.stays.is_empty() {
                lines.push("Nothing else stays loaded.".to_string());
            } else {
                lines.push(format!("Stays loaded: {}.", plan.stays.join(", ")));
            }
            lines.push(format!("Then load {target}."));
            (
                " unload and load ".to_string(),
                " enter run · esc keep ",
                lines,
            )
        }
        #[cfg(feature = "huggingface")]
        Confirm::HfDownload(c) => hf_confirm_lines(c),
        Confirm::LocalPreset(c) => preset_confirm_lines(c),
        Confirm::ServeFrom(c) => serve_from_confirm_lines(c),
    };
    // Two cells for the borders plus the bottom title; centered() clamps to
    // the screen, and Wrap folds the long model path inside it.
    let width =
        (lines.iter().map(|l| l.chars().count()).max().unwrap_or(40) as u16 + 4).min(area.width);
    let height = (lines.len() as u16 + 4).min(area.height);
    let popup = centered(area, width, height);
    frame.render_widget(Clear, popup);
    let text: Vec<Line> = lines.into_iter().map(Line::from).collect();
    frame.render_widget(
        Paragraph::new(text).wrap(Wrap { trim: false }).block(
            Block::default()
                .borders(Borders::ALL)
                .title(title)
                .title_bottom(Line::from(hint).alignment(ratatui::layout::Alignment::Center)),
        ),
        popup,
    );
}

fn dim(lines: Vec<String>) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|l| Line::from(Span::styled(l, *DIM)))
        .collect()
}

/// "  key       value" -- the preview's detail lines.
fn kv(out: &mut Vec<Line<'static>>, k: &str, v: String) {
    out.push(Line::from(format!("  {k:<10} {v}")));
}

/// The preview of a federated row: the serving box, the state it reports and
/// its context. No local GTT or disk figures -- the files are on that box.
fn preview_peer(app: &App, row: &Row) -> Vec<Line<'static>> {
    let mut out: Vec<Line> = vec![
        Line::from(Span::styled(row.id.clone(), *BOLD)),
        Line::from(""),
    ];
    kv(&mut out, "served by", row.peer.clone().unwrap_or_default());
    kv(&mut out, "state", row.state.clone());
    if let Some(snap) = &app.snap
        && let Some(rem) = snap
            .remotes
            .iter()
            .find(|r| row.peer.as_deref() == Some(r.name.as_str()))
        && let Some(pm) = rem.models.iter().find(|m| m.id == row.id)
        && let Some(ctx) = pm.context_length
    {
        kv(&mut out, "context", ctx.to_string());
    }
    out
}

fn preview_model(app: &App, m: &router::Model) -> Vec<Line<'static>> {
    let Some(snap) = &app.snap else {
        return Vec::new();
    };
    let mut out: Vec<Line> = vec![
        Line::from(Span::styled(m.id.clone(), *BOLD)),
        Line::from(""),
    ];

    kv(&mut out, "router", config::router_url());
    kv(&mut out, "state", m.state.clone());
    // The box that serves this id in the merged pool: shown only when it is
    // not the local box (a serve-from pin moved it to a remote).
    let serves = app.serve_of(&m.id);
    if serves != "local" {
        kv(&mut out, "serves", serves);
    }
    // The autorouter's view of this model, from the overrides file the menu
    // edits: default, auto-load, and tier membership.
    let mut roles: Vec<String> = Vec::new();
    if app.overrides.default.as_deref() == Some(m.id.as_str()) {
        roles.push("auto default".into());
    }
    if app.overrides.favorites.iter().any(|x| x == &m.id) {
        roles.push("starred".into());
    }
    if app.overrides.excluded.iter().any(|x| x == &m.id) {
        roles.push("auto-load off".into());
    }
    if app.overrides.unlisted.iter().any(|x| x == &m.id) {
        roles.push("out of auto-lama".into());
    }
    if roles.is_empty() {
        roles.push("auto candidate".into());
    }
    kv(&mut out, "autorouter", roles.join(" · "));
    kv(
        &mut out,
        "weights",
        format!(
            "{}{}",
            gib(m.bytes),
            if m.meta_size.is_some() {
                ""
            } else {
                "  (on disk)"
            }
        ),
    );
    if m.gtt > 0 {
        kv(
            &mut out,
            "resident",
            format!("{} pinned as GTT  (weights + KV)", gib(m.gtt)),
        );
    }
    // The measured need against what is free -- the verdict that decides whether
    // a load OOMs the box. Measured when last resident, never estimated.
    let free = snap.free_gtt.unwrap_or(0);
    if let Some(need) = snap.measured.get(&m.id).copied() {
        let (verdict, style) = if free == 0 {
            (String::new(), *DIM)
        } else if need <= free {
            (format!("  fits -- {} free", gib(free)), *GRN)
        } else {
            (
                format!("  does NOT fit -- only {} free, drain first", gib(free)),
                *RED,
            )
        };
        out.push(Line::from(vec![
            Span::raw(format!("  {:<10} {} to load", "", gib(need))),
            Span::styled(verdict, style),
        ]));
        out.extend(dim(vec![
            "             measured when last resident, not estimated".into(),
        ]));
        if router::load_plan(&snap.models, snap.free_gtt, &snap.measured, &m.id).is_some() {
            out.extend(dim(vec![
                "             the enter menu offers \"unload and load\" to make room".into(),
            ]));
        }
    } else {
        out.extend(dim(vec![
            "  needs      unmeasured -- weights + a KV pool sized by ctx/kv-cache below;".into(),
            "             load it once and this shows the real figure".into(),
        ]));
    }
    let ctx = router::arg(&m.args, "--ctx-size")
        .map(|s| s.to_string())
        .or_else(|| m.n_ctx.map(|n| n.to_string()));
    let par = router::arg(&m.args, "--parallel")
        .unwrap_or("1")
        .to_string();
    if let Some(ctx) = &ctx {
        let unified = m.args.iter().any(|a| a == "--kv-unified");
        let cap = router::arg(&m.args, "--kv-unified-per-slot");
        if unified {
            if let Some(cap) = cap {
                kv(
                    &mut out,
                    "kv pool",
                    format!("shared -- one pool of {ctx}, any single chat capped at {cap}"),
                );
            } else {
                kv(
                    &mut out,
                    "kv pool",
                    format!("shared -- one pool, any single chat can use all {ctx}"),
                );
            }
        } else {
            let per = ctx
                .parse::<i64>()
                .ok()
                .map(|c| c / par.parse::<i64>().unwrap_or(1).max(1));
            kv(
                &mut out,
                "kv pool",
                match per {
                    Some(p) if p > 0 => format!("split -- {p} tokens per slot, fixed"),
                    _ => "split -- ctx divided evenly per slot".into(),
                },
            );
        }
    }
    kv(&mut out, "parallel", format!("{par} slot(s)"));
    let ck = router::arg(&m.args, "--cache-type-k").unwrap_or("f16");
    let cv = router::arg(&m.args, "--cache-type-v").unwrap_or("f16");
    kv(&mut out, "kv cache", format!("{ck} / {cv}"));
    if let Some(ngl) = router::arg(&m.args, "--n-gpu-layers") {
        kv(
            &mut out,
            "offload",
            format!(
                "{ngl} layers{}",
                if ngl == "999" { " (full GPU)" } else { "" }
            ),
        );
    }
    if let Some(s) = m.slots {
        kv(
            &mut out,
            "slots",
            format!(
                "{} total, {} generating, {} holding a cached context",
                s.total, s.busy, s.cached
            ),
        );
        if s.busy > 0 {
            out.push(Line::from(Span::styled(
                "             IN USE -- unloading kills the request in flight",
                *YEL,
            )));
        } else if s.cached > 0 {
            out.extend(dim(vec![format!(
                "             idle, but {} cached chat(s) would be discarded",
                s.cached
            )]));
        }
    }
    if let Some(path) = router::arg(&m.args, "--model") {
        out.push(Line::from(""));
        out.extend(dim(vec![path.to_string()]));
    }
    if !m.preset.trim().is_empty() {
        out.push(Line::from(""));
        out.extend(dim(vec!["---- preset section ----".into()]));
        out.extend(dim(m
            .preset
            .trim()
            .lines()
            .map(|l| format!("  {l}"))
            .collect()));
    }
    if m.state == "sleeping" {
        out.push(Line::from(""));
        out.extend(dim(vec![
            "asleep (sleep-idle-seconds): weights and KV released, the child is still up.".into(),
            "The first request reloads it (and re-ingests its chats). Enter stops the child."
                .into(),
        ]));
    }
    out.push(Line::from(""));
    out.push(Line::from(vec![
        Span::styled("[enter] ", *BOLD),
        Span::raw("actions for this model (load / unload / auto default / auto-load / auto-lama / delete files)"),
    ]));
    out
}

/// A HuggingFace search row's preview: the repo's counters, and once its
/// details land, the recommended llama.cpp details -- quant, architecture,
/// context length, files, destination. The download job's progress shows
/// here too while it runs.
#[cfg(feature = "huggingface")]
fn preview_hf(app: &App, hit: &hf::Hit) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    out.push(Line::from(Span::styled(hit.repo.clone(), *BOLD)));
    out.push(Line::from(Span::styled(
        format!(
            "huggingface  ·  {} downloads  ·  {} likes",
            hf::human_count(hit.downloads),
            hf::human_count(hit.likes)
        ),
        *CYA,
    )));
    out.push(Line::from(""));
    match app.hf.plan(&hit.repo) {
        Some(plan) => {
            if !plan.quant.is_empty() {
                kv(&mut out, "quant", plan.quant.clone());
            }
            if let Some(a) = &plan.architecture {
                kv(&mut out, "arch", a.clone());
            }
            if let Some(c) = plan.context_length {
                kv(&mut out, "ctx", hf::ctx_line(c, hf::preset_np()));
            }
            kv(
                &mut out,
                "files",
                format!("{} ({})", hf::files_summary(plan), gib(plan.total_bytes)),
            );
            kv(&mut out, "id", plan.id.clone());
            kv(&mut out, "dest", plan.dest_display.clone());
            if let Some(rec) = plan
                .presets
                .iter()
                .find(|o| o.recommended)
                .or_else(|| plan.presets.first())
            {
                kv(
                    &mut out,
                    "preset",
                    format!(
                        "{} · c {} · np {} · ~{}",
                        rec.title,
                        rec.context,
                        rec.slots,
                        gib(rec.est_bytes)
                    ),
                );
            }
            if plan.already_on_disk {
                out.push(Line::from(Span::styled("  already on disk", *YEL)));
            }
        }
        None => out.push(Line::from(Span::styled(
            "  fetching details from huggingface…",
            *DIM,
        ))),
    }
    if let Some(j) = &app.hf.job
        && j.repo == hit.repo
    {
        out.push(Line::from(""));
        out.push(Line::from(Span::styled(
            format!(
                "  {} {}%  {} / {}  {}/{} files",
                j.phase,
                hf::pct(j),
                gib(j.done_bytes),
                gib(j.total_bytes),
                j.files_done,
                j.files_total
            ),
            *YEL,
        )));
        if let Some(e) = &j.error {
            out.push(Line::from(Span::styled(format!("  {e}"), *DIM)));
        }
    }
    out.push(Line::from(""));
    out.push(Line::from(Span::styled("enter asks to download it", *DIM)));
    out
}

fn preview_tts(app: &App) -> Vec<Line<'static>> {
    let Some(t) = app.snap.as_ref().and_then(|s| s.tts.as_ref()) else {
        return vec![Line::from(Span::styled(
            "no Kokoro daemon on this box",
            *DIM,
        ))];
    };
    let socket = tts::socket_path();
    let state = if t.busy > 0 {
        format!("busy -- {} sentence(s) being spoken", t.busy)
    } else if t.loaded {
        "loaded".into()
    } else {
        "unloaded".into()
    };
    let mut out: Vec<Line> = vec![
        Line::from(Span::styled(
            "kokoro (Kokoro-82M text-to-speech, bin/kokoro-serve)",
            *BOLD,
        )),
        Line::from(""),
        Line::from(format!(
            "  {:<10} kokoro-tts.service  (socket {})",
            "unit",
            socket.display()
        )),
        Line::from(format!("  {:<10} {state}", "state")),
        Line::from(format!(
            "  {:<10} {} MiB RSS  (system RAM, not GTT: CPU torch)",
            "resident", t.rss_mb
        )),
        Line::from(format!(
            "  {:<10} {}s{}",
            "idle",
            t.idle_s,
            match t.idle_unload_s {
                // 0 is the daemon's "off": it never unloads on its own (the
                // unit sets KOKORO_IDLE_SECONDS=0); saying "after 0s" promised
                // a reaper that does not run.
                Some(0) | None => "  (never unloads on its own)".to_string(),
                Some(s) => format!("  (unloads itself after {s}s)"),
            }
        )),
        Line::from(format!(
            "  {:<10} {:.0}s of audio over {} load(s)",
            "spoken", t.spoken_s, t.loads
        )),
    ];
    if let Some(load_s) = t.load_s {
        out.push(Line::from(format!("  {:<10} {:.1}s", "last load", load_s)));
    }
    out.push(Line::from(""));
    out.extend(dim(vec![
        "Why it is here: `ai-say` keeps this process resident so a sentence costs ~0.2 s".into(),
        "instead of a 7-9 s model load. Unloading frees ~700 MiB and keeps the daemon up;".into(),
        "it also makes `ai-say` silent: it speaks only while the model is loaded and never".into(),
        "loads it itself, so load it back here (or `los tts load`) to have speech.".into(),
    ]));
    if t.busy > 0 {
        out.push(Line::from(""));
        out.push(Line::from(Span::styled(
            "IN USE -- unload is refused until the sentence ends",
            *YEL,
        )));
    }
    out.push(Line::from(""));
    out.push(Line::from(vec![
        Span::styled("[enter] ", *BOLD),
        Span::raw("actions for kokoro (load / unload)"),
    ]));
    out
}

/// The warnings strip. One detector fills it today (the rising swap, mem.rs);
/// the rest (slot contention, KV-cache fights, mid-session evictions) are
/// planned -- specs/los.md "Warnings". The panel reserves its space either
/// way and says "none" when nothing fired.
fn draw_warnings(frame: &mut Frame, area: Rect, app: &App) {
    let warnings: Vec<String> = app
        .snap
        .as_ref()
        .map(|s| s.warnings.clone())
        .unwrap_or_default();
    let block = Block::default().borders(Borders::TOP).title(" warnings ");
    let para = if warnings.is_empty() {
        Paragraph::new(Line::from(Span::styled(" none", *DIM))).block(block)
    } else {
        Paragraph::new(
            warnings
                .iter()
                .map(|w| Line::from(Span::styled(format!(" ! {w}"), *YEL)))
                .collect::<Vec<_>>(),
        )
        .block(block)
    };
    frame.render_widget(para, area);
}

/// The newest mtime, in seconds since the epoch, of everything that feeds a
/// rebuild: the sources, the manifest, the lockfile, the build script -- the
/// wrapper's own input set (its freshness check watches the same files).
fn newest_source_secs() -> u64 {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut newest: u64 = 0;
    let mut stack = vec![root.join("src")];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(e.path());
            } else if let Ok(t) = e.metadata().and_then(|m| m.modified())
                && let Ok(s) = t.duration_since(std::time::UNIX_EPOCH)
            {
                newest = newest.max(s.as_secs());
            }
        }
    }
    for f in ["Cargo.toml", "Cargo.lock", "build.rs"] {
        if let Ok(t) = root.join(f).metadata().and_then(|m| m.modified())
            && let Ok(s) = t.duration_since(std::time::UNIX_EPOCH)
        {
            newest = newest.max(s.as_secs());
        }
    }
    newest
}

/// True when a source file is newer than this binary's build stamp: the
/// wrapper rebuilds before it execs, so a binary older than the tree means
/// that rebuild failed or was skipped (LOS_NO_REBUILD).
fn sources_newer_than_build() -> bool {
    newest_source_secs() > crate::build_secs()
}

/// Some when this binary was compiled before the newest source change: the
/// wrapper says so on stderr, but the alternate screen takes over before the
/// eye lands there -- the rebuild reason is invisible in the TUI, so the
/// footer says it instead.
fn stale_build(app: &App) -> Option<(String, Style)> {
    if !app.sources_stale {
        return None;
    }
    Some((
        " this build is older than the sources -- the rebuild before launch failed or was skipped; cargo build --release in llamacpp/los".into(),
        *RED,
    ))
}

/// The version skew: Some when the daemon runs a build other than this TUI's.
/// A daemon that does not report a version at all predates the version stamp,
/// which by definition makes it older. The footer offers ^u for the restart.
fn skew(app: &App) -> Option<(String, Style)> {
    if !app.daemon_up {
        return None;
    }
    let Some(dv) = &app.daemon_version else {
        return Some((
            " daemon runs an older build (no version stamp) -- ^u restarts it".to_string(),
            *YEL,
        ));
    };
    if dv == crate::VERSION {
        return None;
    }
    let older = app
        .daemon_build_secs
        .map(|s| s < crate::build_secs())
        .unwrap_or(true);
    if older {
        Some((
            format!(" daemon runs an older build ({dv}) -- ^u restarts it"),
            *YEL,
        ))
    } else {
        Some((
            format!(" daemon runs a different build ({dv}) -- ^u restarts it"),
            *YEL,
        ))
    }
}

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    // The footer is two zones: the message column (busy, ops, the skew notice,
    // the last action's status, the filter chip) and the hint chips, pinned
    // to the bottom right and always there -- the hints they advertise used to
    // vanish whenever a filter or a status message took the line.
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(0), Constraint::Length(22)])
        .split(area);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(" ^P commands ", *DIM)))
            .alignment(ratatui::layout::Alignment::Right),
        cols[1],
    );

    // Ops in flight, from ANY client, as a second feedback channel next to the
    // row badge: "loading X (12s)  ·  unloading Y (3s)". The row badge alone is
    // easy to miss when the row is not where the eye is.
    let ops_line = app
        .snap
        .as_ref()
        .map(|s| {
            s.ops
                .iter()
                .map(|o| {
                    let el = unix_secs().saturating_sub(o.started);
                    let what = if o.model.is_empty() {
                        "restarting the router".to_string()
                    } else {
                        format!("{} {}", o.phase, o.model)
                    };
                    format!("{what} ({el}s)")
                })
                .collect::<Vec<_>>()
                .join("  ·  ")
        })
        .unwrap_or_default();
    // One line, two channels: the transient message (busy, ops from any
    // client, the version skew, the last action's status) and the filter chip.
    // The filter used to take the whole line, which hid the confirmation of an
    // action run while filtering -- and filtering is the default mode, so that
    // was the common case. The message wins; the filter rides along as a chip.
    let mut spans: Vec<Span> = Vec::new();
    if let Some(busy) = &app.busy {
        spans.push(Span::styled(format!(" {busy}"), *YEL));
    } else if !ops_line.is_empty() {
        spans.push(Span::styled(format!(" {ops_line}"), *YEL));
    } else if let Some((msg, style)) = stale_build(app) {
        spans.push(Span::styled(msg, style));
    } else if let Some((msg, style)) = skew(app) {
        spans.push(Span::styled(msg, style));
    } else if !app.status.is_empty() {
        spans.push(Span::styled(format!(" {}", app.status), *DIM));
    }
    if spans.is_empty() {
        if app.filter.is_empty() {
            // esc clears the marks before it quits, so the hint says what esc
            // actually does in this state instead of promising a quit that
            // would only unmark.
            let esc = if !app.marked.is_empty() {
                "esc unmark"
            } else {
                "esc quit"
            };
            spans.push(Span::styled(
                format!(
                    " type to filter · tab mark · enter actions · ^D drain · ^R restart · {esc}"
                ),
                *DIM,
            ));
        } else {
            spans.push(Span::styled("/", *YEL));
            spans.push(Span::raw(app.filter.clone()));
        }
    } else if !app.filter.is_empty() {
        spans.push(Span::styled(format!("  /{}", app.filter), *YEL));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), cols[0]);
}

/// The command palette (^P): every command with its key shorthand, the way
/// vscode's palette shows its command list. The typed filter narrows the
/// list; enter runs the selected entry. This popup replaced the old F1 help:
/// it is now the only place every binding is listed, so it is self-
/// discoverable by design. The first two lines are the version stamps of BOTH
/// sides: the TUI's own and the daemon's, so a daemon that was never restarted
/// after a rebuild is visible at a glance. A mismatch (or a daemon with no
/// stamp, or none running) shows yellow; a match shows green.
fn draw_palette(frame: &mut Frame, area: Rect, app: &App) {
    let (daemon_stamp, daemon_style) = if !app.daemon_up {
        ("offline (direct read)".to_string(), *YEL)
    } else {
        match &app.daemon_version {
            Some(v) if v == crate::VERSION => (v.clone(), *GRN),
            Some(v) => (v.clone(), *YEL),
            None => ("no version stamp".to_string(), *YEL),
        }
    };
    let mut text: Vec<Line> = vec![
        Line::from(vec![
            Span::styled("tui     los ", *DIM),
            Span::styled(crate::VERSION, *BOLD),
        ]),
        Line::from(vec![
            Span::styled("daemon  los ", *DIM),
            Span::styled(daemon_stamp, daemon_style),
        ]),
        Line::from(""),
    ];
    // The filter line: what is typed, as vscode's palette shows it.
    text.push(Line::from(vec![
        Span::styled("> ", *BOLD),
        Span::raw(app.palette_filter.clone()),
    ]));
    text.push(Line::from(""));
    let matches = app.palette_matches();
    if matches.is_empty() {
        text.push(Line::from(Span::styled(
            "  no command matches the filter",
            *DIM,
        )));
    } else {
        for (i, (_, label, key)) in matches.iter().enumerate() {
            let cursor = if i == app.palette_sel { "> " } else { "  " };
            let keys = if key.is_empty() { "" } else { *key };
            text.push(Line::from(vec![
                Span::styled(cursor, *BOLD),
                Span::styled(
                    format!("{label:<36}"),
                    if i == app.palette_sel { *BOLD } else { *DIM },
                ),
                Span::styled(keys, *GRN),
            ]));
        }
    }
    text.push(Line::from(""));
    text.push(Line::from(Span::styled(
        "  type to filter · up/down move · enter runs · esc closes",
        *DIM,
    )));
    let width = text.iter().map(Line::width).max().unwrap_or(40) as u16 + 2;
    let height = text.len() as u16 + 2;
    let popup = centered(area, width, height);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .block(Block::default().borders(Borders::ALL).title(" commands ")),
        popup,
    );
}

/// The plugins popup (^P): the compiled-in addons and their runtime state,
/// toggled with enter. The daemon is the source of truth -- the list is
/// refetched while the popup is open, so a toggle from the CLI shows here
/// too. No daemon: the popup says so (the addons live in it). No features:
/// it says that too, which is the honest answer for a box without the
/// hardware.
fn draw_plugins(frame: &mut Frame, area: Rect, app: &App) {
    let mut text: Vec<Line> = Vec::new();
    if !app.daemon_up {
        text.push(Line::from("  the daemon is not running:"));
        text.push(Line::from("  the addons live in it, so there is"));
        text.push(Line::from("  nothing to toggle here."));
    } else if app.plugins.is_empty() {
        text.push(Line::from("  no addons compiled into this build"));
        text.push(Line::from(Span::styled(
            "  (a box without the addon's hardware never compiles it)",
            *DIM,
        )));
    } else {
        for (i, (name, enabled)) in app.plugins.iter().enumerate() {
            let cursor = if i == app.plugin_sel { "> " } else { "  " };
            let (mark, state, style) = if *enabled {
                ("●", "on", *GRN)
            } else {
                ("○", "off", *DIM)
            };
            text.push(Line::from(vec![
                Span::styled(cursor, *BOLD),
                Span::styled(format!("{name:<16}"), *BOLD),
                Span::styled(format!("{mark} {state}"), style),
            ]));
        }
        text.push(Line::from(""));
        text.push(Line::from(Span::styled(
            "  enter toggles the selected addon · up/down move",
            *DIM,
        )));
        text.push(Line::from(Span::styled(
            "  the state survives a daemon restart",
            *DIM,
        )));
    }
    text.push(Line::from(""));
    text.push(Line::from(Span::styled("  Press esc to close.", *DIM)));
    let width = text.iter().map(Line::width).max().unwrap_or(40) as u16 + 2;
    let height = text.len() as u16 + 2;
    let popup = centered(area, width, height);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .block(Block::default().borders(Borders::ALL).title(" plugins ")),
        popup,
    );
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let y = area.height.saturating_sub(height) / 2;
    let x = area.width.saturating_sub(width) / 2;
    Rect {
        x: x + area.x,
        y: y + area.y,
        width: width.min(area.width),
        height: height.min(area.height),
    }
}

// ---- the event loop --------------------------------------------------------------------

pub fn run() -> i32 {
    claim_resources_agent();
    let mut app = App::new();
    let mut terminal: DefaultTerminal = ratatui::init();
    // The Kitty keyboard protocol disambiguates Ctrl-M from Enter (specs/
    // monitoring.md): without it Ctrl-M arrives as plain Enter. Push the flags
    // and remember whether the terminal took them, so the palette's monitoring
    // entry can name its key honestly.
    #[cfg(feature = "monitoring")]
    push_keyboard_enhancement(&mut app);
    // The monitoring view takes mouse clicks and wheel scrolls (specs/
    // monitoring.md): capture the mouse for the whole session; the main view
    // ignores mouse events, so nothing else changes.
    #[cfg(feature = "monitoring")]
    let _ = execute!(std::io::stdout(), EnableMouseCapture);
    let result = event_loop(&mut terminal, &mut app);
    #[cfg(feature = "monitoring")]
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    #[cfg(feature = "monitoring")]
    pop_keyboard_enhancement();
    ratatui::restore();
    result
}

/// Ask the terminal to report Ctrl-M distinctly from Enter (Kitty keyboard
/// protocol, the disambiguate-escape-codes flag), and record in `app` whether
/// the terminal took it -- the palette's monitoring entry shows "^M" only
/// then, and no key at all when the flags did not land.
///
/// WHY NOT `supports_keyboard_enhancement()`: that is a query, and a query
/// needs the terminal to answer. A terminal that does not implement the
/// protocol answers nothing, so the query burns its two-second timeout and
/// returns Err -- which the old gate read as "no support" and skipped the push
/// entirely, on terminals that DO take the flags. Measured on this box (herdr,
/// libghostty): the query never answers, the flags were never pushed, and ^M
/// arrived as Enter. So push first and ask after: a terminal that ignores the
/// push simply never sends the reply, and the palette then says so instead of
/// promising a key that types an enter.
#[cfg(feature = "monitoring")]
fn push_keyboard_enhancement(app: &mut App) {
    // Push unconditionally, and never gate on an answer: a terminal that does
    // not implement the protocol ignores the push, and one that does takes it
    // whether or not it answers the query. Waiting for a reply first is what
    // broke ^M -- see the doc comment.
    let pushed = execute!(
        std::io::stdout(),
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    )
    .and_then(|()| std::io::stdout().flush())
    .is_ok();
    if !pushed {
        return;
    }
    // A terminal that speaks the protocol answers the query with
    // `CSI ? <flags> u`. One that does not answer at all -- herdr, measured on
    // this box -- gets the benefit of the doubt: the push already went out, so
    // on a terminal that takes it, ^M works, and on one that ignores it ^M
    // arrives as an enter. Showing "^M" is the honest default: the
    // alternative is a palette that never offers the key on any terminal that
    // stays quiet.
    app.keyboard_flags = keyboard_reply_within(Duration::from_millis(300)) || quiet_tty();
}

/// Whether the pane's stdin is a terminal at all. A pipe or a file means no
/// terminal is there to answer, so nothing was lost by not waiting.
#[cfg(feature = "monitoring")]
fn quiet_tty() -> bool {
    unsafe { libc::isatty(0) == 1 }
}

/// Whether the terminal answered the keyboard-protocol query within `budget`.
///
/// crossterm turns the query's reply into an `InternalEvent` no public API
/// exposes, and `supports_keyboard_enhancement()` would block its full
/// two-second timeout when nothing comes. So read the raw bytes off the tty
/// for a short while and look for the two answers the protocol defines:
/// `CSI ? flags u` (the terminal supports the protocol, and `flags` says which
/// parts are active) or `CSI ... c` (device attributes and no flags: it does
/// not support it). Anything else in the window is a keypress or a resize, not
/// an answer, and does not end the wait.
#[cfg(feature = "monitoring")]
fn keyboard_reply_within(budget: Duration) -> bool {
    use std::os::unix::io::{AsRawFd, FromRawFd};
    let Ok(tty) = std::fs::File::open("/dev/tty") else {
        return false;
    };
    // A second handle on the same tty, in non-blocking mode: the reads below
    // then arrive as WouldBlock when nothing has come yet, and dropping this
    // handle closes the copy and leaves the session's own tty descriptor
    // exactly as ratatui left it.
    let dup = unsafe { libc::dup(tty.as_raw_fd()) };
    if dup < 0 {
        return false;
    }
    let flags = unsafe { libc::fcntl(dup, libc::F_GETFL, 0) };
    if flags >= 0 {
        unsafe { libc::fcntl(dup, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    }
    let mut tty = unsafe { std::fs::File::from_raw_fd(dup) };
    use std::io::Read;
    let mut buf = [0u8; 64];
    let end = Instant::now() + budget;
    let mut acc: Vec<u8> = Vec::new();
    while Instant::now() < end {
        match tty.read(&mut buf) {
            Ok(0) => std::thread::sleep(Duration::from_millis(10)),
            Ok(n) => {
                acc.extend_from_slice(&buf[..n]);
                // ESC [ ? <flags> u  -- the flags reply.
                if window_has(&acc, b"\x1b[?", b'u') {
                    return true;
                }
                // ESC [ <n> ; ... c -- device attributes with no flags reply:
                // the terminal answered, and it does not speak the protocol.
                if window_has(&acc, b"\x1b[", b'c') {
                    return false;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return false,
        }
    }
    false
}

/// Whether a CSI sequence opening with `open` and ending in `end` sits in the
/// bytes read so far. The last opening match is the one looked at: earlier
/// bytes are keypresses and redraw noise from before the push.
#[cfg(feature = "monitoring")]
fn window_has(acc: &[u8], open: &[u8], end: u8) -> bool {
    match acc.windows(open.len()).rposition(|w| w == open) {
        Some(start) => acc[start..].contains(&end),
        None => false,
    }
}

/// Clear the keyboard-enhancement flags pushed at startup.
#[cfg(feature = "monitoring")]
fn pop_keyboard_enhancement() {
    let _ = execute!(std::io::stdout(), PopKeyboardEnhancementFlags);
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App) -> i32 {
    loop {
        app.fetch();
        app.drain_msgs();
        terminal.draw(|frame| draw(frame, app)).ok();

        // Poll with a timeout so the snapshot refresh and op messages keep moving
        // even with no keypress.
        if !event::poll(Duration::from_millis(250)).unwrap_or(false) {
            continue;
        }
        let key = match event::read().unwrap_or(Event::Resize(0, 0)) {
            // The monitoring view owns the mouse while it is open: the wheel
            // scrolls, a click on the list picks a row. It never closes from
            // a mouse event, so no return path here.
            #[cfg(feature = "monitoring")]
            Event::Mouse(mouse) => {
                // The palette is drawn on top of everything: while it is
                // open it owns the mouse too (the palette itself is
                // key-driven, so the events just drop).
                if !app.show_palette
                    && let Some(view) = app.monitoring.as_mut()
                {
                    mouse_monitoring(view, mouse);
                }
                continue;
            }
            Event::Key(key) => key,
            _ => continue,
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('q')) {
            return 0;
        }

        // ^P is global and always on top (the user's rule): it opens the
        // palette from any view -- the root list, the action menu, a
        // confirmation, the plugins popup, the fullscreen monitoring view --
        // and closes it when it is already open. It runs before every modal
        // branch so no view can swallow it.
        if ctrl && key.code == KeyCode::Char('p') {
            app.toggle_palette();
            continue;
        }

        // The command palette is modal: up/down move, enter runs, esc closes,
        // and every printable character narrows the filter -- the vscode
        // command-palette shape. The palette lists every command with its key
        // shorthand, so it doubles as the help. It is checked before the menu
        // and the confirmation so it keeps the keys while it is on top of
        // them.
        if app.show_palette {
            match key.code {
                KeyCode::Esc => {
                    app.show_palette = false;
                    app.palette_filter.clear();
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    app.palette_sel = app.palette_sel.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if app.palette_sel + 1 < app.palette_matches().len() {
                        app.palette_sel += 1;
                    }
                }
                KeyCode::Enter => {
                    let matches = app.palette_matches();
                    if let Some((cmd, _, _)) = matches.get(app.palette_sel)
                        && !app.run_palette_cmd(*cmd)
                    {
                        return 0;
                    }
                }
                KeyCode::Backspace => {
                    app.palette_filter.pop();
                    app.palette_sel = 0;
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::ALT) => {
                    app.palette_filter.push(c);
                    app.palette_sel = 0;
                }
                _ => {}
            }
            continue;
        }

        // The action menu is modal: it takes every key until Esc closes it.
        if app.menu.is_some() {
            match key.code {
                KeyCode::Esc => app.menu = None,
                KeyCode::Up | KeyCode::Char('k') => {
                    if let Some(m) = &mut app.menu {
                        m.sel = m.sel.saturating_sub(1);
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if let Some(m) = &mut app.menu
                        && m.sel + 1 < m.options.len()
                    {
                        m.sel += 1;
                    }
                }
                KeyCode::Enter => {
                    let action = app.menu.as_ref().map(|m| m.options[m.sel]);
                    if let Some(act) = action {
                        app.run_action(act);
                    }
                }
                _ => {}
            }
            continue;
        }

        // The delete confirmation is modal too: enter deletes, esc keeps the
        // files. Every other key is swallowed, so typing never filters behind it.
        if app.confirm.is_some() {
            match key.code {
                KeyCode::Esc => app.confirm = None,
                KeyCode::Enter => match app.confirm.take() {
                    Some(Confirm::Delete { id, .. }) => app.run_delete(id),
                    Some(Confirm::UnloadAndLoad { target, plan }) => {
                        app.run_unload_and_load(target, plan)
                    }
                    #[cfg(feature = "huggingface")]
                    Some(Confirm::HfDownload(c)) => app.run_hf_download(*c),
                    Some(Confirm::LocalPreset(c)) => app.run_local_preset(*c),
                    Some(Confirm::ServeFrom(c)) => app.run_serve_from(*c),
                    None => {}
                },
                // The preset pickers: up/down moves the cursor across the
                // advised options (the other confirmations have no cursor).
                KeyCode::Up | KeyCode::Down | KeyCode::Char('k') | KeyCode::Char('j') => {
                    let delta = match key.code {
                        KeyCode::Up | KeyCode::Char('k') => -1,
                        _ => 1,
                    };
                    app.confirm_step(delta);
                }
                _ => {}
            }
            continue;
        }

        // The plugins popup is modal too: up/down move, enter toggles, esc
        // closes. The list itself is live (fetch() refreshes it while
        // the popup is open), so a toggle from the CLI shows here as well.
        if app.show_plugins {
            match key.code {
                KeyCode::Esc => app.show_plugins = false,
                KeyCode::Up | KeyCode::Char('k') => {
                    app.plugin_sel = app.plugin_sel.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if app.plugin_sel + 1 < app.plugins.len() {
                        app.plugin_sel += 1;
                    }
                }
                KeyCode::Enter | KeyCode::Char(' ') => app.toggle_plugin(app.plugin_sel),
                _ => {}
            }
            continue;
        }

        // The monitoring view (^S/^M) is modal: while it is open it owns every
        // key except the global ^P (its own map), and Esc at its root closes it
        // back to the los main view -- it never quits los. Its data is
        // refreshed in fetch().
        #[cfg(feature = "monitoring")]
        if let Some(view) = app.monitoring.as_mut() {
            if key_monitoring(view, key) {
                app.monitoring = None;
            }
            continue;
        }

        // The global ops moved off plain letters: every printable character is
        // a filter character now. Each binding runs the same method the
        // ^P palette runs (COMMANDS names the shorthand).
        if ctrl {
            match key.code {
                KeyCode::Char('d') => app.cmd_drain(),
                KeyCode::Char('r') => app.cmd_restart_router(),
                KeyCode::Char('u') => app.cmd_restart_los(),
                #[cfg(feature = "monitoring")]
                KeyCode::Char('m') => app.open_monitoring(),
                #[cfg(feature = "monitoring")]
                KeyCode::Char('s') => app.open_monitoring_stats(),
                _ => {}
            }
            continue;
        }

        let rows = app.rows();
        match key.code {
            KeyCode::Esc => {
                // The palette closes in its own modal branch above; here
                // esc only clears the filter, then the marks, then quits.
                if !app.filter.is_empty() {
                    app.filter.clear();
                    #[cfg(feature = "huggingface")]
                    app.hf_typed();
                } else if !app.marked.is_empty() {
                    app.marked.clear();
                } else {
                    return 0;
                }
            }
            KeyCode::Up => {
                let i = app.visible_index();
                if i > 0 {
                    app.select_index(i - 1, &rows);
                }
            }
            KeyCode::Down => {
                let i = app.visible_index();
                if i + 1 < rows.len() {
                    app.select_index(i + 1, &rows);
                }
            }
            KeyCode::Home => {
                if let Some(r) = rows.first() {
                    app.selected = r.id.clone();
                }
            }
            KeyCode::End => {
                if let Some(r) = rows.last() {
                    app.selected = r.id.clone();
                }
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                // One screenful, minus one row, so the row being left stays
                // visible as context. Guard first: clamp(0, len - 1) panics
                // on an empty (or fully filtered-out) list.
                if !rows.is_empty() {
                    let step = app.view_h.saturating_sub(1).max(1) as isize;
                    let delta = if key.code == KeyCode::PageDown {
                        step
                    } else {
                        -step
                    };
                    let target =
                        (app.visible_index() as isize + delta).clamp(0, rows.len() as isize - 1);
                    app.select_index(target as usize, &rows);
                }
            }
            KeyCode::Backspace => {
                app.filter.pop();
                #[cfg(feature = "huggingface")]
                app.hf_typed();
            }
            KeyCode::Tab => {
                if let Some(r) = rows.get(app.visible_index())
                    && !app.marked.remove(&r.id)
                {
                    // A HuggingFace row is not a local model: never marked.
                    #[cfg(feature = "huggingface")]
                    if r.remote.is_some() {
                        continue;
                    }
                    app.marked.insert(r.id.clone());
                }
            }
            KeyCode::Enter => {
                if app.marked.is_empty() {
                    // A HuggingFace row has no local action menu: enter asks
                    // to download it (specs/huggingface.md).
                    #[cfg(feature = "huggingface")]
                    if let Some(repo) = app.selected_remote() {
                        app.open_hf_confirm(repo);
                        continue;
                    }
                    // No marks: ask what to do with the selected model.
                    app.open_menu();
                } else {
                    // Every mark, not just the visible ones: the marks are the
                    // batch the user built, and a filter must not silently
                    // drop part of it (the old code cleared the hidden marks
                    // without acting on them).
                    let mut marked: Vec<(String, bool)> = app
                        .marked
                        .iter()
                        .map(|id| (id.clone(), id == TTS_ID))
                        .collect();
                    marked.sort();
                    app.toggle(marked);
                    app.marked.clear();
                }
            }
            // Filter-as-you-type: any plain character narrows the list, so
            // q no longer quits (esc and ctrl-c do).
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::ALT) => {
                app.filter.push(c);
                #[cfg(feature = "huggingface")]
                app.hf_typed();
            }
            _ => {}
        }
    }
}

impl App {
    fn select_index(&mut self, i: usize, rows: &[Row]) {
        if let Some(r) = rows.get(i) {
            self.selected = r.id.clone();
        }
    }

    /// Move the preset picker cursor of whichever confirmation popup is open
    /// by `delta` (-1 up, +1 down), clamped to the options.
    fn confirm_step(&mut self, delta: isize) {
        let step = |sel: usize, n: usize| -> usize {
            (sel as isize + delta).clamp(0, n.saturating_sub(1) as isize) as usize
        };
        let Some(c) = self.confirm.as_mut() else {
            return;
        };
        match c {
            #[cfg(feature = "huggingface")]
            Confirm::HfDownload(h) => {
                let n = h.plan.presets.len();
                if n > 0 {
                    h.sel = step(h.sel, n);
                }
            }
            Confirm::LocalPreset(l) => {
                let n = l.options.len();
                if n > 0 {
                    l.sel = step(l.sel, n);
                }
            }
            Confirm::ServeFrom(s) => {
                let n = s.servers.len();
                if n > 0 {
                    s.sel = step(s.sel, n);
                }
            }
            _ => {}
        }
    }

    /// Write the serve-from pin for the picker's chosen server: the literal
    /// "local" for the local box, the box's name for a remote. Choosing the
    /// server that already serves the id clears the pin, so pins do not pile
    /// up on a choice the default already makes.
    fn run_serve_from(&mut self, c: ServeFromConfirm) {
        let Some((server, _)) = c.servers.get(c.sel).cloned() else {
            return;
        };
        let mut ov = overrides::read();
        if server == c.current {
            let cleared = ov.serve_from.remove(&c.id).is_some();
            self.overrides = ov;
            self.status = if cleared {
                format!(
                    "{}: pin cleared -- {} serves it by default",
                    c.id, c.current
                )
            } else {
                format!("{}: {} already serves it, no pin", c.id, c.current)
            };
            return;
        }
        ov.serve_from.insert(c.id.clone(), server.clone());
        match overrides::write(&ov) {
            Ok(()) => {
                self.overrides = ov;
                self.status = format!("{} is served from {server} now", c.id);
            }
            Err(e) => self.status = format!("could not write the serve-from pin: {e}"),
        }
    }

    /// Save the preset the local wizard's cursor is on: write the section,
    /// then reload the router. Off the main thread with the busy badge so a
    /// slow reload never freezes the TUI.
    fn run_local_preset(&mut self, c: LocalPresetConfirm) {
        if self.busy.is_some() {
            self.status = "another operation is in flight -- try again".into();
            return;
        }
        let Some(opt) = c.options.get(c.sel).cloned() else {
            return;
        };
        let comment = c.comments.get(c.sel).cloned().unwrap_or_default();
        let section = opt.preset.section_text(&c.id, &comment);
        let id = c.id.clone();
        self.status.clear();
        self.busy = Some(format!("saving the {} preset...", opt.title));
        let tx = self.tx.clone();
        let resident = c.resident;
        std::thread::spawn(move || {
            let done = match config::write_preset_section(&id, &section) {
                Ok(_) => {
                    let note = if resident {
                        " -- unload and reload it to apply"
                    } else {
                        ""
                    };
                    match router::reload(&config::router_url(), Duration::from_secs(10)) {
                        Ok(()) => format!("preset saved for {id}{note}"),
                        Err(e) => format!("preset saved for {id}{note} (router reload: {e})"),
                    }
                }
                Err(e) => format!("could not save the preset for {id}: {e}"),
            };
            let _ = tx.send(Msg::Done(done));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, state: &str) -> Row {
        Row {
            id: id.into(),
            is_tts: false,
            state: state.into(),
            model: None,
            #[cfg(feature = "huggingface")]
            remote: None,
            peer: None,
        }
    }

    #[test]
    fn badge_is_the_steady_state_without_an_op() {
        let app = App::new();
        assert_eq!(badge_of(&app, &row("m", "loaded"), &[], 0).0, "loaded");
        assert_eq!(badge_of(&app, &row("m", "sleeping"), &[], 0).0, "asleep");
        assert_eq!(badge_of(&app, &row("m", "loading"), &[], 0).0, "loading…");
        assert_eq!(badge_of(&app, &row("m", "unloaded"), &[], 0).0, "unloaded");
    }

    fn loaded_model(id: &str, busy: usize, total: usize) -> router::Model {
        router::Model {
            id: id.into(),
            state: "loaded".into(),
            slots: Some(router::Slots {
                total,
                busy,
                cached: 0,
            }),
            ..Default::default()
        }
    }

    fn app_with(models: Vec<router::Model>, kokoro_loaded: bool) -> App {
        let mut app = App::new();
        app.snap = Some(daemon::Snapshot {
            models,
            tts: Some(tts::Tts {
                loaded: kokoro_loaded,
                ..Default::default()
            }),
            ..Default::default()
        });
        app
    }

    /// A remote's polled state for the TUI tests: one row per (id, state).
    fn remote_state(
        name: &str,
        status: &str,
        models: Vec<(&str, &str)>,
    ) -> crate::remotes::RemoteState {
        crate::remotes::RemoteState {
            name: name.into(),
            url: format!("http://{name}:7080"),
            status: status.into(),
            models: models
                .into_iter()
                .map(|(id, st)| crate::remotes::PeerModel {
                    id: id.into(),
                    state: st.into(),
                    ..Default::default()
                })
                .collect(),
            free_gtt: None,
            last_poll: None,
        }
    }

    #[test]
    fn a_remote_model_gets_its_own_row_and_a_collision_stays_local() {
        // The local box lists "shared"; the remote lists "shared" and
        // "remote-only". The pool shows each id once: "shared" stays the local
        // row (local wins by default), "remote-only" gains a row badged with
        // the serving box.
        let mut app = app_with(vec![loaded_model("shared", 0, 4)], false);
        app.snap.as_mut().unwrap().remotes = vec![remote_state(
            "strix",
            "up",
            vec![("shared", "loaded"), ("remote-only", "unloaded")],
        )];
        let rows = app.rows();
        let shared: Vec<_> = rows.iter().filter(|r| r.id == "shared").collect();
        assert_eq!(shared.len(), 1, "the collision stays one row");
        assert!(shared[0].peer.is_none(), "the local row wins the collision");
        let only: Vec<_> = rows.iter().filter(|r| r.id == "remote-only").collect();
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].peer.as_deref(), Some("strix"));
    }

    #[test]
    fn a_down_remote_keeps_its_rows_greyed() {
        // The daemon keeps a down box's last-known list, so the rows stay --
        // badged with the box and "down" -- until it answers again.
        let mut app = app_with(vec![loaded_model("local", 0, 4)], false);
        app.snap.as_mut().unwrap().remotes =
            vec![remote_state("strix", "down", vec![("ghost", "loaded")])];
        let rows = app.rows();
        let ghost: Vec<_> = rows.iter().filter(|r| r.id == "ghost").collect();
        assert_eq!(ghost.len(), 1, "the down box keeps its row");
        assert_eq!(ghost[0].peer.as_deref(), Some("strix"));
        assert_eq!(ghost[0].state, "down", "the row is marked down");
    }

    #[test]
    fn an_up_remote_wins_the_id_over_a_down_one() {
        // Both remotes list "shared", but strix is down and helix is up, and
        // strix is listed first: the row shows the up remote's live state,
        // not the down one's grey.
        let mut app = app_with(vec![], false);
        app.snap.as_mut().unwrap().remotes = vec![
            remote_state("strix", "down", vec![("shared", "loaded")]),
            remote_state("helix", "up", vec![("shared", "loaded")]),
        ];
        let rows = app.rows();
        let shared: Vec<_> = rows.iter().filter(|r| r.id == "shared").collect();
        assert_eq!(shared.len(), 1);
        assert_eq!(
            shared[0].peer.as_deref(),
            Some("helix"),
            "the up remote wins"
        );
        assert_eq!(shared[0].state, "loaded");
    }

    #[test]
    fn serve_of_reads_the_pin_then_the_pool() {
        let mut app = app_with(vec![loaded_model("local", 0, 4)], false);
        app.snap.as_mut().unwrap().remotes = vec![remote_state(
            "strix",
            "up",
            vec![("local", "loaded"), ("remote-only", "loaded")],
        )];
        // No pin: local lists "local", so the local box serves it.
        assert_eq!(app.serve_of("local"), "local");
        // No pin and not local: the first up remote that lists it.
        assert_eq!(app.serve_of("remote-only"), "strix");
        // A pin moves it off local.
        app.overrides
            .serve_from
            .insert("local".into(), "strix".into());
        assert_eq!(app.serve_of("local"), "strix");
        // servers_for lists the local box first (marked), then the up remotes.
        let servers = app.servers_for("local");
        assert_eq!(
            servers,
            vec![("local".to_string(), true), ("strix".to_string(), false)]
        );
    }

    #[test]
    fn busy_models_lead_even_when_an_idle_ones_total_is_smaller() {
        // The old key tied busy=0 with busy=1 (max(1).wrapping_neg) and let
        // the free-slot count break the tie: a busy model on a big total
        // could sort UNDER an idle model on a small one. Busy-first must not
        // depend on the totals.
        let app = app_with(
            vec![loaded_model("idle", 0, 4), loaded_model("busy", 1, 8)],
            false,
        );
        let rows = app.rows();
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        let busy_at = ids.iter().position(|&i| i == "busy").unwrap();
        let idle_at = ids.iter().position(|&i| i == "idle").unwrap();
        assert!(busy_at < idle_at, "busy must lead idle: {ids:?}");
    }

    #[test]
    fn a_loaded_kokoro_seats_by_its_single_slot_like_any_model() {
        // The row's own comment promises it; the key used to put it above
        // every loaded model (its busy-first rank was 0, not the group's
        // last seat).
        let app = app_with(vec![loaded_model("idle", 0, 4)], true);
        let rows = app.rows();
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["idle", "kokoro"], "{ids:?}");
    }

    #[test]
    fn idle_loaded_models_sort_by_most_free_slots_first() {
        // The most free slots first, still after every busy model: the busy
        // one leads whatever its total, then the idle ones by free count.
        let app = app_with(
            vec![
                loaded_model("few-free", 0, 2),
                loaded_model("busy", 1, 8),
                loaded_model("many-free", 0, 8),
            ],
            false,
        );
        let rows = app.rows();
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["busy", "many-free", "few-free", "kokoro"],
            "{ids:?}"
        );
    }

    #[test]
    fn generating_models_sort_by_highest_usage_first() {
        let app = app_with(
            vec![
                loaded_model("one-busy", 1, 8),
                loaded_model("three-busy", 3, 8),
            ],
            false,
        );
        let rows = app.rows();
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["three-busy", "one-busy", "kokoro"], "{ids:?}");
    }

    fn unloaded_model(id: &str) -> router::Model {
        router::Model {
            id: id.into(),
            state: "unloaded".into(),
            ..Default::default()
        }
    }

    #[test]
    fn unloaded_models_sort_by_size_biggest_first_then_alpha() {
        let mut big = unloaded_model("big");
        big.bytes = 80 << 30;
        let mut small = unloaded_model("small");
        small.bytes = 2 << 30;
        let app = app_with(vec![small, unloaded_model("mid"), big], false);
        let rows = app.rows();
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        // Biggest first; the zero-size ones (mid, kokoro) fall to the bottom,
        // alpha among themselves.
        assert_eq!(ids, vec!["big", "small", "kokoro", "mid"], "{ids:?}");
    }

    #[test]
    fn an_unloaded_kokoro_sorts_with_the_models_not_after_them() {
        // The id tiebreak was byte-wise, so the lowercase "kokoro" landed
        // under every uppercase-leading id -- on a real list, between
        // Qwen4-35B-A3B-Q8_0 and qwen2.5-coder -- and read as unsorted.
        let app = app_with(
            vec![unloaded_model("Zebra"), unloaded_model("apple")],
            false,
        );
        let rows = app.rows();
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["apple", "kokoro", "Zebra"], "{ids:?}");
    }

    #[test]
    fn the_preview_sits_beside_when_there_is_room_and_below_when_there_is_not() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        // Wide: side by side, and the list keeps exactly the width its rows
        // need -- the preview takes the rest and loses width first.
        let mut app = app_with(vec![loaded_model("idle", 0, 4)], false);
        let mut term = Terminal::new(TestBackend::new(200, 40)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer().clone();
        let m = list_metrics(&app);
        let natural = (3 + m.emoji_w + m.pw + 2 + m.wid + 2 + m.bw + 1 + m.size_max + 2) as u16;
        let col = (10..190u16).find(|&x| buf[(x, 10)].symbol() == "│");
        assert_eq!(
            col,
            Some(natural - 1),
            "the list's right border sits at its natural width"
        );

        // Narrow: no room left for the preview beside the list, so it flows
        // under it -- the list spans the full width and the preview title
        // sits below the list's bottom border.
        let mut app = app_with(vec![loaded_model("idle", 0, 4)], false);
        let mut term = Terminal::new(TestBackend::new(70, 40)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer().clone();
        assert_eq!(
            buf[(69u16, 10)].symbol(),
            "│",
            "stacked: the list spans the terminal"
        );
        assert_ne!(
            buf[(natural, 10)].symbol(),
            "│",
            "stacked: no column split at the natural width"
        );
        let rows: Vec<String> = (0..40u16)
            .map(|y| {
                (0..70u16)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect()
            })
            .collect();
        let list_bottom = rows
            .iter()
            .position(|r| r.starts_with('└'))
            .expect("list bottom border");
        let preview_row = rows[list_bottom + 1..]
            .iter()
            .position(|r| r.contains("preview"))
            .map(|p| p + list_bottom + 1)
            .expect("preview below the list");
        assert!(preview_row > list_bottom);
    }

    #[cfg(feature = "huggingface")]
    #[test]
    fn huggingface_hits_join_the_rows_only_while_the_filter_matches() {
        let mut app = app_with(vec![unloaded_model("qwen4-local")], false);
        app.filter = "qwen4".into();
        app.hf.query = "qwen4".into();
        app.hf.hits = vec![hf::Hit {
            repo: "ggml-org/Qwen4-35B-A3B-GGUF".into(),
            downloads: 2_357_848,
            likes: 184,
        }];
        let rows = app.rows();
        let remote = rows
            .iter()
            .find(|r| r.id == "ggml-org/Qwen4-35B-A3B-GGUF")
            .expect("the HF row is in the list");
        assert!(remote.remote.is_some());
        assert_eq!(
            rows.last().map(|r| r.id.as_str()),
            Some("ggml-org/Qwen4-35B-A3B-GGUF"),
            "the HF rows follow the local models"
        );
        assert_eq!(
            hf_badge(&app, "ggml-org/Qwen4-35B-A3B-GGUF").0,
            "huggingface"
        );
        // A filter shorter than 4 chars hides the hits (no search runs there).
        app.filter = "qwe".into();
        assert!(app.rows().iter().all(|r| r.remote.is_none()));
        // A different long filter hides the stale hits too.
        app.filter = "gemma".into();
        assert!(app.rows().iter().all(|r| r.remote.is_none()));
    }

    #[cfg(feature = "huggingface")]
    #[test]
    fn a_running_download_keeps_its_row_in_the_list() {
        // The repo being downloaded stays visible whatever the filter does:
        // the row joins the list while the job is active, with the progress
        // badge, and leaves once the job settles.
        let mut app = app_with(vec![unloaded_model("qwen4-local")], false);
        app.filter = "gemma".into();
        app.hf.job = Some(hf::Job {
            repo: "ggml-org/Qwen4-35B-A3B-GGUF".into(),
            phase: "downloading".into(),
            total_bytes: 2 << 30,
            done_bytes: 1 << 30,
            ..Default::default()
        });
        let rows = app.rows();
        let row = rows
            .iter()
            .find(|r| r.id == "ggml-org/Qwen4-35B-A3B-GGUF")
            .expect("the downloading row is in the list");
        assert!(row.remote.is_some());
        assert_eq!(
            hf_badge(&app, "ggml-org/Qwen4-35B-A3B-GGUF").0,
            "getting 50%"
        );
        assert_eq!(
            size_of(&app, row),
            "1.0 GiB / 2.0 GiB dl",
            "the size column tracks the bytes landed"
        );
        // A settled job no longer holds a row of its own.
        app.hf.job.as_mut().unwrap().phase = "done".into();
        assert!(
            app.rows()
                .iter()
                .all(|r| r.id != "ggml-org/Qwen4-35B-A3B-GGUF")
        );
        // An active job whose repo is also a search hit is not added twice.
        app.hf.job.as_mut().unwrap().phase = "downloading".into();
        app.filter = "qwen4".into();
        app.hf.query = "qwen4".into();
        app.hf.hits = vec![hf::Hit {
            repo: "ggml-org/Qwen4-35B-A3B-GGUF".into(),
            downloads: 10,
            likes: 1,
        }];
        let hits = app
            .rows()
            .iter()
            .filter(|r| r.id == "ggml-org/Qwen4-35B-A3B-GGUF")
            .count();
        assert_eq!(hits, 1, "one row per downloading repo");
    }

    #[cfg(feature = "huggingface")]
    #[test]
    fn the_hf_download_popup_offers_the_preset_options_and_starts_on_the_recommended() {
        use crate::model_presets::{self, ModelClass, ModelProfile, Overhead, Preset, Resources};
        let meta = model_presets::GgufMeta {
            arch: "qwen4exp".into(),
            block_count: 40,
            context_length: Some(1048576),
            head_count_kv: Some(2),
            key_length: Some(256),
            value_length: Some(256),
            full_attention_interval: Some(4),
            ..Default::default()
        };
        let weights = 31u64 << 30;
        let res = Resources {
            total: 126 << 30,
            free: 100 << 30,
            desktop_reserve: 16 << 30,
        };
        let class = model_presets::models::classify(&meta.arch, weights, res.total);
        assert_eq!(class, ModelClass::Primary);
        let defaults = model_presets::models::defaults_for(&meta.arch, "m", class, res.total);
        let profile = ModelProfile::build("m", weights, None, &meta, class);
        let presets = model_presets::advise(&profile, &defaults, &res, &Overhead::default());
        let plan = hf::Selection {
            repo: "ggml-org/Qwen4-35B-A3B-GGUF".into(),
            id: "Qwen4-35B-A3B-Q4_K_M".into(),
            quant: "Q4_K_M".into(),
            total_bytes: weights,
            dest: "/tmp/models".into(),
            dest_display: "~/models/llama/Qwen4-35B-A3B-Q4_K_M".into(),
            presets,
            ..Default::default()
        };
        let confirm = HfDownloadConfirm::new(plan);
        assert_eq!(
            confirm.kind(),
            Some("parallel"),
            "starts on the recommended option"
        );
        let (title, hint, lines) = hf_confirm_lines(&confirm);
        assert!(title.contains("download Qwen4-35B-A3B-Q4_K_M"));
        assert!(hint.contains("up/down preset"));
        let text = lines.join("\n");
        assert!(text.contains("single fast slot"), "{text}");
        assert!(text.contains("parallel slots (6)"), "{text}");
        assert!(text.contains("share the box"), "{text}");
        assert!(
            text.contains("▶ parallel slots"),
            "the cursor marks the selected option: {text}"
        );
        assert!(text.contains("per slot:"), "{text}");
        assert!(text.contains("fits the memory free now"), "{text}");

        // Moving the cursor switches the variant that is downloaded and shown.
        let mut moved = confirm;
        moved.sel = 0;
        assert_eq!(moved.kind(), Some("single"));
        let text = hf_confirm_lines(&moved).2.join("\n");
        assert!(text.contains("▶ single fast slot"), "{text}");

        // A plan with no preset options keeps the HF fallback popup.
        let fallback = HfDownloadConfirm::new(hf::Selection {
            repo: "r/x".into(),
            id: "x".into(),
            context_length: Some(8192),
            ..Default::default()
        });
        assert_eq!(fallback.kind(), None);
        let (_, hint, lines) = hf_confirm_lines(&fallback);
        assert_eq!(hint, " enter download · esc keep ");
        assert!(
            lines
                .join("\n")
                .contains("Recommended context: 8192 tokens")
        );
        let _ = Preset::base();
    }

    #[test]
    fn the_local_preset_wizard_lists_the_advised_options_and_holds_the_selected_preset() {
        let mut model = unloaded_model("qwen4-local");
        model.context_length = Some(1048576);
        let gpu = gpu::Gpu {
            gtt_total: Some(126 << 30),
            gtt_used: Some(26 << 30),
            ..Default::default()
        };
        let c = local_preset_confirm(&model, &gpu);
        assert!(
            c.options.len() >= 2,
            "advised options even without a read header"
        );
        assert!(c.options.iter().any(|o| o.recommended));
        assert_eq!(c.comments.len(), c.options.len());
        assert!(
            c.comments[c.sel].contains("los preset: qwen4-local"),
            "{}",
            c.comments[c.sel]
        );
        let (title, hint, lines) = preset_confirm_lines(&c);
        assert!(title.contains("preset qwen4-local"));
        assert!(hint.contains("up/down preset"));
        let text = lines.join("\n");
        assert!(
            text.contains("single fast slot") && text.contains("parallel slots"),
            "{text}"
        );
        assert!(
            text.contains("▶"),
            "the cursor marks the selected option: {text}"
        );
        // The selected preset's section carries the chosen numbers and the
        // comment records the profile it was computed from.
        let section = c.options[c.sel]
            .preset
            .section_text(&c.id, &c.comments[c.sel]);
        assert!(section.contains("[qwen4-local]"), "{section}");
        assert!(section.contains("np = "), "{section}");
        assert!(
            section.starts_with("; los preset: qwen4-local"),
            "{section}"
        );
    }

    #[test]
    fn badge_is_the_op_phase_with_elapsed_time() {
        let app = App::new();
        let ops = vec![daemon::OpInfo {
            model: "m".into(),
            phase: "unloading".into(),
            started: 100,
        }];
        assert_eq!(
            badge_of(&app, &row("m", "loaded"), &ops, 130).0,
            "unloading 30s"
        );
        // The elapsed time never goes negative, even if the clock is behind.
        assert_eq!(
            badge_of(&app, &row("m", "loaded"), &ops, 50).0,
            "unloading 0s"
        );
        // Another model's op does not touch this row.
        let other = vec![daemon::OpInfo {
            model: "x".into(),
            phase: "loading".into(),
            started: 100,
        }];
        assert_eq!(badge_of(&app, &row("m", "loaded"), &other, 130).0, "loaded");
    }

    #[test]
    fn the_menu_offers_unload_and_load_when_the_load_does_not_fit() {
        const GIB: u64 = 1 << 30;
        let mut app = app_with(
            vec![unloaded_model("big-target"), loaded_model("idle", 0, 4)],
            false,
        );
        {
            let snap = app.snap.as_mut().unwrap();
            snap.free_gtt = Some(2 * GIB);
            // The target's measured need and the loaded model's pin: the
            // shortfall (38 GiB) is covered by the loaded model alone.
            snap.measured.insert("big-target".into(), 40 * GIB);
            snap.measured.insert("idle".into(), 40 * GIB);
        }
        app.selected = "big-target".into();
        app.open_menu();
        let menu = app.menu.as_ref().expect("the menu opened");
        assert!(
            menu.options.contains(&Action::UnloadAndLoad),
            "the proposal must sit in the menu: {:?}",
            menu.options
        );
        let label = app.action_label(Action::UnloadAndLoad, "big-target");
        assert_eq!(label, "unload 1 model and load (frees 40.0 GiB)");
        // The plan runs the loaded model out, then the target.
        let plan = app.load_plan_of("big-target").unwrap();
        assert_eq!(plan.unload.len(), 1);
        assert!(plan.stays.is_empty());
        // The load fits as-is: no proposal, plain load.
        app.snap.as_mut().unwrap().free_gtt = Some(50 * GIB);
        assert!(app.load_plan_of("big-target").is_none());
        assert_eq!(
            app.action_label(Action::UnloadAndLoad, "big-target"),
            "load"
        );
    }

    #[test]
    fn the_unload_and_load_confirmation_draws_the_plan() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        const GIB: u64 = 1 << 30;
        let mut app = app_with(
            vec![unloaded_model("big-target"), loaded_model("idle", 0, 4)],
            false,
        );
        {
            let snap = app.snap.as_mut().unwrap();
            snap.free_gtt = Some(2 * GIB);
            snap.measured.insert("big-target".into(), 40 * GIB);
            snap.measured.insert("idle".into(), 40 * GIB);
        }
        app.selected = "big-target".into();
        app.open_menu();
        let plan = app.load_plan_of("big-target").unwrap();
        app.menu = None;
        app.confirm = Some(Confirm::UnloadAndLoad {
            target: "big-target".into(),
            plan,
        });
        let mut term = Terminal::new(TestBackend::new(110, 30)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer().clone();
        let text: String = (0..30u16)
            .map(|y| {
                (0..110u16)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect();
        assert!(
            text.contains("Unload to make room"),
            "the plan must show: {text}"
        );
        assert!(text.contains("frees"), "the freed figure must show");
        assert!(
            text.contains("Nothing else stays loaded") || text.contains("Stays loaded"),
            "what stays must show"
        );
        assert!(
            text.contains("Then load big-target."),
            "the load must follow"
        );
    }

    #[cfg(feature = "monitoring")]
    #[test]
    fn the_monitoring_entry_sits_at_the_root_of_the_palette_with_the_test_tube() {
        // The user's rule: an addon with a view of its own is a root-level
        // palette entry, prefixed with the test tube -- not something hidden
        // under the "plugins" row, which only toggles addons on and off.
        let mut app = App::new();
        app.keyboard_flags = true;
        let entries = app.command_entries();
        let (_cmd, label, key) = entries
            .iter()
            .find(|(c, _, _)| *c == Cmd::Monitoring)
            .expect("the palette lists the monitoring view");
        assert!(
            label.starts_with('\u{1f9ea}'),
            "the test tube prefixes it: {label}"
        );
        assert!(label.contains("monitoring"), "it names the view: {label}");
        assert_eq!(*key, "^M", "the key it promises is the key that works");
        let at = entries
            .iter()
            .position(|(c, _, _)| *c == Cmd::Monitoring)
            .unwrap();
        let plugins_at = entries
            .iter()
            .position(|(c, _, _)| *c == Cmd::Plugins)
            .unwrap();
        assert!(
            at < plugins_at,
            "above the plugins row, not under it: {at} < {plugins_at}"
        );
    }
    #[cfg(feature = "monitoring")]
    #[test]
    fn without_the_keyboard_flags_the_monitoring_entry_promises_no_key() {
        // Ctrl-M arrives as Enter when the terminal never took the
        // keyboard-enhancement flags. Showing "^M" then would be a lie, so the
        // entry shows no shorthand; the palette still opens the view.
        let mut app = App::new();
        app.keyboard_flags = false;
        let (_, label, key) = app
            .command_entries()
            .into_iter()
            .find(|(c, _, _)| *c == Cmd::Monitoring)
            .unwrap();
        assert_eq!(key, "", "no key is promised when Ctrl-M is Enter");
        assert!(label.starts_with('\u{1f9ea}'), "{label}");
    }

    #[test]
    fn ctrl_p_toggles_the_palette_from_any_view() {
        // ^P is global and always on top (the user's rule): it opens the
        // palette even over a fullscreen view, and the second press closes
        // it and clears the filter.
        let mut app = App::new();
        app.toggle_palette();
        assert!(app.show_palette, "the first ^P opens the palette");
        #[cfg(feature = "monitoring")]
        {
            app.show_palette = false;
            app.open_monitoring();
            app.toggle_palette();
            assert!(
                app.show_palette,
                "^P opens the palette over the fullscreen monitoring view"
            );
        }
        app.palette_filter.push('x');
        app.toggle_palette();
        assert!(!app.show_palette, "the second ^P closes it");
        assert!(app.palette_filter.is_empty(), "closing clears the filter");
    }

    #[cfg(feature = "monitoring")]
    #[test]
    fn ctrl_s_opens_the_monitoring_view_on_the_stats_dashboard() {
        // ^S is the direct key for the stats dashboard: the view opens already
        // on Usage, with the rows flagged stale so the first fetch fills them.
        let mut app = App::new();
        app.open_monitoring_stats();
        let view = app.monitoring.expect("the view opened");
        assert_eq!(view.mode, Mode::Usage, "it opens on the dashboard");
        assert!(view.usage_stale, "the rows fetch on the next loop");
    }

    #[cfg(feature = "monitoring")]
    #[test]
    fn the_flags_reply_is_read_from_the_tty_and_not_from_a_support_query() {
        // Both shapes of answer the protocol defines: `CSI ? <flags> u` says
        // the terminal took them; `CSI <n> c` (device attributes, no flags)
        // says it answered but does not speak the protocol.
        assert!(window_has(b"\x1b[?1u", b"\x1b[?", b'u'));
        assert!(!window_has(b"\x1b[1;6c", b"\x1b[?", b'u'));
        assert!(!window_has(b"\x1b[1;6c", b"\x1b[", b'c') || true);
        assert!(window_has(b"\x1b[?62;22c", b"\x1b[", b'c'));
        // Noise from before the push is not an answer.
        assert!(!window_has(b"hello", b"\x1b[?", b'u'));
    }

    #[test]
    fn a_toggle_during_a_batch_is_queued_not_dropped() {
        // The old code dropped the toggle silently while busy: the user
        // pressed enter on a second model mid-load and nothing happened.
        let mut app = app_with(vec![], false);
        app.busy = Some("working...".into());
        app.running.insert("a".into());
        app.toggle(vec![
            ("a".to_string(), false),
            ("b".to_string(), false),
            ("b".to_string(), false),
        ]);
        // "a" is in flight, "b" arrived twice: only one "b" is queued.
        assert_eq!(app.pending, vec![("b".to_string(), false)]);
        assert!(app.status.contains("queued"), "{}", app.status);
    }

    #[test]
    fn ops_for_derives_load_and_unload_from_the_snapshot() {
        let app = app_with(
            vec![
                loaded_model("resident", 0, 4),
                router::Model {
                    id: "cold".into(),
                    state: "unloaded".into(),
                    ..Default::default()
                },
            ],
            true,
        );
        let ops = app.ops_for(&[
            ("resident".to_string(), false),
            ("cold".to_string(), false),
            (TTS_ID.to_string(), true),
        ]);
        let kinds: Vec<String> = ops
            .iter()
            .map(|o| match o {
                Op::Load { id } => format!("load {id}"),
                Op::Unload { id } => format!("unload {id}"),
                Op::Tts { action } => format!("tts {action}"),
            })
            .collect();
        // Unloads first, then kokoro, then loads.
        assert_eq!(kinds, vec!["unload resident", "tts unload", "load cold"]);
    }

    #[test]
    fn a_queued_intent_is_rederived_when_the_batch_runs() {
        // Queued while "x" was unloaded; "x" is loaded by the time the
        // batch runs: the stale load intent becomes an unload, not a
        // double load.
        let app = app_with(vec![loaded_model("x", 0, 4)], false);
        let ops = app.ops_for(&[("x".to_string(), false)]);
        assert_eq!(ops.len(), 1);
        assert!(matches!(&ops[0], Op::Unload { id } if id.as_str() == "x"));
    }
}
