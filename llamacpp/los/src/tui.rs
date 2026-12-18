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

use crate::{api, config, daemon, herdr, router, tts};

static GRN: LazyLock<Style> = LazyLock::new(|| Style::default().fg(Color::Green));
static YEL: LazyLock<Style> = LazyLock::new(|| Style::default().fg(Color::Yellow));
static RED: LazyLock<Style> = LazyLock::new(|| Style::default().fg(Color::Red));
static DIM: LazyLock<Style> = LazyLock::new(|| Style::default().add_modifier(Modifier::DIM));
static BOLD: LazyLock<Style> = LazyLock::new(|| Style::default().add_modifier(Modifier::BOLD));

// ---- the handover ---------------------------------------------------------------

/// Inside herdr, `los` does not draw in place: it focuses the open `los` tab,
/// or creates one. LOS_TAB=1 marks "this IS the tab", which is what keeps a
/// re-typed `los` from stacking a second TUI in the same pane. Returns Some(code)
/// when the handover happened and the TUI must not start.
fn herdr_handover() -> Option<i32> {
    let pane = std::env::var("HERDR_PANE_ID").ok().filter(|p| !p.is_empty())?;
    if std::env::var("LOS_TAB").is_ok() {
        // The tab's own copy: claim the "resources" agent for this pane so the
        // daemon feeds the sidebar tokens here.
        herdr::register_agent(&pane);
        return None;
    }
    if let Some((tab, _, _)) = herdr::los_tabs().into_iter().next() {
        if herdr::focus_tab(&tab) {
            return Some(0);
        }
        eprintln!("los: could not focus the open los tab ({tab})");
        return Some(1);
    }
    match herdr::create_tab(&["los"]) {
        Some(_) => Some(0),
        None => {
            eprintln!("los: herdr tab create failed");
            Some(1)
        }
    }
}

// ---- the app state -----------------------------------------------------------------

struct Row {
    id: String,
    is_tts: bool,
    /// loaded | sleeping | unloaded | busy (derived, for display only)
    state: String,
    model: Option<router::Model>,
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
}

struct App {
    snap: Option<daemon::Snapshot>,
    daemon_up: bool,
    selected: String,
    marked: HashSet<String>,
    filter: String,
    input_mode: bool,
    show_help: bool,
    status: String,
    busy: Option<String>,
    rx: Receiver<Msg>,
    tx: Sender<Msg>,
    last_fetch: Instant,
}

impl App {
    fn new() -> App {
        let (tx, rx) = mpsc::channel();
        App {
            snap: None,
            daemon_up: true,
            selected: String::new(),
            marked: HashSet::new(),
            filter: String::new(),
            input_mode: false,
            show_help: false,
            status: String::new(),
            busy: None,
            rx,
            tx,
            last_fetch: Instant::now() - Duration::from_secs(10),
        }
    }

    /// The rows to show: filtered, sorted busy-first, then loaded idle, sleeping,
    /// unloaded that fit, unloaded that do not -- the old menu's order, with the
    /// Kokoro row sorted in with them.
    fn rows(&self) -> Vec<Row> {
        let Some(snap) = &self.snap else { return Vec::new() };
        let filter = self.filter.to_lowercase();
        let mut rows: Vec<Row> = Vec::new();
        for m in &snap.models {
            if !filter.is_empty() && !m.id.to_lowercase().contains(&filter) {
                continue;
            }
            let state = if m.state == "loaded" && m.slots.map(|s| s.busy > 0).unwrap_or(false) {
                "busy".to_string()
            } else {
                m.state.clone()
            };
            rows.push(Row { id: m.id.clone(), is_tts: false, state, model: Some(m.clone()) });
        }
        if let Some(t) = &snap.tts {
            if filter.is_empty() || "kokoro".contains(&filter) {
                let state = if t.busy > 0 { "busy" } else if t.loaded { "loaded" } else { "unloaded" };
                rows.push(Row { id: "kokoro".into(), is_tts: true, state: state.to_string(), model: None });
            }
        }
        let free = snap.free_gtt.unwrap_or(0);
        let measured = &snap.measured;
        let key = |r: &Row| -> (u8, u32, u32, String) {
            match &r.model {
                Some(m) if m.state == "loaded" => {
                    let (tot, busy) = m.slots.map(|s| (s.total as u32, s.busy as u32)).unwrap_or((0, 0));
                    (0, busy.max(1).wrapping_neg() as u32, tot - busy.min(tot), r.id.clone())
                }
                Some(m) if m.state == "sleeping" => (1, 0, 0, r.id.clone()),
                Some(m) => {
                    let need = measured.get(&m.id).copied().unwrap_or(m.bytes);
                    let too_big = if need > 0 && free > 0 && need > free { 1 } else { 0 };
                    ((2 + too_big) as u8, 0, 0, r.id.clone())
                }
                None => {
                    // Kokoro: loaded sits under the loaded models, unloaded with the loadable.
                    if r.state == "loaded" || r.state == "busy" { (0, 0, 1, r.id.clone()) } else { (2, 0, 0, r.id.clone()) }
                }
            }
        };
        rows.sort_by_key(|r| key(r));
        rows
    }

