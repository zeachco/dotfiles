// The monitoring view: the TUI side of the monitoring addon. It renders the
// chats and usage the daemon captured, fetched over the control API.
//
// The view runs in the `los` TUI process -- a DIFFERENT process from the
// daemon -- so it never touches the daemon's types. It deserializes the API's
// JSON into the view types below (specs/monitoring.md, the separation rule:
// the view talks to the daemon only through the control API). The panes and
// keys follow sniff_llms: a chat list, the conversation content with tool
// calls, a search filter, and a usage dashboard.
//
// This module is the view's data and state. The drawing lives in `draw`, the
// keys in `input`; both are mounted by src/tui.rs behind the `monitoring`
// feature, opened with ^M.
//
// The view types mirror the control API's JSON. Fields and helpers the drawn
// panes do not read yet carry `allow(dead_code)` (staged, the wire.rs rule);
// the mark goes away with the pane that wires them.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::api;
use crate::config;

mod draw;
mod input;

pub use draw::draw;
pub use input::{handle_key, handle_mouse};

/// How long a control-API call may take before the view gives up on it. The
/// view polls about once a second, so a slow call must not stall the loop.
const API_TIMEOUT: Duration = Duration::from_millis(800);

// ---- the view types: the API's JSON, deserialized -------------------------

/// One row of the chat list (the API's snapshot entry).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ViewMeta {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub running: bool,
    /// The transcript file on disk, when the chat came from an agent tailer
    /// (claude-code / codex); the `o` key opens it.
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ViewToolCall {
    #[serde(default)]
    #[allow(dead_code)] // staged: unwired (module header)
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub arguments: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ViewTurn {
    #[serde(default)]
    #[allow(dead_code)] // staged: unwired (module header)
    pub id: String,
    /// The request that led to this turn (its messages), shown behind `t`.
    #[serde(default)]
    pub request: Option<Value>,
    #[serde(default)]
    pub reasoning: String,
    #[serde(default)]
    pub answer: String,
    #[serde(default)]
    pub tool_calls: Vec<ViewToolCall>,
    #[serde(default)]
    pub finish: Option<String>,
    /// The output runs, oldest first: the timeline pane lists them.
    #[serde(default)]
    pub segments: Vec<ViewSegment>,
}

/// One run of output inside a turn (the timeline pane's raw material): the
/// kind, the character count (tokens estimated at 4 chars/token), the wall-clock
/// seconds it took, and the tool-call name for tool runs.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ViewSegment {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub chars: u64,
    #[serde(default)]
    pub secs: u64,
    #[serde(default)]
    pub tool: Option<String>,
}

/// One chat, whole (the API's `chat` entry): its turns and their content.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ViewChat {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    #[allow(dead_code)] // staged: unwired (module header)
    pub name: Option<String>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub turns: Vec<ViewTurn>,
    /// Total streamed chunks across the turns; the stats card shows it.
    #[serde(default)]
    pub chunks: u64,
    /// The finish state of the whole chat (its last turn's finish reason).
    #[serde(default)]
    pub finish: Option<String>,
    /// The plain-text render of the whole chat; `d` dumps it to a file.
    #[serde(default)]
    pub transcript: Option<String>,
    /// The transcript file on disk, when the chat came from an agent tailer.
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UsageTotal {
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub prompt: u64,
    #[serde(default)]
    pub generated: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UsageModel {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub prompt: u64,
    #[serde(default)]
    pub generated: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UsageRow {
    #[serde(default)]
    pub period: String,
    #[serde(default)]
    pub total: UsageTotal,
    #[serde(default)]
    pub models: Vec<UsageModel>,
}

/// One model's row in the dashboard band: id, state, slot meter when probed,
/// context window when known.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BandRow {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub busy: Option<u64>,
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub n_ctx: Option<i64>,
}

/// The router's live pulse for the band: throughput, its history (oldest
/// first), and one row per model. Refreshed with every list fetch.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Band {
    #[serde(default)]
    pub tok_s: Option<f64>,
    #[serde(default)]
    pub history: Vec<f64>,
    #[serde(default)]
    pub rows: Vec<BandRow>,
}

// ---- the view state --------------------------------------------------------

/// What the view is showing: the chat list, the usage dashboard, or help.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Chats,
    Usage,
    Help,
}

