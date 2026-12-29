// The daemon side of the monitoring addon: NO ratatui, NO terminal, NO TUI
// types (specs/monitoring.md). The chat store, the usage accumulator, and the
// addon struct itself (start/stop, the consumer thread) live here.
//
// The addon is the glue between the capture queue (src/capture.rs) and the two
// stores. `start` subscribes the queue and spawns four threads: a consumer that
// drains records into the store and the usage accumulator, a persister that
// writes the usage TSV every 30 s, an agent scanner, and a cleaner that sweeps
// finished chats on a timer. `stop` unsubscribes (which wakes the
// consumer, whose `next` then returns None), sets the running flag false (which
// ends the persister within a second), joins them, and saves one last time.
// All threads are bounded by design, so `stop` never hangs the daemon — the
// addon rule.

use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};

use crate::addons::HardwareAddon;
use crate::capture;

pub mod agents;
pub mod namer;
pub mod store;
pub mod usage;

use super::domain::{chat::Chat, transcript, turn::SegKind};
use crate::api;
use crate::config;
use agents::{claudecode, codex};
use namer::{name_prompt, namer_config, run_namer};
use store::{ChatMeta, Store};
use usage::{Grain, Usage};

/// How often the persister thread writes the usage TSV (when it changed).
const PERSIST_SECS: u64 = 30;

/// How often the agent scan thread sweeps the claude-code and codex
/// transcripts. Both write every few seconds while an agent works, so a sweep
/// a second keeps the chats fresh without costing anything when idle.
const AGENT_SCAN_SECS: u64 = 1;

/// How often the cleaner thread sweeps finished chats for auto-clean. The
/// sweep is a timestamp check per chat, and a second keeps the one-minute
/// auto-clean precise without costing anything.
const CLEAN_SWEEP_SECS: u64 = 1;

/// How often the auto-naming sweep looks for unnamed chats.
const NAMING_SWEEP_SECS: u64 = 2;

/// Most chats the sweep names with the model per sweep: a burst of new chats
/// spreads over successive sweeps instead of flooding the router at once.
const NAMING_CAP: usize = 3;

/// The monitoring addon: owns the chat store and the usage accumulator, and
/// feeds them from the capture queue.
pub struct MonitoringAddon {
    store: Arc<Mutex<Store>>,
    usage: Arc<Mutex<Usage>>,
    running: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    /// The router's live pulse for the view's dashboard band, refreshed every
    /// tick: throughput, its history, and one row per model. The daemon owns
    /// the snapshot; the addon only keeps the slice the band draws, so the
    /// view never polls the router itself (the addon rule).
    band: Arc<Mutex<Band>>,
    /// Chat ids the auto-naming sweep has already handled: a chat is named at
    /// most once, and a manual rename makes it named so the sweep skips it.
    auto_named: Arc<Mutex<HashSet<String>>>,
}

/// How many throughput samples the sparkline keeps.
const BAND_HISTORY: usize = 60;

/// The dashboard band's data: one refresh per tick, cheap to build.
#[derive(Default)]
pub struct Band {
    pub tok_s: Option<f64>,
    pub history: Vec<f64>,
    pub rows: Vec<BandRow>,
}

/// One model's row in the band: its id, state, slot meter when probed, and
/// context window when known.
#[derive(Clone)]
pub struct BandRow {
    pub id: String,
    pub state: String,
    pub busy: Option<usize>,
    pub total: Option<usize>,
    pub n_ctx: Option<i64>,
}

