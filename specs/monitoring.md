# specs/monitoring.md — los monitoring (the ported sniff_llms)

The traffic monitor for the local LLM stack: every chat that passes through
los, its full content and tool calls, its search, and the usage dashboard —
one view inside the los TUI, opened with **^M**. This spec is the source of
truth; the code follows it.

Monitoring replaces the standalone ngrep-based TUI `sniff_llms`, which is
retired; nothing here depends on it.

## Why los, not ngrep

sniff_llms captured packets with `ngrep` because it sat beside the servers,
outside the request path. los IS the request path: its proxy on **:7080**
sees every local LLM request and response in plaintext — bodies, SSE streams,
usage objects, headers. Capturing there is strictly better than packet
capture for local traffic:

- no `ngrep`, no interface selection, no elevation (pkexec/sudo/CAP_NET_RAW);
- no packet framing, no reassembly heuristics — the proxy already has the
  whole request and the whole response;
- the resolved model is known (after `auto` rewriting), not guessed from the
  wire;
- one process, the los daemon, in line with the addon design (issue #5).

Cloud agents (Codex, Claude Code) talk TLS directly to OpenAI/Anthropic; the
proxy cannot see them. sniff_llms solved this by reading the agents' own
on-disk JSONL transcripts — that approach ports unchanged (the `agents/`
module below). ngrep is dropped entirely: it only ever served local plaintext
traffic, which the proxy now covers.

The sniff_llms llama.cpp poller (`/v1/models`, `/props`, `/slots`,
`/metrics`) is NOT ported: the los daemon already owns that knowledge in its
`Snapshot` (models, slots, tok/s, host stats). The monitoring view renders
those from the snapshot the control API already serves.

## Layout

```
llamacpp/los/
  addons/monitoring/
    mod.rs            MonitoringAddon: the HardwareAddon impl. Owns the
                      daemon side; start() spawns the threads, stop() joins
                      them. on_tick is unused (the addon runs on its own
                      cadence, like framework-rgb's animation thread).
    daemon/           the daemon side: NO ratatui, NO terminal, NO TUI types
      mod.rs
      capture.rs      the capture consumer: drains the channel the proxy
                      publishes on, feeds the store
      store.rs        the chat store: bounded chat list, ingestion,
                      continuation detection, close/clean/merge/rename
      usage.rs        the usage accumulator: (hour, model) -> counts, TSV
                      persistence, grain rollups (hour/day/week/month/forever)
      agents/
        mod.rs        the shared process scan (ps/lsof, unprivileged)
        claudecode.rs tail ~/.claude session files + project JSONL transcripts
        codex.rs      tail ~/.codex rollout JSONL transcripts
      namer.rs        AI chat naming (auto sweep + the R key) over an
                      OpenAI-compatible endpoint (default: los's own :7080,
                      model auto-small, only while it is loaded)
    domain/           the pure data model, ported from sniff_llms verbatim
                      where possible: NO ratatui, NO terminal, NO daemon types
      chat.rs         Chat (name, model, backend, server, thread, turns)
      turn.rs         Turn / ToolCall / SegKind (Thinking/Answer/Tool/Encrypted)
      flow.rs         Flow: one connection's request/response buffers
      wire.rs         HTTP framing, JSON shape detection, backend detection,
                      thread-id extraction — the parsing rules, unchanged
      http.rs         the minimal plain-HTTP/1.1 client (namer + agents)
      transcript.rs   plain-text rendering of a chat (stats + turn sections)
      rate.rs         Meter: tokens/sec windowed rate + sparkline history
      subagent.rs     subagent detection from tool names / briefs
      systemone.rs    llama.cpp /systemone body rewriting
      text.rs         elide / human_count / format_duration
      json.rs         Value accessors
    view/             the TUI side: ratatui only, NO daemon types
      mod.rs          the view entry: draw(app) + handle_key(ev), mounted by
                      src/tui.rs behind the same feature
      app.rs          the view state: selected chat, scroll, mode (chat/usage/
                      help/filter/palette), auto-clean, rects for hit-testing
      tabs.rs         chat tab operations (close/merge/group/dump/rename)
      filter.rs       the search filter state (multi-word AND, `!` negation)
      input.rs        key + mouse handling for the view
      ui.rs           layout + dispatch; header.rs, tab_bar.rs, body.rs,
                      timeline.rs, usage.rs, help.rs — the panes, ported
```

**The separation rule (hard):** `daemon/` and `domain/` never import ratatui
or any TUI type; `view/` never imports `daemon/` or `domain/` store types
directly. The view talks to the daemon ONLY through the control API
(`los.sock`), the same contract every `los <verb>` uses. The two sides meet
at the JSON boundary, so each can be read, tested, and changed alone: the
daemon side is unit-tested headless, the view side renders against fixture
data.

`domain/` is shared by both sides at compile time (the view renders domain
`Chat` values it fetched as JSON), but it stays pure: no threads, no sockets
except the http.rs client the namer and agents own.

## Data flow

```
proxy.rs (per-connection thread, :7080)
   │  capture::publish(record)          core, bounded queue, drop-newest
   ▼
core capture queue (src/capture.rs)    types defined in the CORE so the
   │                                    core never depends on the addon;
   │                                    publish() is a no-op when nobody
   │                                    subscribed (feature off / addon off)
   ▼
daemon/capture.rs (monitoring addon)
   │  domain wire parsing → Chat/Turn updates
   ▼
daemon/store.rs  ──────────────┐
daemon/usage.rs ───────────────┤  in-memory, mutex-guarded, capped
daemon/agents/* ───────────────┘
   │
   ▼  control API (los.sock): monitoring ops
view/ (in the `los` TUI process, polled ~1/s while open)
```

### Capture records (the proxy hook)

`src/capture.rs` (core) defines one record type and a publish function:

```rust
pub struct CaptureRecord {
    pub ts: u64,                 // unix seconds
    pub method: String,          // POST
    pub path: String,            // /v1/chat/completions
    pub model: String,           // the RESOLVED model (after auto rewrite)
    pub alias: Option<String>,   // what the client asked for (auto/tier/id)
    pub client_ip: String,       // the connection's peer IP (empty = unknown)
    pub redirect: String,        // the backend it was forwarded to (upstream,
                                 // remote peer, or cloud overflow base)
    pub status: u16,
    pub secs: f64,
    pub usage: Option<(u64, u64)>, // (completion, prompt) tokens
    pub request_body: Vec<u8>,   // the raw JSON request (capped)
    pub response_body: Vec<u8>,  // JSON, or the aggregated SSE text (capped)
}
```

The proxy tees the request body and the response (SSE chunks aggregated up to
a per-response cap) into the record and publishes it AFTER the reply is
written — the hot path never waits on the monitor. The queue is bounded
(256 records); on overflow the NEWEST record is dropped and a counter
bumped — the consumer fell behind, and the addon's store enforces its own
caps on what it keeps. `publish()` checks an atomic subscriber flag first:
with the addon off or the feature uncompiled, it is one predictable branch.
The queue itself is std-only (a mutex-guarded `VecDeque` + a condvar); one
consumer drains it with `next()`, which blocks while empty and returns
`None` once the addon unsubscribes — that `None` is the consumer's stop
signal.

Only chat-shaped requests are captured (`/v1/chat/completions`,
`/v1/completions`); control endpoints, leases, and the raw catch-all (where
`/systemone` lands) are skipped.

### The chat store

Ported from sniff_llms `app/ingest.rs` + `app/threading.rs`:

- one `Chat` per conversation: name, model, backend, server, thread id,
  parent, turns, the client IP that sent it, and the backend it was
  forwarded to; segments are Thinking / Answer / Tool / Encrypted;
- continuation detection: thread-id header, tool-call echo, history prefix —
  unchanged rules;
- bounded: at most `MAX_CHATS` chats (2000, sniff's flow cap) and a per-chat
  byte cap; the oldest finished chat is evicted past the cap;
- chats live in memory only. `d` (dump) writes a chat to
  `~/chat-id-<id>.log` on demand, as sniff did.

### The usage accumulator

Ported from sniff_llms `addons/usage.rs`, re-based:

- sniff parsed the router journal because it stood outside; los owns the
  data: every `CaptureRecord` carries `(completion, prompt)` usage and the
  resolved model, so the daemon accumulates `(hour, model) -> {requests,
  prompt, generated}` in memory as records arrive — no journal parsing on the
  hot path;
- persistence: TSV at `$XDG_STATE_HOME/los/monitoring/usage.tsv`
  (`hour\tmodel\trequests\tprompt\tgenerated`), written atomically every 30 s
  when changed and on stop — sniff's store format and rules unchanged, so the
  history survives the port (the old store is imported on first run);
- grains: hour / day / week / month / forever, rolled up at render time;
- retention: none (sniff's rule: the TSV accumulates forever).

Direct `:7070` traffic (bypassing los) is not counted. Documented
limitation; the router journal could be re-parsed as a second source later if
it ever matters.

### The agent tails (codex / claude code)

Ported from sniff_llms `addons/claudecode.rs` + `addons/codex.rs`, minus the
ngrep connection mapping:

- a background thread (500 ms cadence, like sniff's codex scan) finds the
  agent processes with `ps` (and `lsof` for open files where needed) —
  unprivileged;
- Claude Code: `~/.claude/sessions/<pid>.json` → project transcript
  `~/.claude/projects/<slug>/<sessionId>.jsonl`, tailed from the last 256 kB;
- Codex: `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`, tailed from the last
  256 kB; session labels from `~/.codex/session_index.jsonl`;
- real token counts when the transcript carries them (`token_usage_record`),
  estimated (50 bytes/token) when not; tabs without a readable transcript
  show byte counts only, as sniff's encrypted tabs did;
- parsed replies become `Chat`s in the same store, tagged with the agent
  backend, so search, tabs, and the dashboard cover them like any other.

### Naming (the R key)

The `R` key (and the `name` op) names one chat with the light tier's model
(`auto-small` = gemma-4-E2B). There is no automatic sweep: a chat keeps its
response id until the user presses `R` on it, or sets a name by hand with
`r`. The prompt asks for a 1-5 word name in the message's own language,
distinct from the other tabs' names (which it is given), and carries only the
first user message cut to a 3k-token budget. The budget is half the slot
context's safe share: the 4-chars-per-token estimate undercounts dense
content (code runs ~2 chars/token), and at the old 6k the prompt could exceed
the light model's 8192-token slot context, which the router refuses with a
400. The request asks the model to answer without thinking
(`chat_template_kwargs: enable_thinking=false`): a reasoning model left to
think spends the whole token budget on reasoning and returns no name. Naming
needs the light model to
be resident -- a tier never cold-loads -- so when it is not loaded the call
fails and the status line reports it. The request goes to an
OpenAI-compatible endpoint; default `http://127.0.0.1:7080`, model
`auto-small` -- los's own request path, marked with `X-Los-Namer` so the
proxy does not capture the call as a chat of its own. Env overrides:
`LOS_NAMER_URL` / `LOS_NAMER`.

## The control API (the view's only door)

New ops on the existing `los.sock` JSON contract (one request/reply per
line), all under the `monitoring` feature:

| op | reply |
| --- | --- |
| `{"op":"monitoring","what":"status"}` | `{enabled, chats, dropped_overflow, store_path}` |
| `{"op":"monitoring","what":"snapshot"}` | chat list metadata: id, name, model, backend, state, turn/segment counts, last-ts — enough for the tab bar and timeline |
| `{"op":"monitoring","what":"chat","id":N}` | the full chat: turns, segments (text, tool calls), transcript render |
| `{"op":"monitoring","what":"usage","grain":"hour\|day\|week\|month\|forever"}` | the rolled-up table |
| `{"op":"monitoring","do":"close\|clean\|merge\|group\|ungroup\|rename","id":N,...}` | mutations; the reply is the fresh snapshot |

The TUI polls `snapshot` (~1/s) and `chat` (on selection change) while the
monitoring view is open; nothing else changes.

## The view (inside the los TUI)

- **^M** opens the monitoring view (fullscreen, own key map); the ^P palette
  gains a "monitoring" entry — the palette lists every binding, house rule.
- **Ctrl-M vs Enter (resolved):** in a plain terminal Ctrl-M is the `\r` byte
  and crossterm reports it as plain `Enter` — the two are indistinguishable.
  crossterm 0.29 solves this with the Kitty keyboard protocol:
  `supports_keyboard_enhancement()` + `PushKeyboardEnhancementFlags`
  (`DISAMBIGUATE_ESCAPE_CODES`) makes the terminal send Ctrl-M as
  `Char('m')` with the CONTROL modifier. The herdr terminal (libghostty)
  supports the protocol, so this works on this box. The los TUI pushes the
  flags at startup when the monitoring feature is on, binds ^M as
  `Char('m')`+CONTROL, and pops them on exit; on a terminal without support
  the binding is not offered (the palette entry says why). Pushing the flags
  changes how every key is encoded, so the main view's keys are
  regression-checked with the flags on.
- **Esc closes the view and returns to the los main interface** — it never
  quits los from inside the view (sniff's `q`-at-root-quit becomes
  esc-back; `q` inside the view also just closes it).
- While open, the view owns the keys (the los main list is inert behind it):
  - chat view: `←/→` select chat · `↑/↓` scroll · `PgUp/PgDn` page ·
    `Home/End` top/follow · `n` next running · `x` close · `X` clean
    finished · `m` merge into left · `g` group · `u` ungroup · `t` toggle
    request sections · `d` dump to file · `o` open transcript in editor ·
    `c` toggle auto-clean · `r` rename · `R` AI-name · `?` help
  - search: `/` opens the filter prompt; case-insensitive, multi-word AND,
    `!word` excludes (sniff's rules unchanged); navigation works on the
    visible chats only while filtered
  - usage dashboard: `^S` toggles it (the old Shift+S is gone; `Esc`/`q`
    back to the chat view); period tabs, model column, per-period bars —
    sniff's stats view unchanged. `^S` works from the monitoring view and
    from the los root (it opens the dashboard there)
  - mouse: click tab / timeline row / header, wheel scrolls — as sniff
- Origin icons: each tab prefixes its chat name with `⌂` when the client IP
  is local (loopback or a private network) and `◦` when it is remote; no icon
  when no IP was captured (agent transcripts). The detail card shows the
  client IP and the backend the request was redirected to, under Backend.
- The view is ONE module mounted by `src/tui.rs` behind the feature; the los
  main view's keys must not regress (see "Ctrl-M vs Enter" above for the
  encoding check).

## Caps, privacy, degradation

- capture queue bounded (256 records, drop-newest + counter);
- per-response capture cap (1 MiB aggregated SSE); per-chat byte cap;
  `MAX_CHATS` 2000;
- chat content is MEMORY-ONLY in the daemon (the usage TSV is the only
  persisted artifact; dumps are explicit `d` presses);
- the addon degrades silently, the addon rule: a missing `ps`/`lsof`, a
  missing `~/.claude`, a full channel — logged at most once a minute, never
  a panic, never the daemon down;
- `los addon monitoring off` stops the threads and stops the capture
  subscription; the prefs file persists the choice (the standard addon rule).

## Packaging

- `Cargo.toml`: feature `monitoring = []`. No new dependencies: ratatui
  0.30, serde, serde_json, libc are already the los core list; sniff's
  crossterm comes bundled with ratatui.
- monitoring needs NO hardware, so unlike framework-rgb it is not conditional
  on a tool on PATH: `setup.sh` and `los.sh` turn the feature on UNCONDITIONALLY
  (`--features monitoring`), every box gets it.
- `addons/README.md` gains the monitoring section (the contributor guide).
- CLI: `los addon monitoring on|off` and `los addons` list it like any addon.

## Testing

- sniff_llms's spec suite (`main_spec.rs`, 139 tests) ports with the code:
  domain tests (wire parsing, usage merge, transcript render, threading) land
  in `domain/` and `daemon/`; the UI-render tests land in `view/` against
  fixture chats;
- new: the capture-queue contract (bounded, drop-newest, no-op without a
  subscriber, unsubscribe wakes a waiting consumer) and the proxy tee (a
  chat request produces one record; a refused body produces none);
- `cargo test --features monitoring` is the gate; the core build
  (`cargo build --release`, no features) must stay dependency-free.

## Phases

- P0 this spec.
- P1 port `domain/` + its tests (pure, no los types yet).
- P2 the daemon side: capture channel in the core, proxy tee, store, usage,
  agents, addon registration.
- P3 the control-API ops + `los monitoring` CLI smoke.
- P4 the view: ^M, the panes, search, the usage dashboard.
- P5 packaging (feature wiring, setup.sh/los.sh, README) and the sniff_llms
  retirement (last, cleanup only).