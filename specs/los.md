# specs/los.md — los (llamacpp OS)

The control system for the local llama.cpp router: one Rust binary, one daemon in
the background, one TUI in the foreground. This spec is the source of truth; the
code follows it, and changes to the system start here.

**los stands for llama.cpp OS** — the small operating layer around the router:
it decides what becomes resident, remembers what was resident, brings it back
when the router restarts, and shows the whole picture.

## Layout

```
llamacpp/los/
  Cargo.toml
  build.rs       the version stamp: crate version + git describe + build time
  addons/        the addons (feature-gated): README.md is the contributor
                 guide; one folder per addon (framework-rgb/, echo/,
                 monitoring/), each compiled into the daemon behind its
                 feature -- see "Addons" below
  src/
    main.rs      CLI dispatch + the version constants
    config.rs    every knob and path, one decision each
    http.rs      minimal HTTP/1.1 client (loopback, no TLS), plus the streaming
                 GET the SSE subscription holds open
    router.rs    the router's surface: /v1/models, /models/load, /models/unload,
                 /slots?autoload=false, wait-loaded polling, weights-on-disk,
                 the per-slot context rule the routing policy shares
    metrics.rs   the router's /metrics?model=<id>: the cumulative token
                 counters behind the TUI's tok/s readout
    mem.rs       system RAM swap (/proc/meminfo, `sysctl vm.swapusage`) --
                 the data source behind the swap warning
    hoststats.rs the box stats the addons render: CPU, RAM, disk, network,
                 temperature (/proc, /sys), one Sampler the tick advances
    gpu.rs       amdgpu sysfs (GTT, temp, busy %), per-model resident GTT via
                 fdinfo, the router process's start time, ini sections
    tts.rs       the Kokoro TTS daemon over its unix socket
    state.rs     the two intent files: resident snapshot, measured footprints
    restore.rs   startup-profile parse + the greedy replay planner
    api.rs       the control API: unix socket, one JSON request/reply per line
    herdr.rs     herdr CLI: tab label, sidebar tokens, agent registration
    addons.rs    the HardwareAddon trait + the registry (feature-gated)
    daemon.rs    the event loop and every background job; the dispatch table
    proxy.rs     the request path (:7080): `auto` + the tiers, the slot leases,
                 the request log -- the old node autorouter, in the daemon
    cli.rs       the client verbs (los load, los drain, ...)
    fmt.rs       the model-id shortening the CLI and the herdr reporter share
    serve.rs     los serve: the router in the foreground (dev tool)
    tui.rs       the ratatui TUI
  los.sh               the entry-point wrapper, installed as ~/.local/bin/los
  los.service            systemd --user unit template (Linux)
  com.zeachco.los.plist  launchd agent template (macOS)
  setup.sh               build + install, called by the shared profile on every box
```

Dependencies, on purpose: `serde`, `serde_json`, `ratatui` (with crossterm),
`libc`. No HTTP framework, no async runtime — the router is loopback HTTP and
the whole tick is a handful of small requests.

## Commands

