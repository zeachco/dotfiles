# llamacpp/

Local model serving. Three machines in this repo run local models — an Apple Silicon Mac
(Metal, unified memory), the Strix Halo desktop (Vulkan, 128 GiB unified memory) and the
Termux phone (CPU, small models only) — and
`shared/_hw-gate.sh` is the single place that decision is made, so no other host that runs
`dotfiles_update` installs llama.cpp, installs a router service, or rebuilds anything.

## Layout

| Path              | What it is                                                                                                                                                                      |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `shared/`         | Cross-OS helpers: `verify-models.sh` (GGUF integrity vs the `.provenance` sidecar), `clone.sh` (clones `~/dev/llama.cpp`), `_hw-gate.sh`, `_cap.sh` (the resource cap) |
| `los/`            | The los daemon + TUI in Rust (the `los` binary): watches the router, keeps the resident snapshot + measured footprints, replays them when the router comes up empty, feeds herdr, serves the control API and the request path on :7080 (the `auto` alias, the slot leases, the request log — see [The request path](#the-request-path-7080)), and is the whole control surface (`los`, `los load`, `los drain`, …). Its `addons/` folder carries the hardware-feedback addons (the Framework keyboard-LED ring, issue #5). Spec: [specs/los.md](../specs/los.md), addons: `los/addons/README.md` |
| `osx/`            | `setup.sh` (brew install + launchd user agent + wired-memory cap daemon), `osx.ini` presets, `install*.sh` + plist templates, `fetch-models-osx.sh` (opt-in via `LOS_FETCH_MODELS=1`), `update.sh` (build sync) |
| `archlinux/`      | `setup.sh` (installs the router unit), `llama-router.service` template, `models.ini` presets, `startup-profile.ini` (the thinking / classifier / summary baseline loaded on every router start), `fetch-models.sh`, `install.sh` (also retires the pre-2026-11-06 tier units and migrates `~/models/{light,heavy,cheap}` into `~/models/llama`), `update.sh` (checkout + Vulkan build sync, gated to the Strix Halo box) |
| `termux/`         | `setup.sh` (builds llama.cpp CPU-only + los, installs the launcher), `llamacpp-termux` (start/stop/status the router :7070 + los :7080 pair — nohup + pidfiles, no systemd on Android), `models.ini` (phone-scale preset: c 16384, np 1, small models only) |

Everything is invoked with literal `bash` (not `$SHELL`) because the setup scripts are run
through the user's shell, which would ignore the shebangs.

## The router (Arch box)

| Port   | Unit                   | Bind            | Models           | Notes |
| ------ | ---------------------- | --------------- | ---------------- | ----- |
| `:7070` | `llama-router.service` | `::` (LAN, dual-stack) | `~/models/llama` | `--no-models-autoload`, `--models-max 8`, `--models-memory-margin 20480`: nothing loads until `los` / `los load` / pi's model picker asks; a load that would leave less than 20 GiB of GPU memory free (room for a game) evicts the idle least-recently-used model, or queues while every resident model is busy. The resource cap (`llamacpp_cap` in `profile.toml`, see `shared/_cap.sh`) replaces the 20 GiB with (100 - cap)% of the GPU memory and scales the thread count |
| `:7080` | `los.service` (the los daemon) | `::` (LAN, dual-stack on Linux; loopback by default) | `auto` + every `:7070` id | the los daemon's request path: the `auto` alias that resolves per request to a model the box can serve now, plus the slot leases and the request log — see [The request path](#the-request-path-7080) |

One router since 2026-11-06. Before that there were three (light `:7070` with autoload,
cheap `:7071` for the shell helpers, heavy `:7072` one-at-a-time) whose whole reason was
to keep the autoloading tier's LRU eviction away from the daily model and the shell
helpers; with autoload off everywhere the split had nothing left to do, and routers that
shared no memory budget were the shape of two global OOMs. The history and the incidents
live in [docs/ryzen-llm-setup.md](../docs/ryzen-llm-setup.md).

Everything under `~/models/llama` is advertised, so that directory holds ONLY served
models: drafts live in `~/models/drafts`, the Laya encoder in `~/models/laya`, parked
weights in `~/models/retired`.

The Mac runs a single router too (launchd agent, `osx.plist`), with autoload. Its los daemon
also serves the request path on `:7080` (loopback there; the Linux unit binds it dual-stack).

## The request path

The los daemon (`llamacpp/los`, unit `los.service` on Linux, `com.zeachco.los` on the Mac)
sits in front of the router on :7080. On the Mac its plist sets the ids of the Mac:
`AUTOROUTER_MAIN` and `AUTOROUTER_DEFAULT` are `Qwen4-35B-A3B-Q4_K_M`, `AUTOROUTER_FAST`
is `Qwen3.8-27B`. The Mac has no GTT statistics, so with both mains resident the main model
wins. The values below are those of the Arch box. The daemon adds one virtual model, `auto`,
resolved **per request** (the node `autorouter.mjs` that used to own this port is retired;
the contract is pinned by `llamacpp/los/tests/autorouter/`, which spawns the los binary):

1. a candidate is a chat model the router reports `loaded` or `sleeping` (gemma-4 excluded);
2. both mains resident → **free GTT picks**: ≥ `AUTOROUTER_SWITCH_GIB` (48 GiB) free →
   `AUTOROUTER_MAIN`, less → `AUTOROUTER_FAST` (both are `Qwen4-35B-A3B-Q4_K_M` here, so
   `auto` is always that model);
3. exactly one main resident → that one;
4. only other models resident → the one with the largest context;
5. nothing resident → load `AUTOROUTER_DEFAULT` (`Qwen4-35B-A3B-Q4_K_M`) on the router and wait.

`GET /v1/routing` shows the live decision (candidates, free GTT, loadavg, reason). The `auto`
card in `GET /v1/models` mirrors the router's card shape for the current target
(`status.args`, `architecture`, `context_length`), so `bin/llamacpp-sync` and pi's
`llamacpp-discover` extension consume it unchanged: the `llamacpp-auto` provider is pi's
default on this box (`llamacpp-auto/auto`), and a session collects the routed model's context
window at startup. The response `model` field is rewritten back to `auto` (JSON and SSE);
the routed target goes in the `x-autorouter-target` header. Concrete ids pass through
unchanged (unknown id → 404), and the router stays the LAN-facing endpoint — the alias is
loopback convenience, not a remote surface. The alias's card reports `unloaded` only when the
router holds nothing, so pi's self-heal (load-before-run) works through it.

### Tier aliases

`auto-small`, `auto-fast` and `auto-smart` resolve to the first model of the tier that the
router reports `loaded` or `sleeping` (preference order). A tier never loads anything. If no
member is resident, the request fails with 503 `tier_empty`, and the message lists the members
that exist but are not loaded, with the `los load` command for each. Set the members with
`AUTOROUTER_TIER_<NAME>="a,b,c"` in `los.service` / the launchd plist (an empty value removes a
tier; a new name adds `auto-<name>`). Defaults are in `config.rs` (`tiers()`). The
tier cards are in `GET /v1/models`, and `GET /v1/routing` shows each tier's resident and missing
members. `auto` itself is unchanged.

### Slot leases: who may start another agent (Arch)

One `llama-server` answers `--parallel N` requests (4 today, set in `models.ini`), so N agents
is all the box can run at once — across every pi pane, every opencode session and every nightly
job. llama.cpp never refuses the N+1-th: it queues, so over-spawning makes everything slow and
looks like a hung model instead of an error. `pi-subagents` defaults to 20 concurrent children
(a cloud assumption), so the limit cannot live in one client's config.

The arbiter is the alias, because it is the one process every local request already crosses, is
already under systemd, and already reads the router's live model and slot state. It hands out
**leases**, not requests: a llama.cpp slot is busy only while a request is in flight, but an
agent calls the model every 30-60 s and runs tools in between, so `/slots` reads empty while six
agents are alive. A lease is held for as long as the agent lives, renewed on a heartbeat, and
forgiven by TTL (90 s) when its process dies.

```text
GET  /v1/slots                        total, leased, headroom, free, waiters, holders
POST /v1/slots/claim  {client,kind,pane?,ttl?}
POST /v1/slots/renew  {token|[token,…],ttl?}
POST /v1/slots/release {token|[token,…]}
POST /v1/slots/wait   {…} long poll, 408 when the deadline passes
```

`free = total − headroom − leases`, where headroom is `AUTOROUTER_SLOT_HEADROOM` (1): the slot
kept for the session driving the work and for a human who opens a pane. Busy llama.cpp slots are
reported but not billed by default, because a leased agent's in-flight request *is* one of them
(`AUTOROUTER_SLOT_ACCOUNT=lease+busy` takes the larger of the two instead, for a box where
something hits the model without ever claiming). Leases are per model generation: a model swap
drops them all, since the slots they reserved no longer exist. `GET /v1/slots` is the answer to
"how many subagents can I start right now?"; `bin/subslots` prints it, and the pi extension
`configs/pi/.pi/agent/extensions/llamacpp-slot-gate.ts` holds one lease per session turn and per
local child, waits silently when none is free, and after 5 min returns a message naming the three
ways out instead of starting a doomed child.
The gate fails closed. Where no arbiter answers, and for the llamacpp providers
the arbiter does not cover, it reads the router itself (`/v1/models`, `/slots?model=…&autoload=false`)
and blocks the `subagent` call unless a free slot is proven; its header has the rule.

## Keeping a loaded model loaded

`--no-models-autoload` means a model only ever becomes resident because something asked, so
the interesting failure is the opposite one: the model you loaded disappearing while a client
is still using it. On 2026-11-06 that happened three times in a day, and it was never
`sleep-idle-seconds` — it was **systemd-oomd killing the whole router unit** under user-slice
memory pressure (the router is the largest holder, so it is the cgroup it picks). `Restart=on-failure`
brings the router back in ~5 s, and `--no-models-autoload` means it comes back **empty**, so
every client gets 400 "model is not loaded" until something loads again. Three things close
that gap, in order of how much they cost:

| Mechanism | Where | What it does |
| --- | --- | --- |
| Don't be the victim | `llama-router.service` | `ManagedOOMPreference=omit` takes the unit out of oomd's candidate list (the victim moves to something recoverable, e.g. a browser); `OOMPolicy=continue` keeps the router and its other models up if the kernel OOM killer picks a child |
| Replay profile + resident set | `startup-profile.ini` + the los daemon | The startup profile (`llamacpp/archlinux/startup-profile.ini`) declares the baseline set — the `thinking`, `classifier` and `summary` roles — and the los daemon records what was resident (`${XDG_STATE_HOME:-~/.local/state}/los/resident`) every tick. When it sees the router come up empty — boot, crash, oom-kill, restart (the router process's start time tells) — it loads the profile first, then the recorded ids the profile does not list, and only what fits in free GTT with `LOS_RESTORE_HEADROOM_GIB` (default 16) left for the desktop. `LOS_RESTORE=0` opts out |
| Heal the session | `configs/pi/.pi/agent/extensions/llamacpp-discover.ts` | Before a run starts, pi checks its own model against the router and reloads it (same memory gate as picking it) instead of letting the request fail — the wait is visible, the error is not |

This is deliberately *not* autoload: the replay set is the startup profile plus what you had
loaded, `los drain` empties the snapshot (the profile comes back on the next start anyway),
and a router that already has something resident is left alone.

The whole mechanism — the daemon, the TUI, the control API, the state files, the verbs — is
specified in [specs/los.md](../specs/los.md). In short: `los` is the TUI, `los load/unload/
drain/check/restart/tts` the verbs, and `los daemon` the one process that watches the router
and keeps the intent files.

## How a request flows

`llama-server` runs in **router mode** (no `-m`): it spawns a **child process per model** (a
crash/OOM kills that child, not the endpoint) and proxies by the request's `model` field. On
the Arch box a model has to be loaded first (`los`, `los load`, `POST /models/load`, or picking
it in pi); a request for an unloaded model is refused with 400. The Mac autoloads on first
request. Model ids come from the directory/preset entry name, not the filename — check
`GET /v1/models` (or `los models`) rather than guessing.

## Presets (`.ini`)

Keys are `llama-server` CLI args without leading dashes. Precedence: router CLI args > model
section > `[*]` global. **Section names must equal the ids the router assigns** — a section that
matches nothing is ignored *without warning* and the model silently falls back to `[*]`.

Three preset-only keys are not CLI args: `load-on-startup`, `stop-timeout`, `dedup-cache-models`.

Two ordinary CLI args do most of the work of sharing one GPU between agents, and both are set
per model in `models.ini` (2026-10-11): `sleep-idle-seconds` makes an idle child release its
weights and KV and reload on the next request (so idle fan-out models stop pinning GTT; the
router reports such a model as `sleeping`, which must never be probed with `/slots`, because
that both wakes it and resets the idle timer — the los daemon obeys this: it probes only
models reporting `loaded`, and the framework-rgb addon inherits the rule because it reads the
daemon's snapshot, never the router; the old `framework-rgb@<user>` root daemon that polled
every 2 s regardless was retired into the addon, issue #5). The daemon's own 1 s `/slots`
poll of the loaded models still resets their idle timers, though — so on this box nothing has
actually slept in 30 days of journal; the models.ini comment carries the full story), and
`kv-unified-per-slot` caps what one chat can take out of a shared KV pool (so one long
conversation cannot starve the other slots). `models.ini`'s comments carry the measured load and
re-ingest costs behind the values.

Per-slot context is `c / np` unless `kv-unified = true` — raising `np` without `kv-unified`
silently quarters what a slot can actually hold, while clients keep advertising the full window
and fail mid-conversation. `bin/llamacpp-audit` enforces this invariant.

## Model lifecycle

```
download       los TUI model filter (>3 chars)       searches HuggingFace (the `huggingface` addon): the advisor proposes presets that fit the box, the chosen one is written as the model's section in models.ini, the `.provenance` rows are recorded, and the router reloads. Also `los huggingface search|details|download|job|cancel`.
preset         the TUI's enter menu, "configure preset"   the resources-aware wizard (src/model_presets, specs/model-presets.md) suggests single-slot, parallel-slots and share-the-box configurations from the box's live memory and the GGUF header, then writes the chosen section to models.ini.
verify         llamacpp/shared/verify-models.sh      SHA-256 vs the `.provenance` sidecar recorded at download
check          los check                             the preset ini's sections vs the router's live ids: a dead section (ini declares a model the router does not serve) fails, a served model with no section is informational
delete         los delete <model> / the TUI's enter menu   frees a model's disk space: unload first when resident, delete the files the card's --model names, remove the model's preset ini section (the router serves every section even with no file), rescan the list. A model downloaded again from the HuggingFace search gets its preset section back.
serve          router serves --models-dir            loads on request only (Arch); LLAMA_CACHE pinned so the cache cannot add models. (`los serve` runs it in the foreground for dev.)
sync clients   bin/llamacpp-sync  rebuilds pi/opencode model defs from /v1/models (incl. the `auto` alias from :7080)
alias          los daemon (:7080)                resolves `auto` per request to a resident model ([The request path](#the-request-path-7080))
pi discovery   configs/pi/.pi/agent/extensions/llamacpp-discover.ts  pi re-reads the router's /v1/models itself at startup (models.json = offline fallback) and loads a picked model when it fits
restart        los restart                           restarts the router daemon, reachable or not
audit          bin/llamacpp-audit                    ~/models vs INI presets vs client configs must agree
```

Marking several models in `los` loads them **4 at a time** (`LOS_LOAD_PARALLEL`; `=1` restores
the serial batch). Each model is its own child process, so the router parallelizes loads whether
the TUI does or not — serializing there only added the sum of the load times. What is kept: a
failing round still stops the batch (memory), and `los` still runs every unload as a group
before the first load (a marked "unload GLM + load qwen3.8" is a swap, and it only fits if the
memory is freed first). What is not metered: up to 4 loads allocate at once, so the preview's
fits / does-NOT-fit line is the only brake before you mark a batch.

Laya is kept outside the llama.cpp router tiers because it is a ggmlc decision/encoder model,
not a text-generation model. The English Q8 checkpoint lives at `~/models/laya`
(`mys/laya-GGUF` `laya_english_q8_0.gguf`; download it with `los`'s HuggingFace search).
Install the matching runner from the ggmlc release with the Linux Vulkan artifact. Use
`/usr/bin/install`, not bare `install`: the dotfiles define `install()` as a package helper.

**Decision models are a different case.** `Bespoke-Nimble-9B-v3`
is a real llama.cpp model whose GGUF carries `<arch>.decision.type = nimble`. The router reports
it in `/v1/models` with `architecture.output_modalities = ["decisions"]` without loading it, so
pi's built-in llama.cpp provider lists it **only** as a classifier — llama.cpp's `/v1/systemone`
endpoint, the `typesafe-system-one` API, and never in `/model`. `bin/llamacpp-sync` drops such
models from the chat defs it writes (pi re-discovers them from the router; opencode has no
classifier concept). To use a local classifier in pi you must be logged into the built-in
`llama.cpp` provider (`/login llama.cpp`, or `LLAMA_BASE_URL=http://127.0.0.1:7070`) — the
custom `llamacpp` provider in `models.json` only serves chat. A classify call does not load
it (no autoload): load it beside `qwen3.8` with `los` when a session wants it.

The Mac has the same file since 2026-11-17 (section `[Bespoke-Nimble-9B-v3-Q4_K_M]` in
`osx.ini`). The Mac router autoloads, so there the first classify call loads it.

**Every GGUF under `~/models` must have a `.provenance` record** — the audit exists because
that invariant was broken silently before (the default model was a hardlink out of a retired
daemon's blob store). The huggingface addon writes the sidecar on every download.

## Keeping the build current

`update.sh` (per-OS) runs from the variant setup on every `dotfiles_update`: fast-forwards
`~/dev/llama.cpp` and rebuilds when the build is stale, tracked by a **stamp file written only
after a successful build** (never mtime comparison). After a successful build it restarts the
router by itself, without asking: it restarts when the router holds no model, and leaves it on
the old binary (with a reminder listing what is resident) when it holds one. A router it cannot
reach counts as loaded, never as idle. Nothing here waits for input, so no `dotfiles_update`
hangs. It never rewrites history; on the Arch box it is additionally gated to Strix Halo
hardware. Knobs: `LLAMACPP_SKIP_UPDATE`, `LLAMACPP_BUILD_FORCE`, `LLAMACPP_REF`,
`LLAMACPP_BUILD_JOBS`, `LLAMACPP_RESTART` (`1` restart whatever is loaded, `0` never restart).
Why the stamp file exists: a half-finished rebuild once served a build six days older than the
checkout, and only new-architecture models failed.

## Deep documentation

- [specs/los.md](../specs/los.md) — the los daemon/TUI spec: commands, control API, state
  files, replay semantics, install.
- [docs/ryzen-llm-setup.md](../docs/ryzen-llm-setup.md) — the Strix Halo runbook: GTT unlock,
  backend choice (Vulkan vs ROCm), speculative decoding, per-model measurements, incidents.
- [docs/network-serving.md](../docs/network-serving.md) — how to expose the router on the LAN:
  dual-stack bind, ufw rules for the subnet, the `ai.local` mDNS name, and how to verify from
  another device.
- File headers are the local manual: `models.ini` explains every model's budget, `specs/los.md`
  explains the daemon's safety properties, `install.sh` (per-OS) explains the service contract.