impl MonitoringAddon {
    pub fn new() -> Self {
        Self {
            store: Arc::new(Mutex::new(Store::new())),
            usage: Arc::new(Mutex::new(Usage::default())),
            running: Arc::new(AtomicBool::new(false)),
            threads: Mutex::new(Vec::new()),
            band: Arc::new(Mutex::new(Band::default())),
            auto_named: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    // ---- the control-API surface (HardwareAddon::api) ------------------------------

    /// Answer one `{"op":"monitoring", ...}` request. Reads pick a view with
    /// `what`; mutations use `do`. Never panics; the store lock is only held
    /// for the reply's duration, so the consumer is never blocked for long.
    fn api_reply(&self, req: &Value) -> Value {
        if let Some(action) = req.get("do").and_then(|v| v.as_str()) {
            return self.mutate(action, req);
        }
        let what = req.get("what").and_then(|v| v.as_str()).unwrap_or("status");
        let running = self.running.load(Ordering::Relaxed);
        match what {
            "status" => {
                let store = self.lock_store();
                json!({"ok": true, "running": running, "chats": store.len(),
                       "dropped": capture::dropped(), "status": store.status(),
                       "band": Self::band_json(&self.band)})
            }
            "snapshot" => {
                let store = self.lock_store();
                json!({"ok": true, "chats": Self::snapshot_chats(&store),
                       "running": running, "dropped": capture::dropped(),
                       "band": Self::band_json(&self.band)})
            }
            "chat" => {
                let id = req.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let store = self.lock_store();
                match store.chat(id) {
                    Some(chat) => json!({"ok": true, "chat": Self::chat_json(chat)}),
                    None => api::error_reply(format!("no chat with id {id}")),
                }
            }
            "usage" => {
                let grain_s = req.get("grain").and_then(|v| v.as_str()).unwrap_or("day");
                let grain = match grain_s {
                    "hour" => Grain::Hour,
                    "week" => Grain::Week,
                    "month" => Grain::Month,
                    "all" | "forever" => Grain::All,
                    _ => Grain::Day,
                };
                // The view's model column sends the deselected names; an empty
                // (or missing) list shows every model.
                let off: BTreeSet<String> = req
                    .get("off")
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let mut usage = self.usage.lock().unwrap_or_else(|e| e.into_inner());
                let rows = usage.rows(grain, &off);
                let summary = usage.summary(grain, &off);
                let models = usage.models();
                let rows: Vec<Value> = rows
                    .iter()
                    .map(|r| {
                        json!({"period": r.period, "total": Self::counts_json(&r.total),
                               "models": r.models.iter()
                                   .map(|(m, c)| json!({"model": m, "requests": c.requests, "prompt": c.prompt, "generated": c.generated}))
                                   .collect::<Vec<_>>()})
                    })
                    .collect();
                json!({"ok": true, "grain": grain_s, "rows": rows,
                       "models": models,
                       "summary": {"total": Self::counts_json(&summary.total),
                                    "since": summary.since,
                                    "days": summary.days,
                                    "mean": summary.mean.as_ref().map(Self::counts_json)}})
            }
            other => api::error_reply(format!("unknown monitoring request: {other}")),
        }
    }

    /// Apply one mutation (`do`), then reply with the fresh snapshot.
    fn mutate(&self, action: &str, req: &Value) -> Value {
        let id = req.get("id").and_then(|v| v.as_str()).unwrap_or("");
        // Naming asks a local model and can take half a minute: it runs on its
        // own thread and replies immediately (specs/monitoring.md, the R key).
        if action == "name" {
            return self.name_chat(id);
        }
        let mut store = self.lock_store();
        match action {
            "close" => store.close(id),
            "clean" => store.clean_finished(),
            "autoclean" => {
                let on = req
                    .get("on")
                    .and_then(Value::as_bool)
                    .unwrap_or(!store.auto_clean);
                store.auto_clean = on;
            }
            "rename" => {
                let name = req.get("name").and_then(|v| v.as_str()).unwrap_or("");
                store.rename(id, name);
            }
            "merge" => {
                let into = req.get("into").and_then(|v| v.as_str()).unwrap_or("");
                store.merge(id, into);
            }
            "group" => {
                let parent = req.get("parent").and_then(|v| v.as_str()).unwrap_or("");
                store.group(id, parent);
            }
            "ungroup" => store.ungroup(id),
            other => return api::error_reply(format!("unknown monitoring action: {other}")),
        }
        json!({"ok": true, "chats": Self::snapshot_chats(&store),
                       "running": self.running.load(Ordering::Relaxed),
                       "dropped": capture::dropped(),
                       "auto_clean": store.auto_clean,
                       "status": store.status()})
    }

    fn lock_store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Name one chat with a local model (the R key / `name` op): build the
    /// prompt now, ask the namer endpoint on a background thread, and reply at
    /// once -- the answer can take ~30 s, far past any client's patience. When
    /// it arrives the chat is renamed; the view sees the fresh name on its next
    /// poll. A failure writes a line to the store's status instead.
    fn name_chat(&self, id: &str) -> Value {
        let (url, model) = namer_config();
        let store = self.lock_store();
        let prompt = match store.chat(id) {
            Some(chat) => {
                // The other tabs' names, so the answer stays distinct.
                let others: Vec<String> = store
                    .metas()
                    .iter()
                    .filter(|m| m.id != id)
                    .filter_map(|m| m.name.clone())
                    .collect();
                name_prompt(chat, &others)
            }
            None => return api::error_reply(format!("no chat with id {id}")),
        };
        drop(store);
        let store = self.store.clone();
        let thread_id = id.to_string();
        let reply_model = model.clone();
        std::thread::spawn(move || match run_namer(&url, &model, &prompt) {
            Ok(name) => {
                let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
                store.rename(&thread_id, &name);
            }
            Err(e) => {
                let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
                store.note_status(format!("ai-name failed: {e}"));
            }
        });
        json!({"ok": true, "id": id, "naming": reply_model,
               "status": format!("ai-naming {id} with {reply_model}")})
    }

    /// Is the light tier's model resident right now? Naming never cold-loads
    /// it, so the sweep waits until the band shows one of its members loaded.
    fn light_model_loaded(band: &Mutex<Band>) -> bool {
        let members: Vec<String> = config::tiers()
            .into_iter()
            .find(|(alias, _)| alias == "auto-small")
            .map(|(_, members)| members)
            .unwrap_or_default();
        let band = band.lock().unwrap_or_else(|e| e.into_inner());
        band.rows
            .iter()
            .any(|r| members.contains(&r.id) && r.state == "loaded")
    }

    /// One auto-naming sweep: name unnamed chats with the light model, and give
    /// subagent tabs their parent's name with a `#n` prefix (no model call).
    fn naming_sweep(
        store: &Arc<Mutex<Store>>,
        band: &Mutex<Band>,
        named: &Mutex<HashSet<String>>,
    ) {
        if !Self::light_model_loaded(band) {
            return;
        }
        let mut store_guard = store.lock().unwrap_or_else(|e| e.into_inner());
        let mut named = named.lock().unwrap_or_else(|e| e.into_inner());
        let mut sub_renames: Vec<(String, String)> = Vec::new();
        let mut jobs: Vec<(String, String)> = Vec::new();
        for chat in store_guard.chats() {
            if chat.name.is_some() || named.contains(chat.id()) {
                continue;
            }
            if let Some(parent_id) = chat.parent.as_deref() {
                // A subagent tab reuses its parent's name with a count prefix.
                let siblings: Vec<&Chat> = store_guard
                    .chats()
                    .iter()
                    .filter(|c| c.parent.as_deref() == Some(parent_id))
                    .collect();
                let ordinal = siblings
                    .iter()
                    .position(|c| c.id() == chat.id())
                    .map(|p| p + 1)
                    .unwrap_or(1);
                if let Some(pname) = store_guard.chat(parent_id).and_then(|p| p.name.as_deref()) {
                    sub_renames.push((chat.id().to_string(), format!("{pname} #{ordinal}")));
                    named.insert(chat.id().to_string());
                }
                continue;
            }
            if jobs.len() >= NAMING_CAP {
                continue;
            }
            let others: Vec<String> = store_guard
                .metas()
                .iter()
                .filter(|m| m.id != chat.id())
                .filter_map(|m| m.name.clone())
                .collect();
            let prompt = name_prompt(chat, &others);
            jobs.push((chat.id().to_string(), prompt));
            named.insert(chat.id().to_string());
        }
        for (id, name) in sub_renames {
            store_guard.rename(&id, &name);
        }
        let (url, model) = namer_config();
        for (id, prompt) in jobs {
            let store = store.clone();
            let url = url.clone();
            let model = model.clone();
            std::thread::spawn(move || match run_namer(&url, &model, &prompt) {
                Ok(name) => {
                    let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
                    store.rename(&id, &name);
                }
                Err(e) => {
                    let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
                    store.note_status(format!("ai-name failed: {e}"));
                }
            });
        }
    }

    fn snapshot_chats(store: &Store) -> Vec<Value> {
        store
            .metas()
            .iter()
            .map(|m: &ChatMeta| {
                json!({"id": m.id, "name": m.name, "model": m.model, "backend": m.backend,
                       "parent": m.parent, "turns": m.turns, "running": m.running,
                       "cleanable": m.cleanable,
                       "client_ip": m.client_ip, "redirect": m.redirect,
                       "source": m.source.as_deref().map(|p| p.display().to_string())})
            })
            .collect()
    }

    /// The band as JSON: throughput, its history, and the model rows.
    fn band_json(band: &Mutex<Band>) -> Value {
        let band = band.lock().unwrap_or_else(|e| e.into_inner());
        json!({"tok_s": band.tok_s, "history": band.history,
               "rows": band.rows.iter()
                   .map(|r| json!({"id": r.id, "state": r.state, "busy": r.busy,
                                   "total": r.total, "n_ctx": r.n_ctx}))
                   .collect::<Vec<_>>()})
    }

    fn counts_json(c: &usage::Counts) -> Value {
        json!({"requests": c.requests, "prompt": c.prompt, "generated": c.generated})
    }

    /// One chat, whole: its turns (reasoning, answer, tool calls, finish, usage)
    /// and a plain-text transcript render. The view renders from this.
    fn chat_json(c: &Chat) -> Value {
        let turns: Vec<Value> = c
            .turns
            .iter()
            .map(|t| {
                json!({"id": t.id, "reasoning": t.reasoning, "answer": t.answer,
                       "request": t.request,
                       "tool_calls": t.tool_calls.iter()
                           .map(|tc| json!({"id": tc.id, "name": tc.name, "arguments": tc.arguments}))
                           .collect::<Vec<_>>(),
                       // The timeline pane's raw material: one entry per run of
                       // output, with the character count (token estimate at 4
                       // chars/token) and the wall-clock seconds it took.
                       "segments": t.segments.iter()
                           .map(|sg| json!({"kind": match sg.kind {
                               SegKind::Thinking => "thinking",
                               SegKind::Answer => "answer",
                               SegKind::Tool => "tool",
                               SegKind::Encrypted => "encrypted",
                           },
                           "chars": sg.chars, "secs": sg.secs(),
                           "tool": sg.tool_call.and_then(|i| t.tool_calls.get(i))
                               .map(|tc| tc.name.clone())}))
                           .collect::<Vec<_>>(),
                       "finish": t.finish, "usage": t.usage})
            })
            .collect();
        json!({"id": c.id(), "name": c.name, "model": c.model, "backend": c.backend,
               "parent": c.parent, "turns": turns,
               "chunks": c.chunks(), "finish": c.finish(),
               "client_ip": c.client_ip, "redirect": c.redirect,
               "transcript": transcript::render_chat(c),
               "source": c.source.as_deref().map(|p| p.display().to_string())})
    }
}

impl Default for MonitoringAddon {
    fn default() -> Self {
        Self::new()
    }
}

impl HardwareAddon for MonitoringAddon {
    fn name(&self) -> &str {
        "monitoring"
    }

    fn start(&self) -> Result<(), String> {
        if self.running.load(Ordering::Relaxed) {
            return Ok(()); // already running: start is safe to call twice
        }
        self.running.store(true, Ordering::Relaxed);

        // Load the usage history first (imports the old sniff store on first
        // run), so the consumer records onto real history.
        {
            let mut usage = self.usage.lock().unwrap_or_else(|e| e.into_inner());
            usage.load(usage::default_store());
        }

        // Subscribe the capture queue: from here the proxy publishes records.
        capture::subscribe();

        // Each closure gets its own cheap Arc clone (they outlive this frame).
        let consumer_store = self.store.clone();
        let consumer_usage = self.usage.clone();
        let persister_usage = self.usage.clone();
        let running = self.running.clone();

        // The consumer: drains the queue until `unsubscribe` makes `next`
        // return None. Each record feeds the usage accumulator first (it only
        // needs the model and the usage), then the store (it takes the record).
        let consumer = std::thread::spawn(move || {
            while let Some(rec) = capture::next() {
                {
                    let mut u = consumer_usage.lock().unwrap_or_else(|e| e.into_inner());
                    u.record(&rec);
                }
                {
                    let mut s = consumer_store.lock().unwrap_or_else(|e| e.into_inner());
                    s.ingest(rec);
                }
            }
        });

        // The persister: writes the usage TSV every PERSIST_SECS (only when it
        // changed), checks the running flag every second so `stop` ends it
        // promptly, and saves once more on the way out.
        let persister = std::thread::spawn(move || {
            while running.load(Ordering::Relaxed) {
                for _ in 0..PERSIST_SECS {
                    if !running.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
                let mut u = persister_usage.lock().unwrap_or_else(|e| e.into_inner());
                u.save(false);
            }
            let mut u = persister_usage.lock().unwrap_or_else(|e| e.into_inner());
            u.save(true);
        });

        // The agent scanner: sweeps the claude-code and codex transcripts on a
        // timer, folding what they wrote into the store. Both CLIs talk TLS
        // straight to Anthropic / OpenAI, so los's proxy never sees them; this
        // is the only way to watch them (specs/monitoring.md). Bounded by the
        // running flag, so `stop` ends it within a second.
        let agent_store = self.store.clone();
        let agent_running = self.running.clone();
        let agents = std::thread::spawn(move || {
            let mut claude = claudecode::Scanner::new();
            let mut codex_scanner = codex::Scanner::new();
            while agent_running.load(Ordering::Relaxed) {
                for _ in 0..AGENT_SCAN_SECS {
                    if !agent_running.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
                if !agent_running.load(Ordering::Relaxed) {
                    break;
                }
                let mut store = agent_store.lock().unwrap_or_else(|e| e.into_inner());
                claude.scan(&mut store);
                codex_scanner.scan(&mut store);
            }
        });

        // The cleaner: sweeps finished chats for the auto-clean toggle (the
        // view's `c` key) on a timer, so a finished chat goes a minute after
        // its last chunk even when no new traffic arrives. Bounded by the
        // running flag, so `stop` ends it within a second.
        let cleaner_store = self.store.clone();
        let cleaner_running = self.running.clone();
        let cleaner = std::thread::spawn(move || {
            while cleaner_running.load(Ordering::Relaxed) {
                for _ in 0..CLEAN_SWEEP_SECS {
                    if !cleaner_running.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
                if !cleaner_running.load(Ordering::Relaxed) {
                    break;
                }
                let mut store = cleaner_store.lock().unwrap_or_else(|e| e.into_inner());
                store.auto_clean_sweep();
            }
        });

        let sweeper_store = self.store.clone();
        let sweeper_band = self.band.clone();
        let sweeper_named = self.auto_named.clone();
        let sweeper_running = self.running.clone();
        let sweeper = std::thread::spawn(move || {
            while sweeper_running.load(Ordering::Relaxed) {
                for _ in 0..NAMING_SWEEP_SECS {
                    if !sweeper_running.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
                if !sweeper_running.load(Ordering::Relaxed) {
                    break;
                }
                Self::naming_sweep(&sweeper_store, &sweeper_band, &sweeper_named);
            }
        });
        self.threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend([consumer, persister, agents, cleaner, sweeper]);
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        if !self.running.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.running.store(false, Ordering::Relaxed);
        // Unsubscribe wakes the consumer (its next `next` returns None) and
        // stops the proxy building tees.
        capture::unsubscribe();
        // All threads are bounded: the consumer ends on the None, the
        // timed threads within a second. Join them; a panicked thread is ignored
        // (the addon rule: a failure here never takes the daemon down).
        let mut threads = self.threads.lock().unwrap_or_else(|e| e.into_inner());
        for thread in threads.drain(..) {
            let _ = thread.join();
        }
        Ok(())
    }

    fn on_tick(&self, snap: &crate::daemon::Snapshot) {
        let mut band = self.band.lock().unwrap_or_else(|e| e.into_inner());
        band.tok_s = snap.tok_s;
        let start = snap.tok_s_history.len().saturating_sub(BAND_HISTORY);
        band.history = snap.tok_s_history[start..].to_vec();
        band.rows = snap
            .models
            .iter()
            .map(|m| BandRow {
                id: m.id.clone(),
                state: m.state.clone(),
                busy: m.slots.as_ref().map(|s| s.busy),
                total: m.slots.as_ref().map(|s| s.total),
                n_ctx: m.n_ctx,
            })
            .collect();
    }

    fn api(&self, req: &Value) -> Option<Value> {
        Some(self.api_reply(req))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The chat JSON carries what the sniff-shaped view draws: the chunk count
    /// and finish state for the meta card, one entry per output segment for
    /// the timeline pane.
    #[test]
    fn chat_json_carries_chunks_finish_and_segments() {
        let mut chat = Chat::new(
            "resp_1".into(),
            None,
            "Qwen4".into(),
            "los".into(),
            None,
            None,
        );
        chat.backend = Some("llama.cpp".into());
        let v = json!({"choices": [{"delta": {"content": "hi"}, "finish_reason": "stop"}]});
        chat.turns[0].apply_chunk(&v);
        let j = MonitoringAddon::chat_json(&chat);
        assert_eq!(j["chunks"], 1, "the chunk count: {j}");
        assert_eq!(j["finish"], "stop", "the finish state: {j}");
        let segs = j["turns"][0]["segments"].as_array().expect("segments");
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0]["kind"], "answer");
        assert_eq!(segs[0]["chars"], 2);
        assert!(segs[0]["secs"].is_number());
    }
}