pub struct MonitoringView {
    pub mode: Mode,
    /// The whole chat list from the daemon, in daemon order.
    pub metas: Vec<ViewMeta>,
    /// Index into the FILTERED list (see `visible`), not into `metas`.
    pub selected: usize,
    /// The search query; empty means no filter.
    pub filter: String,
    /// True while the filter prompt is open (the view swallows keys as query).
    pub filter_edit: bool,
    /// The selected chat's full content, fetched on selection change.
    pub detail: Option<ViewChat>,
    /// Which chat id `detail` holds; a mismatch triggers a refetch.
    pub detail_id: String,
    /// Body scroll, in rows.
    pub scroll: u16,
    /// The usage dashboard rows (fetched when the dashboard opens).
    pub usage_rows: Vec<UsageRow>,
    pub usage_grain: String,
    /// True when the usage rows need a refetch (on open, or after a grain
    /// change), so the dashboard is not refetched on every poll.
    pub usage_stale: bool,
    /// The daemon's last status line, shown in the header.
    pub status: String,
    pub running: bool,
    pub dropped: u64,
    /// The last fetch error, shown in the status line; cleared on success.
    pub error: Option<String>,
    /// The last action's message ("closed and forgot X", "merged 3 turns ..."),
    /// shown in the header like sniff's status line. Empty when nothing
    /// happened yet.
    pub action: String,
    /// Whether the body shows the request sections (`t` toggles). On by default.
    pub show_requests: bool,
    /// True while End holds the body at its bottom; any scroll-up cancels it.
    pub follow: bool,
    /// The daemon's auto-clean state (freshened from every reply).
    pub auto_clean: bool,
    /// The two-step group mark (`g`): the parent chat id, waiting for the
    /// child to be selected before the second `g`.
    pub group_mark: Option<String>,
    /// The rename prompt (`r`): the buffer being typed. None when closed.
    pub renaming: Option<String>,
    /// The body pane's drawn height in rows, set on every draw: the page step,
    /// so PgUp/PgDn always move one screenful (the los main list does the same).
    pub page_h: Option<u16>,
    /// The tab strip's drawn area, set on every draw: mouse clicks hit-test
    /// against it to pick a tab.
    pub strip_rect: Option<ratatui::layout::Rect>,
    /// Each visible tab's column span `[start, end)` paired with its index in
    /// the visible list, set on every draw beside `strip_rect`.
    pub tab_hits: Vec<(usize, u16, u16)>,
    /// The dashboard band data, refreshed with every list fetch.
    pub band: Band,
}

impl Default for MonitoringView {
    fn default() -> Self {
        Self::new()
    }
}

impl MonitoringView {
    pub fn new() -> Self {
        Self {
            mode: Mode::Chats,
            metas: Vec::new(),
            selected: 0,
            filter: String::new(),
            filter_edit: false,
            detail: None,
            detail_id: String::new(),
            scroll: 0,
            usage_rows: Vec::new(),
            usage_grain: "day".to_string(),
            usage_stale: true,
            status: String::new(),
            running: false,
            dropped: 0,
            error: None,
            action: String::new(),
            show_requests: true,
            follow: false,
            auto_clean: true,
            group_mark: None,
            renaming: None,
            page_h: None,
            strip_rect: None,
            tab_hits: Vec::new(),
            band: Band::default(),
        }
    }

    /// The chat ids that match the filter, in list order. An empty filter
    /// matches everything. Multi-word AND, `!word` excludes -- sniff's rules.
    pub fn visible(&self) -> Vec<usize> {
        let terms: Vec<&str> = self.filter.split_whitespace().collect();
        if terms.is_empty() {
            return (0..self.metas.len()).collect();
        }
        (0..self.metas.len())
            .filter(|&i| {
                let m = &self.metas[i];
                let hay = format!(
                    "{} {} {} {}",
                    m.id,
                    m.name.as_deref().unwrap_or(""),
                    m.model,
                    m.backend.as_deref().unwrap_or("")
                )
                .to_lowercase();
                terms.iter().all(|term| {
                    if let Some(word) = term.strip_prefix('!') {
                        // A `!word` term excludes chats containing it.
                        !hay.contains(&word.to_lowercase())
                    } else {
                        hay.contains(&term.to_lowercase())
                    }
                })
            })
            .collect()
    }

    /// The chat id at the current selection, if any.
    pub fn current_id(&self) -> Option<String> {
        let vis = self.visible();
        vis.get(self.selected).map(|&i| self.metas[i].id.clone())
    }