    fn visible_index(&self) -> usize {
        let rows = self.rows();
        rows.iter().position(|r| r.id == self.selected).unwrap_or(0).min(rows.len().saturating_sub(1))
    }

    fn fetch(&mut self) {
        if self.last_fetch.elapsed() < Duration::from_millis(800) {
            return;
        }
        self.last_fetch = Instant::now();
        match api::call(&config::socket_path(), json!({"op": "status"}), Duration::from_secs(2)) {
            Ok(v) if v.get("ok").and_then(|b| b.as_bool()) == Some(true) => {
                if let Ok(s) = serde_json::from_value(v.get("snapshot").cloned().unwrap_or_default()) {
                    self.snap = Some(s);
                    self.daemon_up = true;
                }
            }
            _ => {
                // No daemon: read the box directly, read-only.
                let mut s = daemon::gather(&config::router_url());
                s.from_daemon = false;
                self.snap = Some(s);
                self.daemon_up = false;
            }
        }
    }

    fn drain_msgs(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Progress(p) => self.busy = Some(p),
                Msg::Done(d) => {
                    self.busy = None;
                    self.status = d;
                }
            }
        }
    }

    /// Toggle the marked batch, or the single selected row. Unloads run BEFORE
    /// loads, always: marking "unload GLM" and "load qwen3.8" together is a swap,
    /// and it only fits if the memory is freed before the load is attempted.
    fn toggle(&mut self, ids: Vec<(String, bool)>) {
        // (id, is_tts); resident -> unload, else load.
        if self.busy.is_some() {
            return;
        }
        let mut ops: Vec<Op> = Vec::new();
        let snap = self.snap.clone();
        for (id, is_tts) in &ids {
            let resident = if *is_tts {
                snap.as_ref().and_then(|s| s.tts.as_ref()).map(|t| t.loaded).unwrap_or(false)
            } else {
                snap.as_ref()
                    .and_then(|s| s.models.iter().find(|m| &m.id == id).map(|m| matches!(m.state.as_str(), "loaded" | "sleeping")))
                    .unwrap_or(false)
            };
            if *is_tts {
                ops.push(Op::Tts { action: if resident { "unload".into() } else { "load".into() } });
            } else if resident {
                ops.push(Op::Unload { id: id.clone() });
            } else {
                ops.push(Op::Load { id: id.clone() });
            }
        }
        if ops.is_empty() {
            return;
        }
        // Order: unloads first, then kokoro, then loads.
        let rank = |op: &Op| match op {
            Op::Unload { .. } => 0,
            Op::Tts { .. } => 1,
            Op::Load { .. } => 2,
        };
        ops.sort_by_key(|op| rank(op));
        self.status.clear();
        self.run_ops(ops);
    }

    fn run_ops(&mut self, ops: Vec<Op>) {
        let tx = self.tx.clone();
        let parallel = config::load_parallel();
        self.busy = Some(format!("working..."));
        std::thread::spawn(move || {
            let socket = config::socket_path();
            let url = config::router_url();
            let via_daemon = api::call(&socket, json!({"op": "ping"}), Duration::from_secs(1)).is_ok();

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
                    let _ = tx.send(Msg::Done("batch stopped -- see the failure above".into()));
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
                    let _ = tx.send(Msg::Done("batch stopped -- a failed load is usually memory, so the rest would fail too".into()));
                    return;
                }
                i += parallel;
            }
            let _ = tx.send(Msg::Done("done".into()));
        });
    }
}