| Command | What it does |
| --- | --- |
| `los` | The TUI. Draws in place, in whatever pane it was typed — inside herdr the pane claims the `resources` agent (see [The TUI](#the-tui)). The installed `los` is a wrapper: it runs the binary built from source, rebuilding first when the sources changed (see [Install and update](#install-and-update)). |
| `los daemon` | The background process. Installed as `los.service` (systemd --user) / `com.zeachco.los` (launchd). Watches the router AND serves the request path on :7080 (see [The request path](#the-request-path-7080)). |
| `los status` | The resources view. `--line`: the plain one-liner for herdr's tab bar. `--once`: render once. `--wait`: block on a keypress (herdr popup). |
| `los models` | Model ids, one per line. `--resident` (loaded/loading/sleeping), `--loaded` (safe to probe /slots with), `--status` (`id<TAB>state`). The replacement for `_los_model_ids`. |
| `los load <model>` | Load and wait until the model reports loaded. When the load does not fit in the free GTT, propose unloading the loaded models that would free the room (idle first, biggest pin first; a generating model joins only when the idle ones do not cover the shortfall, flagged), then unload and retry. `--yes` skips the prompt (scripts); a non-terminal without it refuses instead of unloading silently. The local router only — an override names a remote one whose GTT this box cannot read. No args: list what the router has. |
| `los unload <model>` | Unload one model, keeping the router up. |
| `los delete <model>` | Delete a model's files from disk (frees space): unload first when resident, delete the files the card's `--model` names (whole model directory, shard siblings, or the single file), remove the model's section from the preset ini (the router serves every section even without a file), then rescan the router's list. The TUI's enter menu offers the same behind a confirmation. |
| `los drain [--idle]` | Unload everything resident / everything not generating (+ Kokoro when idle). |
| `los check` | The preset ini's sections vs the router's live ids. Dead section: fails. Sectionless model: informational. |
| `los stop` | Stop the router unit. The los daemon keeps running by design: it records the intent and replays the resident set when the router comes back. |
| `los start` | Start the router unit and wait until it answers; the replay then brings the resident models back on its own. |
| `los restart` | Restart the router unit, reachable or not; waits for it to answer. |
| `los snapshot` | Record the resident ids right now. |
| `los tts [status\|load\|unload\|speak TEXT]` | The resident Kokoro TTS. |
| `los serve [args]` | Run the router in the FOREGROUND (the old `los-server`), for dev runs on another port/build. |
| `los herdr startup` | The herdr plugin's once-per-session hook: open the monitoring tab unless a `resources` agent exists. |
| `los addons` | The compiled-in addons and their state (on/off). |
| `los addon <name> on\|off` | Enable or disable one addon (the TUI's ^P command palette opens the same toggles; the state persists across daemon restarts). |
| `los monitoring [status\|snapshot\|usage]` | Read the monitoring addon's live store over the control socket: capture state + chat count, the chat list, or the usage rows (see [Addons](#addons)). |
| `los huggingface [search <query>\|details <repo>\|download <repo>\|job\|cancel]` | The huggingface addon's control surface: search HuggingFace for GGUF repos, show the recommended context details, download the picked quant into the router's directory and register it (specs/huggingface.md). The TUI's model filter (more than 3 characters) is the interactive path. |
| `los remotes` | The federated los boxes and what the daemon last saw (status, models, free GTT). `los remote list` is the same. See [Remote los](#remote-los-federation). |
| `los remote add <url> [name]` | Add a federated box to `remotes.json`. The url is `http://` on the LAN; the name defaults to the host. |
| `los remote remove <name>` | Remove a federated box, and any serve-from pin that named it. |
| `los remote test <name\|url>` | Poll a box's `/v1/peers` now and report what it serves. |
| `los serve-from [<model> [<server> \| --clear]]` | Pin a model id to the box that serves it (the collision choice). No args: list the pins. |

Client behavior: every verb asks the daemon first (one process drives the box,
one load gate). When the daemon is not there, the read-only verbs and
load/unload/drain fall back to talking to the router directly, so a shell
helper never dies because a daemon did.

## The daemon

One process, event-driven. It no longer gathers blindly on a timer:

- **SSE subscription** — one open `GET /models/sse` (the router broadcasts
  `status_change`, `model_status`, `model_memory`, `model_remove` and the
  download events in router mode). Every frame wakes the loop: a model loading,
  unloading, sleeping or evicted is observed the moment it happens. The
  connection reconnects with backoff on a drop, and a reconnect wakes the loop
  too (the router may have restarted while the feed was down).
- **Slots poll** — every 1 s, `/slots?autoload=false` for the models the last
  gather found loaded: the one thing SSE does not cover (a request starting or
  finishing moves the TUI's bars within a second). A slot that flipped forces a
  full gather right away.
- **Heartbeat** — the full gather (model list, GPU, TTS, metrics, the measured
  cache, the snapshot file, the replay checks, herdr) also runs on its own
  every `LOS_HEARTBEAT` (default 10 s), so a quiet box still converges.

The full gather probes `/v1/models`, the GPU sysfs and the Kokoro socket
together, then `/slots?autoload=false` for every model that reports `loaded`,
also together. A `/slots` probe on a sleeping model would RELOAD its weights,
so sleeping models are never probed. Resident GTT comes from the child's fdinfo
(amdgpu pins GPU memory outside RSS), in one `/proc` pass.

On every full gather:

1. **Measured footprints** — every model seen resident records the bytes it
   pinned into the cache file. Never estimated: KV cost per token is
   arch-specific and a wrong guess is what OOMs the box.
2. **Speed** — the cumulative `tokens_predicted_total` counters of the loaded
   models (`/metrics?model=<id>`, which the router proxies to the child), diffed
   against the previous sample: the TUI's tok/s. Only reported when the loaded
   id set is unchanged (a model coming or going moves the sum by its whole
   lifetime count). The router must run with `--metrics` (the Arch unit does;
   the flag propagates to every child); without it the readout stays hidden.
3. **Resident snapshot** — when the router answered and the resident set
   (loaded/loading/sleeping) changed, write it. A router that does not ANSWER
   is not a router that was drained: an unreachable router never writes.
4. **Replay** — when the router comes up with nothing resident, load the
   startup profile, then the snapshot ids the profile does not list. See
   [Replay](#replay-the-resident-set).
5. **herdr** — rename every tab labelled `los` to `los - <busy>/<total> slots`
   (only when the label changed) and feed the sidebar tokens (`$res`,
   `$m1..$m10`) to the pane registered as the `resources` agent. Best-effort:
   no herdr binary or no session, no work.
6. **Serve** — the control API answers `status` from the latest snapshot, with
   the live ops and speed merged in (ops change on the API threads, between
   gathers).
7. **Warnings** — one minute of swap samples is kept (the daemon's own
   history); a swap usage that is RISING within the window becomes an entry in
   the snapshot's `warnings[]`, shown in the TUI strip and `los status`. See
   [Warnings](#warnings).

### Operations in flight

Loads, unloads and the router restart that go through the control API are
recorded (model, phase, start time) while they run, and every `status` reply
carries them. A `los load` started from any shell therefore shows up as a
transient row state in the TUI, next to the TUI's own.

### Replay (the resident set)

The router runs `--no-models-autoload` and is the largest memory holder on the
box, so it is the cgroup systemd-oomd picks under pressure; it comes back EMPTY
and every client gets 400 until a human loads by hand. The replay closes that
gap. It is deliberately NOT autoload:

- **What comes back, in order:** the startup profile
  (`llamacpp/archlinux/startup-profile.ini`, the roles thinking/classifier/summary),
  then the snapshot ids the profile does not list.
- **The gate:** greedy in recorded order, each load gated on free amdgpu GTT:
  the measured footprint if known, else the weights on disk (shards summed),
  plus `LOS_RESTORE_HEADROOM_GIB` (default 16) kept for the desktop. A model
  that does not fit is skipped with a log line. A FAILED load stops the whole
  replay — the cause is almost always memory, so the rest would fail too.
- **Triggers** (one meaning: "it restarted or we just arrived"):
  1. the router process's start time changed (Linux, `/proc/<pid>/stat`),
  2. the router was unreachable last tick and answers now,
  3. the daemon's first tick and the router already answers (a reboot brings
     both up together).
- **Guards:** never while anything is resident (someone got there first); never
  while a replay is running (the snapshot file must not record the deliberately
  empty router mid-replay); `LOS_RESTORE=0` opts out.
- **Drain interaction:** a drain empties the snapshot (the profile comes back on
  the next router start anyway). A daemon restart right after a drain replays
  the profile only — accepted, and the only divergence from the old
  wants=llama-router-restore hook.

### The load gate

A marked batch may load `LOS_LOAD_PARALLEL` (default 4) models at once. Each
model is its own llama-server child, so the router parallelizes loads whether we
do or not; the gate only bounds how many tens-of-GiB pulls race each other for
RAM and disk. Loads requested through the API wait on the gate; unloads do not.

## Addons

Hardware feedback -- the Framework keyboard-LED ring -- and traffic
monitoring are both **addons**: feature-gated modules inside the los crate,
in their own folder
(`llamacpp/los/addons/<name>/`), registered in `src/addons.rs`. The daemon
calls `start()` once before its loop, then `on_tick(&snapshot)` after every
full gather; the addon renders the box from that snapshot and never polls the
router itself. One daemon polls the router; the hardware output reads stats
already collected in-process (issue #5, which absorbed the old
`framework-rgb@<user>` root daemon -- see "What it replaced").

- **Compilation strategy (the open decision in issue #5, resolved):**
  feature-gated modules inside the los crate, not subprocess crates. Each
  addon's code lives in `addons/<name>/` and is included via `#[path]` behind
  `#[cfg(feature = ...)]`. The core builds with zero addon dependencies; a box
  without the addon's hardware never compiles the code -- `setup.sh` turns the
  feature on only when the hardware tool is on PATH, and `los.sh`'s rebuild
  follows the same rule. The alternative (addon crates spawned as subprocesses
  fed by a socket) would reintroduce the second process and the second poller
  this layer exists to remove.
- **The snapshot is the contract.** `on_tick` receives the daemon's own
  `Snapshot` (documented field by field in `addons/README.md`), extended with
  `host` -- the box stats (CPU, RAM, disk, network, temperature) the daemon's
  sampler (`src/hoststats.rs`, ported from the old root daemon) fills on every
  gather. The rules the snapshot carries are inherited, not reimplemented:
  `/slots` only for loaded models, **a sleeping model never probed** (a probe
  would RELOAD its weights). The old root daemon polled every 2 s regardless
  and kept every model awake for 30 days of journal; the addon path cannot.
- **Privileges:** the daemon runs as the user; the keyboard-LED write needs
  root. The addon writes through `los-rgb-helper`, a tiny root-owned binary
  (stdin: validated `0xRRGGBB` colors; one exec of `framework_tool`, then
  exit) invoked with `sudo -n` under an exact sudoers NOPASSWD rule installed
  by `setup.sh`. `setup.sh` retires the old root daemon
  (`framework-rgb@<user>.service`, `/usr/local/bin/framework-rgb`) when it
  finds it installed. Devices that do NOT need root (serial LCD, I2C, network
  panel) should write their device file as the user and skip the helper --
  see `addons/README.md` "Privileges".
- **Degradation is silent:** router down renders the down state (the ring
  shows solid red), a missing helper or a failed write is logged at most once
  a minute, and no addon failure ever takes the daemon down.
- **Runtime enable/disable:** build-time features decide what is compiled in;
  the daemon decides what is running. The TUI's plugins popup (**^P**) and
  `los addons` / `los addon <name> on|off` toggle individual addons: the
  daemon keeps a disabled set (persisted, see "State files"), skips disabled
  addons in `on_tick`, calls `stop()` on disable (the addon halts its threads
  and leaves the device in its off state -- the ring shows white at the lowest
  intensity) and `start()` again on enable. A disable survives a daemon
  restart. See `addons/README.md` "Runtime enable/disable".
- **Monitoring (the traffic view):** the `monitoring` addon is the ported
  `sniff_llms` -- every chat through the request path (:7080), its full
  content and tool calls, search, agent transcripts (claude-code / codex are
  tailed from their transcript directories, since those CLIs talk TLS
  straight to their providers), AI naming, and a usage dashboard with
  period/model filters. It compiles unconditionally (no hardware dependency);
  the TUI opens it fullscreen with **^M** (^P lists it too), `esc` returns to
  the main view. Design record: `specs/monitoring.md`; contributor guide:
  `addons/README.md` "monitoring". Chats are memory-only; the usage TSV
  (`.../los/monitoring/usage.tsv`, imported from the old sniff store on first
  run) is the one persisted artifact. Usage counting runs with the daemon,
  whether or not anyone has the view open.
- **HuggingFace (the GGUF search):** the `huggingface` addon
  (specs/huggingface.md) searches HuggingFace when the TUI's model-list
  filter has more than 3 characters, shows the repo's recommended context
  details (`gguf.context_length`, architecture) and downloads the picked
  quant with its projector into the router's directory, writing the
  `[id]` preset section, the `.provenance` rows and the fetch-recipe line.
  It compiles by default, shells out to `curl` (no TLS client in the crate),
  and degrades to an error when offline or without `curl`. The per-model
  configuration is a preset chosen from a resources-aware advisor
  (`src/model_presets/`, specs/model-presets.md): the download popup and the
  enter menu's "configure preset" offer the configurations that fit the box.
- **Testing without the hardware:** `LOS_RGB_DRY_RUN=1` prints the frames to
  the journal instead of writing them; the `echo` addon (feature `echo`) logs
  one snapshot line per change with no device at all. The pattern logic is
  pure and unit-tested.

`addons/README.md` is the contributor guide: the snapshot field by field, the
trait, how to register a new addon, the privilege model, and the two worked
examples (the framework-rgb port and the minimal echo addon).

## The control API

Unix socket: `$XDG_RUNTIME_DIR/los.sock`, else `/tmp/los-<uid>.sock`, else
`$LOS_SOCKET`. One JSON request per line, one JSON reply per line, mode 0600.

```jsonc
{"op":"ping"}                                    -> {"ok":true}
{"op":"status"}                                  -> {"ok":true,"snapshot":{...}}
{"op":"load","model":"<id>"}                     -> {"ok":true,"state":"loaded"}   // waits, gated
{"op":"unload","model":"<id>"}                   -> {"ok":true}
{"op":"delete","model":"<id>"}                   -> {"ok":true,"freed":N}           // files + ini section + rescan
{"op":"drain"}                                   -> {"ok":true,"drained":N}
{"op":"drain-idle"}                              -> {"ok":true,"drained":N}
{"op":"restart"}                                 -> {"ok":true}                    // waits for :7070
{"op":"router-stop"}                             -> {"ok":true}                    // systemctl --user stop / launchctl bootout
{"op":"router-start"}                            -> {"ok":true}                    // waits for :7070
{"op":"snapshot"}                                -> {"ok":true,"resident":[...]}
{"op":"tts","action":"status|load|unload"}       -> {"ok":true,"tts":{...}}
{"op":"check"}                                   -> {"ok":true,"dead":[],"sectionless":[]}
{"op":"addons"}                                  -> {"ok":true,"addons":[{"name","enabled"}]}
{"op":"addon","name":"<id>","enable":true|false} -> {"ok":true}   // starts/stops one addon, persists
```

Errors are `{"ok":false,"error":"..."}`; a refused op (unload of a busy model,
a load that timed out) is an error reply, not a socket failure.

The snapshot object: `ts`, `router_url`, `router_up`, `models[]` (`id`, `state`,
`args`, `preset`, `n_ctx`, `meta_size`, `slots{total,busy,cached}`, `gtt`,
`bytes`), `gpu{temp_c,busy_pct,gtt_used,gtt_total}`, `tts`, `free_gtt`,
`measured{id:bytes}`, `ops[]{model,phase,started}` (loads/unloads/restarts in
flight, from any client), `tok_s` (generation speed, null without `--metrics`),
`warnings[]` (see [Warnings](#warnings)), `remotes[]` (`name`, `url`,
`status`, `models[]`, `free_gtt`, `last_poll` -- the federated boxes, see
[Remote los](#remote-los-federation)).

## State files

| Path | Written by | Read by | What |
| --- | --- | --- | --- |
| `${XDG_STATE_HOME:-~/.local/state}/los/resident` | daemon (snapshot), `los snapshot` | the replay | the resident ids |
| `${XDG_CACHE_HOME:-~/.cache}/los/resident.tsv` | daemon (measured) | the replay, the TUI's fit verdict, **pi's llamacpp-discover.ts** | id → bytes pinned as GTT |
| `${XDG_STATE_HOME:-~/.local/state}/los/addons.json` | the daemon (addon toggles) | the daemon at startup | the disabled addon names (`LOS_ADDON_PREFS` overrides) |
| `${XDG_STATE_HOME:-~/.local/state}/los/monitoring/usage.tsv` | the daemon (monitoring addon, every 30 s when changed) | the monitoring addon, `los monitoring usage` | hour x model usage totals (requests, prompt, generated); imports the retired sniff store on first run |

All writes are atomic (tmp + rename). The cache path is part of the interface:
the pi extension reads it for its memory gate.

`remotes.json` (`$XDG_CONFIG_HOME/los/remotes.json`) is config, not state: it
lists the federated boxes (see [Remote los](#remote-los-federation)). Like the
overrides file it is written atomically and re-read by the daemon.

## Remote los (federation)

One los box can serve the models of other boxes as its own. A **hub** keeps a
list of **remotes** (other los boxes on the LAN), polls each one's `GET
/v1/peers`, and merges their model lists with its own into one pool. A request
to the hub's `:7080` resolves to a serving box: a local model takes today's
path, byte for byte; a remote model is forwarded, body unchanged, to that box's
`:7080` and streamed back. `GET /v1/models` on the hub appends one concrete
card per pooled model after the alias cards, each carrying a `peer` field (null
for a local model, the server's name for a remote one), so a harness pointing
its base URL at the hub sees one list.

- **The remote list.** `$XDG_CONFIG_HOME/los/remotes.json` -- config, not state:
  `{"remotes": [{"url": "http://host:7080", "name": "strix", "enabled": true}]}`.
  `url` is required and `http://` only (no TLS on the LAN, by design); `name`
  defaults to the URL's host; `enabled` defaults to true. `los remote add <url>
  [name]`, `los remote remove <name>` and `los remote test <name|url>` edit it;
  `los remotes` lists the boxes and what the daemon last saw. `LOS_REMOTES` (a
  comma-separated list of URLs) overrides the file -- the quick path for tests
  and scripts.
- **Polling.** The daemon polls every remote's `/v1/peers` on each heartbeat. A
  box that stops answering is marked `down`; one without `/v1/peers` (an older
  los) is marked `unsupported` and skipped. The hub never fails because one box
  is old or gone -- its models simply leave the pool.
- **Collision: serve-from.** When two boxes list the same id, the serve-from pin
  chooses the server. It lives in the overrides file (`serve_from: { "<id>":
  "<server>" }`), re-read on every request, no restart. The default is
  local-wins. `los serve-from <model> <server>` sets it, `los serve-from <model>
  --clear` removes it, `los serve-from` lists the pins.
- **Requests.** `auto` and the tiers (`auto-fast`, `auto-smart`, `auto-small`)
  resolve across the whole pool; a tier member may live on a remote box. Tiers
  still never load. A concrete remote model that is not loaded is loaded on its
  box -- the hub forwards `POST /models/load` there and waits -- then served.
  `los load` / `los unload` of a remote id forward the same way: the serving box
  decides, the hub never loads for it and holds no files for it.
- **Session affinity.** A tier request that carries a session header
  (`x-session-affinity`, which pi sends, else `x-session-id`) stays on the box
  its turns first landed on, while that box still serves a resident member. This
  keeps a conversation's KV cache warm on one machine instead of bouncing between
  boxes. The hub keeps an in-memory session-to-box map (an LRU, capped); it is a
  warm-cache preference, not a promise -- when the mapped box is down or no
  longer serves the target, the request re-routes as usual. A request with no
  session header has no affinity and behaves exactly as before, and affinity never
  overrides a serve-from pin. The session headers ride to the serving box, so its
  own router can do local slot affinity for the session too.
- **No TLS, no auth, by design.** The servers are on the local network. Do not
  expose a remote's `:7080` to the internet.

## The TUI

`los` with no args. ratatui, live off the daemon's `status` every second
(direct router read when the daemon is down, marked as such). The refresh is
event-driven at the daemon end (SSE + slots poll), so a slot taken or freed, a
model loaded or unloaded, shows up within a second without the TUI asking.

- **Header:** GPU free/total GTT (green > 16 GiB, yellow > 8, red below), temp,
  gpu %, the overall slot bar (`█` busy, `▒` free but holding a cached context,
  `░` free) with the busy/total count, the generation speed (`12.3 tok/s`,
  hidden without `--metrics` or while nothing generates), the loaded list. This
  replaces the nvtop pane the fzf menu used to split off — the GPU story lives
  in the TUI now.
- **Rows:** one per model plus the Kokoro row, sorted busy-first, then loaded
  idle, sleeping, unloaded (fits first). Prefix: the model's slot bar
  (`█`/`▒`/`░`, capped at 16 cells) with the busy/total count, coloured (green
  idle, yellow partial, red maxed). State badge — and while an operation is in
  flight (from the TUI or any shell, via the daemon's op list) the badge shows
  the transient phase with its elapsed time: `loading 12s`, `unloading 3s`; the
  router's own `loading` state (the replay, a manual POST) shows `loading…`.
  Size: GTT when resident, on-disk otherwise. The selected row is the only one
  with a filled background (bold, grey block, `▶` in the marks column); marked
  rows keep only their `»`, so the two cues never look alike.
- **Preview:** everything the fzf preview carried: router, state, the
  autorouter roles, weights,
  resident GTT, the measured need against free GTT (fits / does NOT fit —
  and when it does not fit and loaded models could free the room, a note
  that the enter menu offers "unload and load"), params, context over slots, KV pool layout (unified + per-slot cap / split),
  cache types, offload, slots generating/cached, model path, the preset
  section, the asleep note.
- **Warnings:** a reserved two-line strip above the footer. The swap detector
  fills it today (see [Warnings](#warnings)); the rest are planned. It says
  `none` when nothing fired. The layout is final; the detectors come one at a
  time. `los status` shows the same warnings in its box view.
- **Keys:** every printable character filters as you type (backspace edits;
  the list title shows the active filter), `↑/↓` move, Home/End top/bottom,
  `tab` mark, `enter` opens the selected model's action menu or toggles the
  marked batch (every mark, even the ones a filter hides), `^D` drain idle,
  `^R` restart the router, `^U` restart the los daemon, `^Q`/`^C` quit,
  `esc` clears the filter/marks and then quits. Marks are keyed by model id
  and survive refreshes.
- **Command palette (`^P`):** the vscode-style command list — every command
  the TUI has, with its key shorthand, in one popup. Type to filter, `↑/↓`
  move, `enter` runs. It replaced the old F1 help: every binding is
  discoverable from here. Entries: stop the router, start the router
  (`los stop`/`los start` behind the scenes), restart the router (`^R`),
  drain idle (`^D`), restart the los daemon (`^U`), plugins (the addons
  popup), monitoring (the ^M traffic view), quit (`esc`/`^C`/`^Q`). There is
  no F1 binding any more.
- **Action menu (`enter` on a row):** load or unload, plus three autorouter
  actions for a model row — "set as the auto default", "auto-load on/off",
  "in/out of auto-lama" — plus "delete files", which frees the model's disk
  space. When the selected model's load does not fit in the free GTT, the menu
  also offers "unload N models and load": the plan (`router::load_plan`)
  unloads idle models first, biggest pin first, and a generating model joins
  only when the idle ones do not cover the shortfall. It sits behind the
  confirmation popup — what gets unloaded and what it frees, what stays
  loaded, generating models flagged — and runs the unloads before the load
  through the same batch path a marked swap uses. The three autorouter actions write the autorouter's overrides file
  (`$XDG_CONFIG_HOME/autorouter/overrides.json`, `AUTOROUTER_OVERRIDES` wins);
  the autorouter re-reads it within ~2 s, no restart. The preview shows the
  model's current autorouter roles.
- **Delete (the enter menu's "delete files"):** behind a confirmation popup
  (what goes, the path, the bytes it frees; enter deletes, esc keeps). The
  daemon op unloads the model first when resident (a generating model is
  refused), deletes the files the card's `--model` names — the whole model
  directory when the id names it, the shard siblings, or the single file —
  removes the model's section from the preset ini (the router lists every
  section even without a file, so the section must go or the id stays served),
  drops the id from the resident snapshot, the measured cache and the
  autorouter overrides, and rescans the router's list. A model downloaded
  again from the HuggingFace search gets its preset section back.
- **Batch semantics:** unloads run BEFORE loads, always — marking "unload GLM"
  and "load qwen3.8" together is a swap, and it only fits if the memory is
  freed before the load is attempted (the OOM of 2026-09-09). Loads go in
  rounds of `LOS_LOAD_PARALLEL`; a failed load stops the batch.
- **herdr:** the TUI draws in place, in whatever pane it was typed — no tab
  handover. Inside herdr the pane claims the `resources` agent (the daemon
  feeds the sidebar tokens there): unconditionally for the plugin tab's copy
  (`LOS_TAB=1` marks it), and for an in-place run only when no agent holds
  that label yet, so a pane running another agent never loses its label.

## Warnings

The TUI reserves space for a warnings strip above the footer; the daemon fills
it on every full gather, and `los status` shows the same entries. The layout is
final; the detectors come one at a time.

### Implemented

1. **Swap usage** (`mem.rs`) — the box's swap usage RISING within the last
   minute (256 MiB over `WINDOW_SECS`, default 60 s): the "using RAM instead
   of GTT" warning this box's OOM history calls for. A large static footprint
   never fires — only the rise within the window counts, so idle churn and a
   footprint carried for days stay quiet. Source: `/proc/meminfo` SwapFree
   (Linux), `sysctl vm.swapusage` (macOS). The samples are the daemon's own
   history, so the TUI's direct-read fallback (daemon down) shows no warnings.

### Planned

1. **Slot contention** — requests waiting on full slots. Open question: the
   data source (`/metrics` has no deferred-request counter per model; the
   router journal does). Investigate before implementing.
2. **KV-cache fights** — a model's KV pool saturating against
   `--kv-unified-per-slot` / cached-token pressure. Source: the `model_memory`
   SSE events and the slot payloads.
3. **Mid-session evictions** — a model evicted while a session held it
   (make_room). Source: the `model_memory` / `status_change` SSE events.

## The request path (:7080)

The daemon doubles as the HTTP front for every request -- the old node
autorouter's job, moved into the daemon so one process owns routing, leases and
the request log (the 2026-12-18 reversal of the "usage-logging reverse proxy"
rejection below; the contract the node version shipped is pinned, endpoint for
endpoint, by llamacpp/los/tests/autorouter/, which spawns this binary against a
fake upstream).

`proxy.rs` binds :7080 (`AUTOROUTER_HOST` / `AUTOROUTER_PORT`, 0 turns it off)
in the daemon's own thread; a port it cannot bind costs the request path only,
the daemon keeps watching the router. `AUTOROUTER_HOST` defaults to loopback;
the Linux unit sets `::` (dual-stack) so remote clients reach the alias as
`ai.local:7080` (see docs/network-serving.md). One thread per connection, no framework:
responses stream chunk by chunk, never buffered whole.

- **`auto` resolution** -- the candidates are the router's chat cards (an
  architecture with output modalities, none "decisions") that are not Gemma,
  not auto-load-off (`excluded` in the overrides file), and resident (loaded or
  sleeping). The main model (the overrides' `default`, else `AUTOROUTER_MAIN`)
  and the fast sibling (`AUTOROUTER_FAST`) decide while both are resident, on
  free GTT against `AUTOROUTER_SWITCH_GIB`; else the largest-context resident;
  else the effective default is loaded and waited for (120 s). The overrides
  file is re-read on every decision, so a los-TUI edit lands on the next
  request.
- **The auto-\* tiers** -- `auto-small` / `auto-fast` / `auto-smart` (or
  `AUTOROUTER_TIER_<NAME>`): the first member that is resident, minus the
  `unlisted` overrides. A tier never loads: with no member resident the request
  fails 503 `tier_empty`, naming the members to load by hand.
- **Chat completions** -- `auto` and the tiers resolve to a concrete model,
  the body's `model` field is rewritten, the response is streamed back with the
  `model` field rewritten to the alias (SSE line by line, JSON whole), and
  `x-autorouter-target` carries the model that answered. Concrete ids pass
  through untouched; unknown ids are refused 404.
- **Every request is logged** -- one line per request in the daemon's journal:
  `req: POST /v1/chat/completions auto->Qwen4-35B-A3B-Q4_K_M 200 512tok/24pr 2.7s`.
  Token counts come from the response's usage object when it carries one.
- **The slot arbiter** -- the leases, unchanged in shape: `GET /v1/slots`,
  `POST /v1/slots/{claim,renew,release,wait}`. free = total_slots - leases -
  headroom (`AUTOROUTER_SLOT_HEADROOM`, default 1); leases expire when their
  client dies (`AUTOROUTER_SLOT_TTL_MS`, default 90 s, floor 15 s); a lease
  belongs to the model it was taken against and never to the next one; the wait
  queue holds the connection open and hands out the slot that frees up.
  pi's slot-gate, opencode and the nightly jobs keep their contract.
- **The rest** -- `GET /v1/models` serves the `auto` card mirroring the target
  (llamacpp-sync and llamacpp-discover consume it unchanged) plus the tier
  cards; `GET /v1/routing` the live decision; `GET /health`; `POST /models/load`
  (a tier never loads; `auto` loads the default when nothing is resident);
  everything else passes through raw.

The API has no authentication: on a LAN the port is exposed, and the slot leases
come with it. Keep the firewall rule narrow (see docs/network-serving.md).

### What the old rejection said (and why it is reversed)

A proxy in front of the router was considered for per-request usage logging and
rejected in 2026-09: it added a hop and a failure point to EVERY request, it
duplicated what `/slots` and `/metrics` report, and per-request attribution was
covered by the slot-lease system. What changed: the `auto` alias and the lease
arbiter already forced a hop on every aliased request -- the daemon moving the
same job inside itself adds no new hop, and the request log (who asked what,
when, how long, how many tokens) is what the rejection gave up.

## herdr integration

The daemon is the reporter now (there is no reporter shell):

- every tab labelled `los` is renamed `los - <busy>/<total> slots`;
- the pane registered as the `resources` agent receives `$res`
  (`temp · gpu · mem`) and `$m1..$m10` (one row per loaded model, glyph ○ ◐ ●
  by slot state, plus `kokoro`), tokens TTL'd at 5× the poll interval;
- the plugin (`configs/herdr/plugins/los-status`) keeps its manifest, its `los`
  tab entrypoint (`los-tab`, which execs `los` in a login shell) and its
  `[[startup]]` hook (`los herdr startup`); the python reporter is gone.

## Install and update

`llamacpp/los/setup.sh`, called by `variants/shared/setup.sh` on every box
(Termux excepted: it builds los through `llamacpp/termux/setup.sh`): every
machine serves the request path on :7080 and federates with the others, so
the daemon runs on the client boxes too. The hardware gate stays on the
llama.cpp router build only:

1. `cargo build --release` — incremental; a `dotfiles_update` with no source
   change relinks nothing and the install step is a no-op.
2. Install the binary to `~/.local/bin/los` (only when it differs).
3. Install/refresh the unit (`los.service` / `com.zeachco.los.plist`), then
   `enable --now` / `kickstart -k`. A changed unit is installed but NOT
   restarted when the daemon is running: say so instead of dropping the poll.
4. Retire what it replaces when found installed: `los-snapshot.service`,
   `los-snapshot.timer`, `llama-router-restore.service`.

Requires `cargo` on PATH; without it the step skips with a named reason (the
router itself is unaffected).

## Environment knobs

| Variable | Default | What |
| --- | --- | --- |
| `LOS_URL` | `http://127.0.0.1:7070` | the router |
| `LOS_SOCKET` | `$XDG_RUNTIME_DIR/los.sock` | the control API socket |
| `LOS_STATUS_INTERVAL` | `2` | the TUI/CLI refresh interval, seconds |
| `LOS_HEARTBEAT` | `10` | the daemon's full-gather heartbeat, seconds (SSE events and slot flips gather sooner) |
| `LOS_LOAD_PARALLEL` | `4` | loads in flight per batch |
| `LOS_RESTORE` | `1` | `0` disables the replay |
| `LOS_RESTORE_HEADROOM_GIB` | `16` | GPU memory kept free during a replay |
| `LOS_STATE_FILE` | `~/.local/state/los/resident` | the snapshot |
| `LOS_CACHE_FILE` | `~/.cache/los/resident.tsv` | the measured footprints |
| `LOS_ADDON_PREFS` | `~/.local/state/los/addons.json` | the disabled addon names (the ^P popup / `los addon` toggles) |
| `LOS_REMOTES` | (none) | a comma-separated list of remote los URLs; set, it overrides `remotes.json` (the quick path for tests and scripts) |
| `LOS_REMOTES_FILE` | `$XDG_CONFIG_HOME/los/remotes.json` | the remote list file |
| `LOS_LOCAL_NAME` | the hostname | this box's name in the pool; the literal `local` always means this box |
| `LOS_PORT`, `LOS_THREADS` | `7070`, nproc/2 | `los serve` only |
| `DOT_DIR` | `~/dotfiles` | where the preset ini and the profile live |
| `KOKORO_SOCKET` | `$XDG_RUNTIME_DIR/kokoro-tts.sock` | the TTS daemon |
| `LED_COUNT` | `8` | the framework-rgb addon: LEDs in the ring (min 8) |
| `MAX_TEMPERATURE_C` | `90` | the framework-rgb addon: the red end of the rod gradient |
| `MAX_DISK_MBPS`, `MAX_NETWORK_MBPS` | `1000` | the framework-rgb addon: the gap colors' full-scale rates |
| `LOS_RGB_HELPER` | `/usr/local/bin/los-rgb-helper` | the framework-rgb addon: the root write helper |
| `LOS_RGB_DRY_RUN` | off | the framework-rgb addon: print the frames instead of writing them |

## Platform notes

- **Linux (Strix Halo):** GTT sysfs, per-model fdinfo, the router's start time
  for replay detection. Everything above works in full.
- **macOS (Apple Silicon):** no GTT, no fdinfo, no `/proc`. The GPU numbers and
  the memory gates degrade to no-ops (same as the python layer), the replay
  trigger falls back to the unreachable→reachable transition, and the TUI shows
  states and slots without the memory verdicts.

## What it replaced

| Old | New |
| --- | --- |
| `los` fzf menu (`_los_menu.sh`) | the TUI (`tui.rs`) + the daemon's gather |
| `los-status` python reporter | the daemon's herdr tick |
| `los-snapshot.timer` + `los-snapshot.service` | the daemon's snapshot write |
| `llama-router-restore.service` + `los-restore` planner | the daemon's replay (`restore.rs`) |
| `los-load` / `los-drain` / `los-models` / `los-check` / `los-tts` / `los-restart-all` / `los-server` (`_llama.sh`) | the CLI verbs + `los serve` |
| `_models.sh` (the id/status reader) | `los models` (daemon or direct) |
| nvtop beside the menu | the GPU header in the TUI |
| `framework-rgb@<user>.service` (the root daemon, `framework-ryzen/`) | the framework-rgb addon (`addons/framework-rgb/`) + the `los-rgb-helper` root write path (issue #5) |
| `sniff_llms` (the retired ngrep traffic monitor) | the monitoring addon (`addons/monitoring/`, specs/monitoring.md): capture at the proxy instead of packets, ^M in the TUI, `los monitoring` on the CLI |