    /// The meta at the current selection, if any.
    #[allow(dead_code)] // staged: unwired (module header)
    pub fn current_meta(&self) -> Option<&ViewMeta> {
        let vis = self.visible();
        vis.get(self.selected).map(|&i| &self.metas[i])
    }

    // ---- fetching ---------------------------------------------------------

    /// Refresh from the daemon. Called about once a second by the TUI loop.
    /// Pulls the chat list + status always; the selected chat's content when it
    /// changed; the usage rows while the dashboard is open.
    pub fn fetch(&mut self) {
        self.fetch_list();
        match self.mode {
            Mode::Chats => self.fetch_detail(),
            Mode::Usage => self.fetch_usage(),
            Mode::Help => {}
        }
    }

    fn fetch_list(&mut self) {
        let req = json!({"op": "monitoring", "what": "snapshot"});
        match api::call(&config::socket_path(), req, API_TIMEOUT) {
            Ok(v) if ok(&v) => {
                self.error = None;
                self.running = v.get("running").and_then(|r| r.as_bool()).unwrap_or(false);
                self.dropped = v.get("dropped").and_then(|d| d.as_u64()).unwrap_or(0);
                if let Some(on) = v.get("auto_clean").and_then(Value::as_bool) {
                    self.auto_clean = on;
                }
                if let Some(band) = v.get("band")
                    && let Ok(parsed) = serde_json::from_value::<Band>(band.clone())
                {
                    self.band = parsed;
                }
                if let Some(chats) = v.get("chats").and_then(|c| c.as_array()) {
                    self.metas = chats
                        .iter()
                        .filter_map(|c| serde_json::from_value::<ViewMeta>(c.clone()).ok())
                        .collect();
                }
                let vis = self.visible();
                if self.selected >= vis.len() && !vis.is_empty() {
                    self.selected = vis.len() - 1;
                }
            }
            Ok(v) => self.error = Some(err_of(&v)),
            Err(e) => self.error = Some(e),
        }
    }

    fn fetch_detail(&mut self) {
        let Some(id) = self.current_id() else {
            self.detail = None;
            self.detail_id = String::new();
            return;
        };
        if self.detail_id == id && self.detail.is_some() {
            return; // already holding this chat
        }
        let req = json!({"op": "monitoring", "what": "chat", "id": id});
        match api::call(&config::socket_path(), req, API_TIMEOUT) {
            Ok(v) if ok(&v) => {
                if let Some(chat) = v.get("chat") {
                    self.detail = serde_json::from_value::<ViewChat>(chat.clone()).ok();
                    self.detail_id = id;
                    self.scroll = 0;
                }
            }
            Ok(v) => self.error = Some(err_of(&v)),
            Err(_) => {} // a transient miss keeps the previous detail
        }
    }

    /// Send one mutation (`do`) to the daemon and record its outcome in the
    /// action line. The snapshot comes back with the reply, so a following
    /// fetch is immediate; errors land in the action line, not the error slot
    /// (the error slot means "the daemon is unreachable").
    pub fn mutate(&mut self, req: Value) {
        match api::call(&config::socket_path(), req, API_TIMEOUT) {
            Ok(v) if ok(&v) => {
                self.action = v
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
            }
            Ok(v) => self.action = err_of(&v),
            Err(e) => self.action = e,
        }
    }

    fn fetch_usage(&mut self) {
        if !self.usage_stale {
            return;
        }
        let req = json!({"op": "monitoring", "what": "usage", "grain": self.usage_grain});
        match api::call(&config::socket_path(), req, API_TIMEOUT) {
            Ok(v) if ok(&v) => {
                if let Some(rows) = v.get("rows").and_then(|r| r.as_array()) {
                    self.usage_rows = rows
                        .iter()
                        .filter_map(|r| serde_json::from_value::<UsageRow>(r.clone()).ok())
                        .collect();
                }
                self.usage_stale = false;
            }
            Ok(v) => self.error = Some(err_of(&v)),
            Err(e) => self.error = Some(e),
        }
    }
}

fn ok(v: &Value) -> bool {
    v.get("ok").and_then(|o| o.as_bool()) == Some(true)
}

fn err_of(v: &Value) -> String {
    v.get("error")
        .and_then(|e| e.as_str())
        .unwrap_or("the daemon refused the request")
        .to_string()
}