/// One operation, run to completion. Returns false on failure (having already
/// sent the failure message). Works with or without the daemon: without it, the
/// router is driven directly.
fn run_op(op: &Op, tx: &Sender<Msg>, socket: &std::path::Path, url: &str, via_daemon: bool) -> bool {
    match op {
        Op::Unload { id } => {
            let _ = tx.send(Msg::Progress(format!("unloading {id}...")));
            let r = if via_daemon {
                api::call(socket, json!({"op": "unload", "model": id}), Duration::from_secs(60))
                    .map(|v| v.get("ok").and_then(|b| b.as_bool()) == Some(true))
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
                match api::call(socket, json!({"op": "load", "model": id}), Duration::from_secs(660)) {
                    Ok(v) => v.get("ok").and_then(|b| b.as_bool()) == Some(true),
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

fn gib(b: u64) -> String {
    if b == 0 {
        "?".into()
    } else {
        format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64)
    }
}

fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2), // header
            Constraint::Min(3),    // list + preview
            Constraint::Length(2), // warnings (reserved: the detectors are planned, not implemented)
            Constraint::Length(1), // footer
        ])
        .split(area);

    draw_header(frame, chunks[0], app);

    let body = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
        .split(chunks[1]);
    draw_list(frame, body[0], app);
    draw_preview(frame, body[1], app);
    draw_warnings(frame, chunks[2], app);
    draw_footer(frame, chunks[3], app);

    if app.show_help {
        draw_help(frame, area);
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

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let Some(snap) = &app.snap else {
        frame.render_widget(Paragraph::new("los: waiting for the first observation..."), area);
        return;
    };
    let mut spans: Vec<Span> = Vec::new();
    // GPU free of total GTT: green > 16 GiB, yellow > 8, red below.
    if let (Some(used), Some(total)) = (snap.gpu.gtt_used, snap.gpu.gtt_total) {
        let free = total - used;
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
        if m.state == "loaded" {
            if let Some(s) = m.slots {
                busy += s.busy;
                total += s.total;
                cached += s.cached;
            }
        }
    }
    if let Some(t) = &snap.tts {
        if t.loaded {
            total += 1;
            busy += t.busy.min(1) as usize;
        }
    }
    if total > 0 {
        let style = if busy == 0 { *GRN } else if busy >= total { *RED } else { *YEL };
        spans.push(Span::styled(format!("  ·  {} {busy}/{total} slots", slot_bar(busy, cached, total)), style));
    }
    // The generation speed, from the daemon's metrics sample. Hidden when the
    // router runs without --metrics or nothing is generating.
    if let Some(v) = snap.tok_s {
        if v >= 0.05 {
            spans.push(Span::styled(format!("  ·  {v:.1} tok/s"), *GRN));
        }
    }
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
    if let Some(t) = &snap.tts {
        if t.loaded {
            line2.push(Span::raw(format!("  ·  kokoro {} MiB", t.rss_mb)));
        }
    }
    if snap.ops.iter().any(|o| o.phase == "restarting") {
        line2.push(Span::styled("  ·  restarting the router...", *RED));
    }
    if !snap.router_up {
        line2.push(Span::styled(format!("  ·  {} unreachable", snap.router_url), *RED));
    }
    if !app.daemon_up {
        line2.push(Span::styled("  ·  daemon offline (direct read)", *YEL));
    }
    let para = Paragraph::new(vec![
        Line::from(spans),
        Line::from(line2),
    ]);
    frame.render_widget(para, area);
}

fn draw_list(frame: &mut Frame, area: Rect, app: &App) {
    let rows = app.rows();
    let wid = rows.iter().map(|r| r.id.len()).max().unwrap_or(10).max(10);
    // Ops in flight (from any client: the TUI, `los load` in a shell): a row
    // with one shows the transient phase instead of its steady state.
    let ops = app.snap.as_ref().map(|s| s.ops.clone()).unwrap_or_default();
    let now = unix_secs();
    let op_of = |id: &str| ops.iter().find(|o| o.model == id);
    // The prefix column: the slot bar plus the busy/total count. Padded to the
    // widest row's prefix so the badges and sizes line up.
    let prefix_of = |r: &Row| -> (String, Style) {
        match &r.model {
            Some(m) if m.state == "loaded" => match m.slots {
                Some(s) => {
                    let style = if s.busy == 0 { *GRN } else if s.busy >= s.total { *RED } else { *YEL };
                    (format!("{} {}/{}", slot_bar(s.busy, s.cached, s.total), s.busy, s.total), style)
                }
                None => ("      ".into(), *DIM),
            },
            Some(_) => ("      ".into(), *DIM),
            None => ("tts   ".into(), *DIM),
        }
    };
    let pw = rows.iter().map(|r| prefix_of(r).0.chars().count()).max().unwrap_or(6).max(6);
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
            let badge = match op_of(&r.id) {
                Some(o) => match o.phase.as_str() {
                    "loading" => (format!("loading {}s", now.saturating_sub(o.started)), *YEL),
                    "unloading" => (format!("unloading {}s", now.saturating_sub(o.started)), *YEL),
                    _ => (o.phase.clone(), *YEL),
                },
                None => match r.state.as_str() {
                    "loaded" => ("loaded".to_string(), *GRN),
                    "busy" => ("busy".to_string(), *YEL),
                    "sleeping" => ("asleep".to_string(), *DIM),
                    // The router's own "loading": a load started outside the
                    // control API (the replay, a manual POST), so no op to time.
                    "loading" => ("loading…".to_string(), *YEL),
                    _ => ("unloaded".to_string(), *DIM),
                },
            };
            let size = match &r.model {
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
            };
            let line = Line::from(vec![
                Span::styled(marks, if selected || marked { *YEL } else { *DIM }),
                Span::styled(format!("{:<pw$}", prefix, pw = pw), prefix_style),
                Span::raw("  "),
                Span::styled(format!("{:<wid$}", r.id, wid = wid), *BOLD),
                Span::raw("  "),
                Span::styled(format!("{:<12}", badge.0), badge.1),
                Span::styled(size, *DIM),
            ]);
            // The selected row is the only one with a filled background: bold,
            // a grey block and the ▶ in the marks column. Marked rows keep only
            // their », so the two cues never look alike.
            let mut style = Style::default();
            if selected {
                style = style.bg(ratatui::style::Color::DarkGray).add_modifier(Modifier::BOLD);
            }
            ListItem::new(line).style(style)
        })
        .collect();
    let mut state = ListState::default();
    state.select(Some(app.visible_index()));
    // The selection is drawn by the items themselves (background + ▶), so the
    // List's own highlight stays empty and does not add a second cue.
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(" models "))
        .highlight_style(Style::default())
        .highlight_symbol("");
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_preview(frame: &mut Frame, area: Rect, app: &App) {
    let rows = app.rows();
    let text = match rows.get(app.visible_index()) {
        Some(row) if row.is_tts => preview_tts(app),
        Some(row) => preview_model(app, row.model.as_ref().unwrap()),
        None => vec![Line::from(Span::styled("nothing to preview", *DIM))],
    };
    let para = Paragraph::new(text).wrap(Wrap { trim: false }).block(
        Block::default().borders(Borders::ALL).title(" preview "),
    );
    frame.render_widget(para, area);
}

fn dim(lines: Vec<String>) -> Vec<Line<'static>> {
    lines.into_iter().map(|l| Line::from(Span::styled(l, *DIM))).collect()
}

/// "  key       value" -- the preview's detail lines.
fn kv(out: &mut Vec<Line<'static>>, k: &str, v: String) {
    out.push(Line::from(format!("  {k:<10} {v}")));
}

fn preview_model(app: &App, m: &router::Model) -> Vec<Line<'static>> {
    let Some(snap) = &app.snap else { return Vec::new() };
    let mut out: Vec<Line> = vec![
        Line::from(Span::styled(m.id.clone(), *BOLD)),
        Line::from(""),
    ];

    kv(&mut out, "router", config::router_url());
    kv(&mut out, "state", m.state.clone());
    kv(&mut out, "weights", format!("{}{}", gib(m.bytes), if m.meta_size.is_some() { "" } else { "  (on disk)" }));
    if m.gtt > 0 {
        kv(&mut out, "resident", format!("{} pinned as GTT  (weights + KV)", gib(m.gtt)));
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
            (format!("  does NOT fit -- only {} free, drain first", gib(free)), *RED)
        };
        out.push(Line::from(vec![
            Span::raw(format!("  {:<10} {} to load", "", gib(need))),
            Span::styled(verdict, style),
        ]));
        out.extend(dim(vec!["             measured when last resident, not estimated".into()]));
    } else {
        out.extend(dim(vec![
            "  needs      unmeasured -- weights + a KV pool sized by ctx/kv-cache below;".into(),
            "             load it once and this shows the real figure".into(),
        ]));
    }
    let ctx = router::arg(&m.args, "--ctx-size")
        .map(|s| s.to_string())
        .or_else(|| m.n_ctx.map(|n| n.to_string()));
    let par = router::arg(&m.args, "--parallel").unwrap_or("1").to_string();
    if let Some(ctx) = &ctx {
        let unified = m.args.iter().any(|a| a == "--kv-unified");
        let cap = router::arg(&m.args, "--kv-unified-per-slot");
        if unified {
            if let Some(cap) = cap {
                kv(&mut out, "kv pool", format!("shared -- one pool of {ctx}, any single chat capped at {cap}"));
            } else {
                kv(&mut out, "kv pool", format!("shared -- one pool, any single chat can use all {ctx}"));
            }
        } else {
            let per = ctx.parse::<i64>().ok().map(|c| c / par.parse::<i64>().unwrap_or(1).max(1));
            kv(&mut out, "kv pool", match per {
                Some(p) if p > 0 => format!("split -- {p} tokens per slot, fixed"),
                _ => "split -- ctx divided evenly per slot".into(),
            });
        }
    }
    kv(&mut out, "parallel", format!("{par} slot(s)"));
    let ck = router::arg(&m.args, "--cache-type-k").unwrap_or("f16");
    let cv = router::arg(&m.args, "--cache-type-v").unwrap_or("f16");
    kv(&mut out, "kv cache", format!("{ck} / {cv}"));
    if let Some(ngl) = router::arg(&m.args, "--n-gpu-layers") {
        kv(&mut out, "offload", format!("{ngl} layers{}", if ngl == "999" { " (full GPU)" } else { "" }));
    }
    if let Some(s) = m.slots {
        kv(&mut out, "slots", format!("{} total, {} generating, {} holding a cached context", s.total, s.busy, s.cached));
        if s.busy > 0 {
            out.push(Line::from(Span::styled("             IN USE -- unloading kills the request in flight", *YEL)));
        } else if s.cached > 0 {
            out.extend(dim(vec![format!("             idle, but {} cached chat(s) would be discarded", s.cached)]));
        }
    }
    if let Some(path) = router::arg(&m.args, "--model") {
        out.push(Line::from(""));
        out.extend(dim(vec![path.to_string()]));
    }
    if !m.preset.trim().is_empty() {
        out.push(Line::from(""));
        out.extend(dim(vec!["---- preset section ----".into()]));
        out.extend(dim(m.preset.trim().lines().map(|l| format!("  {l}")).collect()));
    }
    if m.state == "sleeping" {
        out.push(Line::from(""));
        out.extend(dim(vec![
            "asleep (sleep-idle-seconds): weights and KV released, the child is still up.".into(),
            "The first request reloads it (and re-ingests its chats). Enter stops the child.".into(),
        ]));
    }
    out.push(Line::from(""));
    let action = if matches!(m.state.as_str(), "loaded" | "sleeping") { "unload" } else { "load" };
    out.push(Line::from(vec![
        Span::styled("[enter] ", *BOLD),
        Span::raw(format!("{action} this model")),
    ]));
    out
}

fn preview_tts(app: &App) -> Vec<Line<'static>> {
    let Some(t) = app.snap.as_ref().and_then(|s| s.tts.as_ref()) else {
        return vec![Line::from(Span::styled("no Kokoro daemon on this box", *DIM))];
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
        Line::from(Span::styled("kokoro (Kokoro-82M text-to-speech, bin/kokoro-serve)", *BOLD)),
        Line::from(""),
        Line::from(format!("  {:<10} kokoro-tts.service  (socket {})", "unit", socket.display())),
        Line::from(format!("  {:<10} {state}", "state")),
        Line::from(format!("  {:<10} {} MiB RSS  (system RAM, not GTT: CPU torch)", "resident", t.rss_mb)),
        Line::from(format!("  {:<10} {}s{}", "idle", t.idle_s, t.idle_unload_s.map(|s| format!("  (unloads itself after {s}s)")).unwrap_or_else(|| "  (never unloads on its own)".into()))),
        Line::from(format!("  {:<10} {:.0}s of audio over {} load(s)", "spoken", t.spoken_s, t.loads)),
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
        out.push(Line::from(Span::styled("IN USE -- unload is refused until the sentence ends", *YEL)));
    }
    out.push(Line::from(""));
    let action = if t.loaded { "unload" } else { "load" };
    out.push(Line::from(vec![Span::styled("[enter] ", *BOLD), Span::raw(format!("the TTS model ({action})"))]));
    out
}

/// The reserved warnings strip. The detectors that fill it (slot contention,
/// KV-cache fights, swap usage, mid-session evictions) are planned, not
/// implemented -- specs/los.md "Warnings" -- so the panel reserves its two
/// lines and says "none" until then. The layout is final; the data comes later.
fn draw_warnings(frame: &mut Frame, area: Rect, app: &App) {
    let warnings: Vec<String> = app.snap.as_ref().map(|s| s.warnings.clone()).unwrap_or_default();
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

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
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
    let text = if let Some(busy) = &app.busy {
        Line::from(Span::styled(format!(" {busy}"), *YEL))
    } else if app.input_mode {
        Line::from(vec![
            Span::styled("/", *YEL),
            Span::raw(app.filter.clone()),
        ])
    } else if !ops_line.is_empty() {
        Line::from(Span::styled(format!(" {ops_line}"), *YEL))
    } else if !app.status.is_empty() {
        Line::from(Span::styled(format!(" {}", app.status), *DIM))
    } else {
        Line::from(Span::styled(
            " enter toggle · tab/space mark · D drain idle · R restart · / filter · ? help · q quit",
            *DIM,
        ))
    };
    frame.render_widget(Paragraph::new(text), area);
}

fn draw_help(frame: &mut Frame, area: Rect) {
    let popup = centered(area, 60, 16);
    frame.render_widget(Clear, popup);
    let text = vec![
        Line::from(Span::styled("los", *BOLD)),
        Line::from(""),
        Line::from("  up/down, k/j     move          g/G top/bottom"),
        Line::from("  space, tab       mark a row    enter toggles the marked batch"),
        Line::from("  enter            toggle one model (load / unload)"),
        Line::from("  D                drain idle (unload what nobody is generating on)"),
        Line::from("  R                restart the router daemon"),
        Line::from("  /                filter        esc clears filter/marks"),
        Line::from("  q, esc           quit"),
        Line::from(""),
        Line::from(Span::styled("marked batch: unloads run before loads, always.", *DIM)),
        Line::from(Span::styled("Press ? or esc to close.", *DIM)),
    ];
    frame.render_widget(
        Paragraph::new(text).wrap(Wrap { trim: false }).block(
            Block::default().borders(Borders::ALL).title(" help "),
        ),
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
    if let Some(code) = herdr_handover() {
        return code;
    }
    let mut app = App::new();
    let mut terminal: DefaultTerminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    result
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
        let Event::Key(key) = event::read().unwrap_or(Event::Resize(0, 0)) else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return 0;
        }

        if app.input_mode {
            match key.code {
                KeyCode::Esc => {
                    app.input_mode = false;
                    app.filter.clear();
                }
                KeyCode::Enter => app.input_mode = false,
                KeyCode::Backspace => {
                    app.filter.pop();
                }
                KeyCode::Char(c) => app.filter.push(c),
                _ => {}
            }
            continue;
        }

        let rows = app.rows();
        match key.code {
            KeyCode::Char('q') => return 0,
            KeyCode::Esc => {
                if app.show_help {
                    app.show_help = false;
                } else if !app.filter.is_empty() {
                    app.filter.clear();
                } else if !app.marked.is_empty() {
                    app.marked.clear();
                } else {
                    return 0;
                }
            }
            KeyCode::Char('?') => app.show_help = !app.show_help,
            KeyCode::Char('/') => {
                app.input_mode = true;
                app.filter.clear();
            }
            KeyCode::Up | KeyCode::Char('k') => {
                let i = app.visible_index();
                if i > 0 {
                    app.select_index(i - 1, &rows);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let i = app.visible_index();
                if i + 1 < rows.len() {
                    app.select_index(i + 1, &rows);
                }
            }
            KeyCode::Char('g') | KeyCode::Home => {
                if let Some(r) = rows.first() {
                    app.selected = r.id.clone();
                }
            }
            KeyCode::Char('G') | KeyCode::End => {
                if let Some(r) = rows.last() {
                    app.selected = r.id.clone();
                }
            }
            KeyCode::Char(' ') | KeyCode::Tab => {
                if let Some(r) = rows.get(app.visible_index()) {
                    if !app.marked.remove(&r.id) {
                        app.marked.insert(r.id.clone());
                    }
                }
            }
            KeyCode::Enter => {
                let marked: Vec<(String, bool)> = rows
                    .iter()
                    .filter(|r| app.marked.contains(&r.id))
                    .map(|r| (r.id.clone(), r.is_tts))
                    .collect();
                if marked.is_empty() {
                    if let Some(r) = rows.get(app.visible_index()) {
                        app.toggle(vec![(r.id.clone(), r.is_tts)]);
                    }
                } else {
                    app.toggle(marked);
                    app.marked.clear();
                }
            }
            KeyCode::Char('D') => {
                if app.busy.is_none() {
                    app.status.clear();
                    let tx = app.tx.clone();
                    app.busy = Some("draining idle...".into());
                    std::thread::spawn(move || {
                        let socket = config::socket_path();
                        let done = match api::call(&socket, json!({"op": "drain-idle"}), Duration::from_secs(120)) {
                            Ok(v) if v.get("ok").and_then(|b| b.as_bool()) == Some(true) => "drain idle: done".to_string(),
                            Ok(v) => format!("drain idle: {}", v.get("error").and_then(|e| e.as_str()).unwrap_or("failed")),
                            Err(_) => "drain idle needs the daemon: systemctl --user start los.service".to_string(),
                        };
                        let _ = tx.send(Msg::Done(done));
                    });
                }
            }
            KeyCode::Char('R') => {
                if app.busy.is_none() {
                    app.status.clear();
                    let tx = app.tx.clone();
                    app.busy = Some("restarting the router...".into());
                    std::thread::spawn(move || {
                        let socket = config::socket_path();
                        let done = match api::call(&socket, json!({"op": "restart"}), Duration::from_secs(90)) {
                            Ok(v) if v.get("ok").and_then(|b| b.as_bool()) == Some(true) => "router restarted".to_string(),
                            Ok(v) => format!("restart: {}", v.get("error").and_then(|e| e.as_str()).unwrap_or("failed")),
                            Err(e) => format!("restart: {e}"),
                        };
                        let _ = tx.send(Msg::Done(done));
                    });
                }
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
}