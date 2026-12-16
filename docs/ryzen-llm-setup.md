# Local LLM setup — Ryzen AI MAX+ 395 (Strix Halo, 128 GiB)

Runbook for AMD Ryzen AI MAX+ 395 / Radeon 8060S (gfx1151), 128 GiB unified memory,
Omarchy 4.0, Limine + measured UKI.

Priorities this setup optimizes for, in order: **flexibility** (switch models freely, experiment with
small ones, still able to run the big ones), **stability** (long autonomous loops must not time out
or die), then speed.

## 2026-11-06: one router

The three routers below (light `:7070`, cheap `:7071`, heavy `:7072`) are **gone**. One
`llama-router.service` on `:7070` serves `~/models/llama` with `llamacpp/archlinux/models.ini`,
runs `--no-models-autoload` and `--models-max 8`: nothing loads until `los` / `los-load` /
pi's model picker asks, and nothing is evicted behind a session. The tiers existed to keep
the autoloading light router's LRU eviction away from `qwen3.8` and the shell helpers; with
autoload off there was nothing left to fence, and routers that shared no memory budget were
the shape of both OOM incidents below. `install.sh` retires the old units and moves
`~/models/{light,heavy}` into `~/models/llama` once they are stopped. Everything below that
says "tier", "light", "cheap" or "heavy" is history: the incidents, measurements and
budgets still hold, the ports and files do not.

## 2026-11-07: the router kept dying, and what brings the models back

Symptom first, because it was believed for a day: "models unload themselves after a while",
so a live pi session dies with `400 {"error": {"message": "model is not loaded"}}`. It was
not `sleep-idle-seconds`, and it was not the `--timeout 1800` request timeout either.

`journalctl --user -u llama-router` says it plainly. Three times on 2026-11-06 -- 15:01, 16:51,
23:30 -- the router took `SIGKILL` with `systemd-oomd killed 78 process(es) in this unit` (63 of
them from an nvim + pi + subagents session on a 45-minute budget), `Failed with result
'oom-kill'`, then `Scheduled restart job`. The router is by far the largest holder in
`user.slice`, so it is the cgroup oomd picks when that slice crosses its limit.
`Restart=on-failure` brings it back in ~5 s -- and `--no-models-autoload`, the thing that
stopped the LRU evictions, means it comes back **empty**. That is the whole "unload after a
while": a restart nobody saw, followed by every client getting 400 until a human runs
`los-load`.

The sleep path never ran: 30 days of journal hold zero `entering sleeping state` lines, for the
six models that ask for sleep. `framework-rgb@<user>` polls `/slots?autoload=false` every 2 s,
and `autoload=false` only keeps a *not-yet-loaded* model from being loaded -- a slot query is a
request that both wakes a sleeper and resets the idle timer
(`task_resets_idle_timer()` in `server-queue.cpp` exempts only `SERVER_TASK_TYPE_METRICS`). So
`sleep-idle-seconds` is currently dead config on this box. It is left in place: it is what
keeps the fan-out models honest if that poller ever stops, and `models.ini` now says why
nothing has slept.

Three things close the gap, cheapest first (table in
[llamacpp/README.md](../llamacpp/README.md#keeping-a-loaded-model-loaded-arch)):

1. **Stop being the victim.** `ManagedOOMPreference=omit` on `llama-router.service`, so oomd
   takes something recoverable (a browser tab) instead of the one cgroup holding every model
   and every cached prompt; `OOMPolicy=continue`, so a kernel OOM kill of one model's child no
   longer takes the endpoint down with it. `daemon-reload` applied both to the running unit --
   no restart was needed, which mattered, because restarting it is what loses the models.
2. **Replay the resident set.** `los-snapshot.timer` records the resident ids (loaded / loading
   / sleeping) every minute to `${XDG_STATE_HOME:-~/.local/state}/llamacpp/resident`, and
   `llama-router-restore.service` -- `Wants=` from the router unit, not merely `After=`, because
   a restart does not re-run units that only order after it -- replays them when the router
   comes up with nothing. Two properties make it safe to leave on: `los-snapshot` only records
   what a **reachable** router reported (so the kill window cannot erase the intent), and the
   replay is greedy in recorded order gated on free GTT -- the size `los` measured for that
   model while it was resident, else its weights on disk -- with `LOS_RESTORE_HEADROOM_GIB`
   (default 16) left for the desktop and zram, stopping at the first failure. This is not
   autoload: the set is what you had loaded, `los-drain` empties it, `LOS_RESTORE=0` opts out,
   and a router that already has something resident is left alone. `GET /v1/models` is one of
   the endpoints that bypass sleep and post no task, so the poller cannot keep a model awake.
3. **Heal the session in front of someone.** pi's `llamacpp-discover` extension now checks its
   own model against the router in `before_agent_start` and reloads it -- same memory gate as
   picking it, so an ill-fitting model is still a warning plus the `los-load` command -- which
   turns the next message into a visible wait instead of a provider error.

## 2026-11-07: gaming beside the models

The router now runs `--models-memory-margin 20480`: 20 GiB of GPU memory kept free, so a game
has room while models stay resident. What it does at the limit, from `server-models-sched.cpp`:

- A load first measures the model and reads the device's free memory, so a game already
  running counts as taken. If the load would eat into the margin, the router evicts the
  least-recently-used **idle** resident model (no request in flight) and retries.
- A model mid-generation is never evicted. If every resident model is busy, the request
  queues until one finishes, then the eviction happens. The client sees a slow first token,
  not an error (`model limit reached, try again later` only on a race between two loads).
- With nothing else loaded an oversized model loads anyway: the estimate is pessimistic and
  the child's `--fit` decides. That is also the only way to hit the amdgpu `Not enough
  memory` failure now.
- An evicted model keeps nothing: its KV cache is gone, so the next turn of that pi session
  re-prompts from scratch (slower, not lost -- the context lives in the client).

The margin shrinks the room for two heavy models at once: Flash-Next (67 GiB) plus a ~27 GiB
model now sits exactly on the line. Compute is not partitioned: an idle model costs the game
nothing, a generation steals frames for its duration, and amdgpu has no per-process
priority short of a root helper. See `bin/gpu-cap` for why clocks are the wrong lever.

## Where things stand

- `~/dev/llama.cpp` on **`master`**, built in `build/` with **`GGML_VULKAN=ON`,
  `GGML_HIP=OFF`** — Vulkan only. `llamacpp/archlinux/update.sh` fast-forwards and
  rebuilds it on every `dotfiles_update`; see "Keeping the build current" below.
- `llamacpp/shared/_llama.sh` defines the foreground **server** launcher `los-server` over the
  `_los_router` helper, plus the verbs `los-load` / `los-drain`, which talk to a router that is
  already running, and `los-models` / `los-check`, which list the served ids and diff the
  preset ini's sections against them (dead sections fail; sectionless models are
  informational). The original fzf launcher over the old inference
  daemon's model list was deleted along with that daemon — see "Retiring the old inference
  daemon".
- `llamacpp/shared/_los_menu.sh` defines **`los`**, one fzf menu over the router: drain
  idle / load / unload / logs, then every model with its state. Hovering previews the model's
  `.ini` section, context and slot layout, KV layout, and what it costs to load. See "The `los`
  menu" below. (Plain `los` was the light-tier launcher until 2026-09-10; it is now
  `los-server-light`, and the `los-server-*` prefix marks the three that start a server rather
  than inspect one.)
- `~/models/llama/DeepSeek-V4-Flash-chat-v2/…-chat-v2-imatrix-fixed.gguf` — **90.9 GiB** published
  hand-tuned mixed quant (layers 37–42 experts Q4_K, other expert layers IQ2_XXS gate/up,
  Q2_K down, attn-proj/shared-experts/output Q8). Fetched from
  `antirez/deepseek-v4-gguf`; `general.architecture = deepseek4`.
- ~~The old inference daemon (0.32.14, hand-installed under `/usr/local/bin`)~~ — **removed from
  this box 2026-09-12**. It ran the ROCm backend and refused Vulkan (log: `dropping integrated
  GPU`, with its own iGPU-enable env var), and its weights duplicated `~/models`. Nothing served
  through it. By the end it held a single 17 GB model, entirely hardlinked into
  `~/models/light/qwen3.8/`.
  **llama.cpp is now the only model server on this machine**; everything is served out of
  `~/models` via the routers on :7070/:7071/:7072. See "Retiring the old inference daemon" below.
- `~/.config/opencode/opencode.json` (symlinked into `configs/opencode/`) points a single
  `llamacpp` provider at `http://oli-llms.local:7070/v1` with per-model `limit.context` matching
  `light.ini`. The `llamacpp-olim3` provider for the M4 was removed — that box is no longer a
  dependency of this one. `headerTimeout` is left at its 300s default rather than disabled, so a
  request queued behind `--models-max` surfaces instead of hanging forever.

## Keeping the build current

`llamacpp/archlinux/update.sh` runs from the Arch profile setup, so `dotfiles_update`
fast-forwards `~/dev/llama.cpp` and rebuilds when the build has fallen behind.

Why it exists — **2026-09-08, Qwen3.8-Flash-Next would not load:**

```
E llama_model_load: error loading model: unknown model architecture: 'qwen4exp'
```

The checkout had qwen4exp support. The *build* did not. `build/` held a half-finished
rebuild: `libggml-base`/`libggml-cpu` relinked to 0.22.0 on Aug 27, while `libllama.so`
and `llama-server` were still Aug 19 artifacts — six days older than the commit that
added the arch. Nothing surfaced it. `git log` looked current, the router started
normally, and every already-supported model kept working; only a model needing a *new*
architecture failed, and it failed as if the model were at fault.

Root cause, found 2026-09-08 after two more silent failures: `pacman -Rns vulkan-headers`
had been run by hand on 2026-08-25. Every rebuild since died on
`fatal error: vulkan/vulkan_core.h: No such file or directory`, invisible inside `-j16`
output. `variants/archlinux/setup.sh` now installs `vulkan-headers` and `shaderc`, and
`update.sh` refuses to build without them and tees the build to
`~/.cache/dotfiles-llamacpp-build.log`, printing the first errors on failure.

Design consequences, each one paid for by that:

- **Staleness is a stamp file** (`build/.dotfiles-build-commit`), written only after a
  build exits 0 — never an mtime comparison. An interrupted build leaves the stamp
  stale and the next run retries, which is exactly what mtime got wrong.
- **It restarts the router only when that router is empty.** The decision is automatic, and
  nothing on this path waits for input: a prompt inside a `dotfiles_update` workspace or a
  cron run is simply never answered. After a successful build it reads
  `GET /v1/models` on `:7070`: no resident model → restart; any resident model (loaded,
  loading, or sleeping) → leave the old binary running and print the ids plus the restart
  command. A router it cannot reach counts as loaded, never as idle. A resident model is
  minutes of ingest, and los-snapshot would replay the whole resident set right after a
  restart, so an empty router is the only restart that costs nothing. Worth doing at the next
  break when it declines: the router forks a child per model, so after a relink a newly
  loaded child runs new code under a parent still mapped to the old. `LLAMACPP_RESTART=1`
  restarts whatever is loaded, `0` never restarts.
- **It never rewrites history.** Dirty tree, diverged branch, or a checkout parked on
  some other ref: it reports and declines. A deliberate PR-branch checkout still gets
  its *binary* rebuilt, so a pinned branch is never served by a stale build.
- **It is gated to this box** — omarchy plus `ryzen ai max` in `/proc/cpuinfo`. Nothing
  else running these dotfiles should spend 32 cores on a Vulkan rebuild at login.
- **ccache is wired in** (`CMAKE_{C,CXX}_COMPILER_LAUNCHER`). It was installed but
  unused — 0 hits in 54 lookups — which is most of why rebuilding felt expensive
  enough to defer.

Knobs: `LLAMACPP_SKIP_UPDATE=1`, `LLAMACPP_BUILD_FORCE=1`, `LLAMACPP_REF=<branch>`,
`LLAMACPP_BUILD_JOBS=<n>` (default half the cores, same headroom logic as CPUQuota).

**Tracking a not-yet-merged arch.** Qwen3.8-Flash-Next arrived this way — checked out
from unsloth's PR #27742 branch. That is fine, but it is a *temporary* state: the PR
merged 2026-09-05 as `6c84c7d5d`, and master then collected four follow-up fixes
(#27880 graph splits, #27941 seq_cp/mtmd/tests, #28023 indexer heads, #28123 recurrent
state rollback) that the PR branch never had. Get back onto `master` once a PR lands —
`update.sh` will tell you it is skipping the pull for as long as you are parked
somewhere else.

GLM-5.3-Flash currently needs upstream PR #27754, whose branch is
`unslothai/llama.cpp:glm5next/upstream`, until the PR merges. To build it deliberately:

```bash
git -C ~/dev/llama.cpp fetch https://github.com/unslothai/llama.cpp.git \
  glm5next/upstream:glm5next
git -C ~/dev/llama.cpp checkout glm5next
LLAMACPP_REF=glm5next bash ~/dotfiles/llamacpp/archlinux/update.sh
```

Return to `master` after the PR lands; the normal update path is intentionally still pinned
to upstream master.

## Routing work between models (pi)

`configs/pi/.pi/agent/` carries the client-side half of this setup, stowed to `~/.pi/agent/`:
agent definitions with a pinned `model:` (since 2026-12-06 every subagent -- `worker`, `scout`,
`code`, `completion`, `planner`, `reviewer` -- runs on the local `llamacpp-auto/auto` alias, which
never resolves to a cloud model), `/preset think|build` for switching the main session, `/implement`,
`/build`, `/review` workflows, and a global `AGENTS.md` telling the slow model when to delegate.
One hot local model on purpose since GLM-4.7-Flash was retired on 2026-10-12 — the LRU
eviction described below has no pinning, and a second resident did not fit (see "Incident:
the OOM of 2026-10-11").

One llama.cpp-specific detail lives in `models.json`: GLM's `thinkingLevelMap` maps `off` to
`reasoning_effort: "none"`, the only value llama-server treats as "disable reasoning"
(`tools/server/server-common.cpp`, `reasoning_effort == "none"`). Without it a `:off` subagent
still thinks. Measured 2026-09-08: default → 40 tokens of `reasoning_content` and an empty
answer; `"none"` → the answer in 2 tokens.

**Compaction on qwen3.8 (2026-10-16).** pi compacts at `contextWindow - compaction.reserveTokens`,
caps the summary at 0.8 × reserveTokens output tokens, and runs the summary call at the
*session's* thinking level. At the defaults (16384 → trigger at 114688, cap 13107) with the
session at `high`, qwen3.8 spent the whole cap reasoning: the r3000 session's summary ran 40 min
at 5.4 tok/s to exactly 13107 tokens and failed ("generation hit the token cap and the summary is
incomplete"); two of the three summaries that did succeed that day ended at 13055 and 14464. The
model process never died -- the "crash" was pi losing the compaction, then re-ingesting the whole
~115k context on the next turn because its ~8.6 GiB `cache-ram` entry had been evicted (16 GiB
holds two such states), which at 166–213 tok/s is 8–10 min of silence. Three settings carry this:

- `compaction.modelOverrides["llamacpp/qwen3.8"].reserveTokens = 32768` in pi's `settings.json`
  (trigger at 98304, cap 26214). Per model on purpose: a global 32768 would make the 32k-context
  heavy models compact on every turn.
- `configs/pi/.pi/agent/extensions/compaction-thinking.ts` lowers `reasoning_effort` to `medium`
  on summarization requests only. `high` is not a cap on this model: its chat template folds
  `high` into `xhigh` and accepts only xhigh / medium / low.
- pi-task's stream watchdog, which aborted every silent turn at exactly 10 min (the "[SYSTEM] The
  model stream produced no events for 10 minutes" messages), is at 20 min via `streamInactivityMs`
  in `~/.config/pi-task/config.json`. Its sanitizer accepts only 5/10/20/30 min or 0, anything else
  silently falls back to 10. Since 2026-12-02 the file is tracked: `configs/pi/.config/pi-task/config.json`,
  linked by `stow_link pi`, so each box gets 20 min. `stow_link` deletes a local file that is in the
  way: move any other local key into the tracked file first. The Mac needs it more than this box: its
  Qwen3.8-27B reads a prompt at about 80 tok/s, so a full re-read of 63k tokens is 13.5 min of silence,
  and with the 10 min default each retry started from zero and was aborted again.

None of it reaches a running pi; restart the session. The only server-side failure in the same
four days was one unified-KV-pool overflow (2026-10-15 00:58, "Context size has been exceeded",
five requests killed at once) -- the `kv-unified-per-slot` tradeoff in `light.ini`.

## Ports

| Port | Unit | Host | Models |
|---|---|---|---|
| `:7070` | `llama-router.service` | `0.0.0.0` (LAN) | `~/models/llama`, `--models-max 8`, `--no-models-autoload` |

Until 2026-11-06: `:7071` cheap (`llama-router-cheap.service`, gemma-E2B only, loopback) and
`:7072` heavy (`llama-router-heavy.service`, one model, no autoload) beside the light router
on `:7070`. Moved off 8080/8081 on 2026-09-08 because 8080 is a common dev-server port. A port
change only takes effect when the unit restarts; `install.sh` deliberately does not do that
(`enable --now` is a no-op for a running unit), so after pulling this: `systemctl --user
restart llama-router.service` when idle.

Two things a port move does NOT update by itself, both bitten on 2026-09-09: `~/.dotfiles_*`
are *copies* made by `install_profile` (re-run `setup.sh`/`dotfiles_update`, or `cp` the profile,
then open a new shell — an existing shell keeps the old `AI_LLAMA_URL`); and
`framework-ryzen/framework-rgb` bakes its default `LLAMACPP_URL` into the binary (`:7070`,
`llama-router.service` — unchanged by the merge). That daemon also polls `/v1/models` and
`/slots?model=…&autoload=false` every 2 s (`POLL_SECONDS`) — that is the steady "proxying
request" line in the router journal, not a client.

## The `los` menu

`los` (in `llamacpp/shared/_los_menu.sh`) is one fzf entry point over all three routers. The
los-* verbs are still the scriptable interface and the menu calls them; this exists because
remembering which of `los-load` / `los-drain` / `los-server-heavy` did what was the actual
friction.

```
GPU 33.1 GiB free of 125.1 GiB GTT  ·  1 loaded (DeepSeek-V4-Flash-chat-v2)
  drain idle        unload what nobody is generating on
  refresh           read the router again and redraw this menu
  load              pick from the models that are not resident
  unload            pick from the models that are resident
  logs              follow a router's journal
  ──────────────────────────────────────────
  heavy  DeepSeek-V4-Flash-chat-v2   busy      91.5 GiB GTT
  light  qwen3.8                     unloaded  15.7 GiB on disk
```

Enter on a model toggles it; the actions open a filtered sub-picker. **Tab marks several
models** — in the main list and in the load/unload pickers alike. Hovering anything
previews it — for a model: its `.ini` section, resolved context and slot count, whether the KV
pool is shared (`kv-unified`) or split per slot, KV quantization, offload, live slot state, and
what it costs to load.

Three details that make it safe to open while the box is busy:

- **Everything comes from one `/v1/models` call per tier.** The router reports `status.args`
  and `status.preset` for *unloaded* models too, so a 91 GiB model previews its full
  configuration without being touched. Previews are pre-rendered files, so hovering never
  re-queries a router.
- **`&autoload=false` on every `/slots` probe.** A model can unload between the `/v1/models`
  snapshot and the liveness probe; without the guard, asking a router for slot state *reloads*
  the model. Opening a menu must never trigger a multi-GiB load. Same guard `framework-rgb`
  polls with (see "Ports").
- **The `logs` action follows the daemons**, i.e. the systemd `--user` units in the Ports table.
  A tier started by hand with `los-server-<tier>` is not a unit and has no journal — its output
  goes to the terminal it was started in.
- **Footprints are measured, never estimated.** (Since 2026-11-07 the router measures too: `--models-memory-margin`.) Weights-on-disk badly understates what a model
  needs — `qwen3.8` is 15.7 GiB of weights and ~40 GiB resident once its KV pool exists. Real
  GTT is read from the child's fdinfo (amdgpu pins GPU memory outside RSS, so `ps` shows ~42 MiB
  for a 91 GiB model) and cached in `~/.cache/los-menu/resident.tsv`, so an unloaded model shows
  `needs 27.1 GiB to load — fits, 33.1 GiB free` from the last time it was actually resident. A
  model never yet loaded says so rather than guessing: KV cost per token is arch-specific (MLA,
  hybrid attention, quantized KV all change it) and a wrong guess is what OOMs the box.

Two rules make a multi-selection predictable. **Unloads always run before loads**, whatever
order you marked things in: marking "unload GLM" and "load qwen3.8" together is a *swap*, and
it only fits if the memory is freed first — the routers share no budget, so obeying selection
order here is exactly the OOM below. And **a failed load stops the batch**, because the cause is
almost always memory and every later load would fail identically. Actions can't be marked
alongside models (they are one at a time); the separator row is ignored rather than an error.

`drain idle` unloads only models with no slot generating, so it will not kill a request in
flight. It is **not** a fence: autoload means the next request pulls a model straight back. To
keep a tier down for a heavy session, stop its unit. See the incident below.

### Herdr: `los` in its own tab, and the `resources` sidebar entry

Inside Herdr, `los` opens the menu in a **new tab** (`herdr tab create`, then `los; exit` in it;
`LOS_TAB=1` marks the copy that draws the menu) — **or focuses the los tab already open**, because
the reporter renames whatever tab holds the menu and a second one would report the same numbers.
Either way it runs a reporter beside the menu,
`configs/herdr/plugins/los-status/los-status --report`, every 2 s:

- the tab is renamed `los - <busy>/<total> slots` (loaded models' slots plus Kokoro's one);
- the pane registers itself as an agent named `resources` and reports `$res` (temp / gpu busy
  / GTT used) and `$m1..$m10`, one per loaded model and Kokoro — `○` idle, `◐` generating, `●`
  every slot busy — which the agents sidebar renders as extra rows (green / yellow / red rules
  written by `bin/herdr-config ensure-los-status`). Herdr plugins (v1) cannot draw sidebar UI;
  a pane-as-agent with tokens is the way in, so the entry lives as long as the tab does;
- the fzf header is refreshed over fzf's `--listen` socket (`change-header`), which leaves
  marked rows alone. The list itself is still the snapshot taken when the menu opened.
- the tab is menu **plus** monitor: `nvtop` gets the last third (`herdr pane split --direction
  right --ratio $LOS_GPU_RATIO`, default 0.6667 = the menu's share; `LOS_GPU_CMD` overrides what
  runs there). The split happens before fzf starts — `pane split` resizes synchronously and fzf
  reads the size at startup, so the menu opens narrow rather than being resized mid-draw — and
  only while the tab is a single pane, because that shell carries `LOS_TAB=1` and without the
  guard every Esc-and-retype would stack another nvtop.

The reporter dies with the menu (RETURN trap). The plugin (`herdr plugin link`, done by
`ensure-los-status`) has a `[[startup]]` hook that opens that tab in the `monitoring` workspace
once per Herdr server start, so the sidebar entry comes back on its own; its `los` pane runs
`los-tab`, which restores `HOME` and friends (plugin commands get a minimal environment) and
starts the login shell. Also: a plain tab-bar line (`los-status --line`; Herdr strips ANSI
there) and a **prefix+g** popup. Same `&autoload=false` rule everywhere: `/slots` is probed only
for models reporting `loaded`.

## The heavy tier

`llama-router-heavy.service` on **:7072** serves `~/models/heavy` one model at a time and loads
nothing until asked (`--no-models-autoload`; load with `/llama` in pi, or
`curl -X POST localhost:7072/models/load -d '{"model":"Qwen3.8-Flash-Next"}'`). It exists for
models that cannot share the GPU with the daily set: gpt-oss-120b (~63 GiB),
Qwen3.8-Flash-Next (~87 GiB), GLM-5.3-Flash (~101 GiB), and the 90.9 GiB DeepSeek. On the
light tier such a model would be loaded by LRU *eviction* of qwen3.8
and GLM — every other live session then pays a multi-minute reload the moment it comes back.

What a separate router does **not** buy is memory. The routers do not coordinate: with qwen3.8 +
GLM resident on :7070 (~60 GiB) a Flash-Next load on :7072 simply fails on the GPU. So a heavy
session is explicit: `los-drain` (unloads every model on :7070, keeps the router up), then
`los-load <model>` — or, inside pi, `/llama` after a one-time `/login llama.cpp` pointed at
`http://127.0.0.1:7072` (pi's built-in router UI; it lists, loads and unloads). Selecting an
unloaded heavy model in pi gives `400 model is not loaded`; that is the tier refusing, not a bug. The light models reload on demand afterwards. That trade — an explicit step
instead of a surprise eviction — is the whole point of the tier.

pi and opencode both see it as a second provider, `llamacpp-heavy`; `llamacpp-sync` refreshes
every `llamacpp*` provider in both clients.

### Incident: the OOM of 2026-09-09 07:35

Flash-Next (67 GiB GTT + 28 GiB RSS) was serving an 11k-token conversation on :7072 while other
pi sessions pulled GLM and qwen3.8 onto :7070 (59 GiB GTT). ~154 GiB demanded of 125. The kernel
thrashed for 30 s (`Mem-Info` dumps from 07:34:48), then a **global** OOM killed the Flash-Next
child *and* a chromium process; systemd restarted the heavy unit with nothing loaded.

Two lessons, both load-bearing for how the tiers are used:

1. **GTT is invisible to the OOM killer.** amdgpu pins system RAM for the GPU outside any
   process's RSS (fdinfo shows 67 GiB for the child; `ps` shows 28). `oom_score` is RSS-based,
   so the kernel kills whichever process has the most *ordinary* memory — Flash-Next's mmapped
   PLE table makes it the designated victim regardless of which router caused the pressure,
   and anything else large (a browser) is collateral. Do not expect `MemoryMax=` on a unit to
   help; it cannot see the GTT either.
2. **`los-drain` before a heavy load is necessary but not sufficient.** Nothing stops another
   client from re-loading light models *during* the heavy session; that is exactly what
   happened. The routers are independent processes with no shared budget. Until a heavy
   session also fences the light tier (stop it, or make it refuse loads), the failure mode is
   a silent kill of the heavy model mid-conversation — not an error a client can react to.

### Incident: the OOM of 2026-10-11 12:13

Light tier only, no heavy model involved. Four children were resident (qwen3.8, gemma-4-E4B,
gemma-4-E2B, Nimble -- the router was proxying the 2 s status probes to each) and at 12:12:41
something autoloaded GLM-4.7-Flash as the fifth; most likely pi-session-summary, which had been
pinned to it three minutes earlier. The kernel's OOM dump 13 s later shows the mechanism in one
line: `gpu_active:65559424kB` -- the GPU had pinned exactly the 62.5 GiB cap -- next to
`active_anon:0`, `zspages:61034356kB` and `Total swap = 262311356kB`. Every process' anonymous
memory had already been pushed into zram, and zram is RAM: `/dev/zram0` is sized at 125.1 GiB
(100 % of RAM, zstd), so the 58 GiB of compressed pages lived in the same 125 GiB the GPU was
pinning. With nothing left to reclaim, a global OOM killed chromium, steamwebhelper, spotify
and then the qwen3.8 child (`total-vm 70 GB`, `anon-rss 0`); the unit failed with `oom-kill`,
systemd restarted it empty, and every pi session lost its context.

Three lessons on top of the 2026-09-09 ones:

1. **"Swap used" is not relief here.** The 125 GiB swapfile sits at priority 0 behind the
   zram device, so under pressure the kernel compresses into RAM first and only reaches the
   disk once zram is full -- which, at 100 % of RAM, is never before the OOM. Count
   `zramctl` TOTAL as resident memory when budgeting.
2. **`--models-max` is the only knob that bounds GTT, and it counts models.** Five light
   children of this size is ~80 GiB demanded of 62.5. The unit now runs `--models-max 4`
   (the daily set, ~55 GiB measured/estimated in `light.ini`) until Phase 0 is really in
   effect.
3. **Host RAM is the other half of the budget.** The GTT pin comes out of the same 125 GiB,
   so with the GPU full there is ~60 GiB for the desktop, zram and every child's
   `cache-ram`. qwen3.8's prompt cache went from 32 to 16 GiB for that reason (the child
   measured 14.4 GiB RSS + 14.9 GiB swap the next day).

Follow-ups on 2026-10-12: `amdgpu` logged `Not enough memory for command submission!` at
12:25 and 13:08 with just qwen3.8 and GLM resident (32.5 + ~27 GiB) -- the same cap, one
model short of an OOM -- so GLM-4.7-Flash and qwen3.8's projector were moved to
`~/models/retired/` and the typing tier went to OpenRouter (`configs/pi`, `light.ini`).
Moving files under a running router is its own hazard: a sleeping child reloads from the
paths it was spawned with and aborts if they are gone (`server-context.cpp:1075`), so restart
the router before, not after, retiring a model.

### Which heavy model for what

Measured on this box (2026-09-09, llama.cpp `e2d2c0d6`, Vulkan). "Fits beside" = what the
light tier can still hold at the same time; the routers do not coordinate memory, so this is
the number that decides whether a heavy "brain" can drive light-tier workers.

| model | GPU (GTT) | host RSS | gen tok/s | prompt tok/s | fits beside |
|---|---|---|---|---|---|
| gpt-oss-120b MXFP4 + EAGLE3 | ~63 + small KV | — | *unmeasured; ~55 expected* | — | **GLM (27)** |
| Qwen3.8-Flash-Next IQ4_XS | 67 | 28 (PLE table, mmapped) | 27 | 58 (cold) | a 4B-class model only |
| GLM-5.3-Flash UD-Q2_K_XL | *unmeasured; ~101 GiB weights* | *unmeasured* | TBD | TBD | none |
| DeepSeek-V4-Flash chat-v2 | 91 | — | 16–17, flat | 107–144 | a 4B-class model only |

**Re-enabled 2026-09-27: Qwen3.8-Flash-Next and GLM-5.3-Flash.** Both are configured in the
heavy tier and are opt-in downloads because together they add roughly 190 GiB on disk. Qwen
uses the previously measured UD-IQ4_XS setup. GLM uses UD-Q2_K_XL so its roughly 101 GiB of
weights can fit on this 128 GiB box. Neither should be loaded beside the light tier; run
`los-drain` before loading either one. GLM-5.3-Flash needs the upstream GLM-5-Next llama.cpp
support PR until that support lands in master.

Reading: for *agentic* work — an orchestrator that emits plans/briefs/tool calls and fans out
to workers — generation speed and room for GLM dominate, which points at gpt-oss. Flash-Next
is the capable solo model. DeepSeek (two-bit experts on most layers, `np = 1`, 32k) is a
one-shot deep reviewer, not a loop; it is the largest-capability model here, just the slowest
to talk. Parallel small agents are cheap on this APU because decode is bandwidth-bound and
continuous batching shares the weight stream — fan out onto ONE small model with `np` ≥ the
agent count, never onto several small models.


## The four findings that drive this runbook

1. **The GPU can only address 62.5 GiB, so the 90.9 GiB DeepSeek cannot load at all.**
   `mem_info_gtt_total` = 67152236544, and `ttm.pages_limit` = 16394586 pages — both the default
   "half of RAM" cap, not a memory shortage. BIOS UMA is already at the ideal 512 MB
   (`mem_info_vram_total` = 536870912), so it's a one-line kernel-cmdline fix. **Nothing else here
   matters until Phase 0 is done.** This also bites the light tier, not just DeepSeek: with five
   children resident, `mem_info_gtt_used` sits near 50 GiB of the 62.5 GiB cap and the box swaps.
2. **`llama-server` has a built-in router mode, already present in this build**
   (`tools/server/server-models.cpp`). It serves many models from one port, autoloads on demand,
   isolates each model in a child process, and supports resumable SSE streams. This replaces both the
   fzf-relaunch flow and any need for llama-swap — see Phase 1.
3. **`los` couldn't see the DeepSeek model anyway** — the original launcher enumerated
   the old daemon's model list only, and a 90.9 GiB hand-quant will never be in that daemon's
   registry. Router mode (finding 2) removed that constraint, and the old daemon has since been
   retired outright.
4. **Mainline llama.cpp already supports the model and ships speculative decoding for it.**
   `LLM_ARCH_DEEPSEEK4` and `llama_model_deepseek4` are in `src/` at b10524, so the "you need the
   nisparks fork" advice is obsolete. And `common/arg.cpp` carries
   `COMMON_SPECULATIVE_TYPE_DRAFT_DSPARK` / `DRAFT_DFLASH` with HF sidecar auto-discovery.
   Speculation is the one lever that moves decode on a bandwidth-bound APU (~120 GB/s LPDDR5X), and
   it's likely what separates the 13 t/s and 32 t/s figures people report for this model on this
   chip.

## Backend choice: not Vulkan-only

The split on gfx1151 is by phase _and_ context depth.

| Backend               | pp512   | tg128  | pp512 @ 130k depth |
| --------------------- | ------- | ------ | ------------------ |
| Vulkan RADV           | 755 t/s | 85 t/s | **17 t/s**         |
| Vulkan AMDVLK         | 742     | 82     | 10.7               |
| ROCm (tuned, rocWMMA) | 659     | 68     | **51 t/s**         |

(Qwen3-30B-A3B UD-Q4_K_XL; see sources.) Short-context interactive chat wants Vulkan; long-context
agent loops want ROCm+rocWMMA. RADV also has a **4 GiB per-allocation cap** that has specifically
broken 90 GB+ models (llama.cpp #13024) — a second reason to keep a HIP build around for the
DeepSeek tier.

---

## Retiring the old inference daemon

Nothing served through it once router mode landed: its daemon sat resident doing nothing while
its store held ~95 GB duplicating `~/models`. It also lagged upstream llama.cpp by weeks on new
architectures, which is the opposite of what this box is for.

It was **not** a managed package — no such entry in `pacman -Qq`; the binary came from
upstream's install script in `/usr/local/bin`, and the service was a **system** unit, not a
`--user` one (with a hand-written `service.d/override.conf` pinning its context-length and
KV-cache-type env vars, which `disable` alone does not remove). In the commands below, `<d>` is
the retired daemon's name — its unit, binary, lib dir, service user and `~/.<d>` store all share
it:

```bash
sudo systemctl disable --now <d>.service
sudo rm -f /etc/systemd/system/<d>.service /usr/local/bin/<d>
sudo rm -rf /etc/systemd/system/<d>.service.d   # the override drop-in
sudo rm -rf /usr/local/lib/<d>                  # bundled libs, incl. its private rocm_v7_2
sudo systemctl daemon-reload
sudo userdel <d> 2>/dev/null                    # service user the installer creates
rm -rf ~/.<d>                                   # the weights
```

**The repo-side cleanup below landed first; the machine-side commands above were not actually run
until 2026-09-12.** Until then the daemon was still resident on this box (`Restart=always`,
34.5 GB peak RSS, 4h53m of CPU burned serving nothing). Check the unit's state on the machine,
not with the repo state — a clean repo does not mean a clean machine.

Deleting the `~/.<d>` store was free of data risk and freed **no** real disk: by then the store
held one model (`qwen3.8:latest`, 17 GB) whose two blobs were *both* hardlinks (`-links 2`) shared
with `~/models/light/qwen3.8/`, so `du` double-counted them and the delete only dropped one link
each. Verify before any such delete — nothing in the store should have `-links 1`:

```bash
find ~/.<d> -type f -links 1 -printf '%s %p\n'   # must be empty
```

Repo-side, this removed the old-daemon server wrapper and `los-pick`, `_los_free_memory` **and
its call site in `_los_router`** (deleting the function alone would have broken `los` and
`los-server-heavy`), `codeai`/`speakai`/`pie_score`, the macOS context-length `launchctl setenv`
and `los-free`, and the unused `variants/debian/Modelfile`. Nothing in any `setup.sh` installed
the old daemon, so there is no risk of `setup.sh` reinstating it. As of 2026-09-12 there are
**zero** references left in `setup.sh`, `utils.sh` or any `variants/*` profile (the old
`framework-ryzen` variant, whose setup removed a legacy daemon-named RGB unit, is itself gone).
Re-check the whole repo with (the bracket keeps this check itself clean):

```bash
grep -rni 'o[l][l]ama' . --exclude-dir=.git --exclude-dir=node_modules   # must print nothing
```

The two former false positives are fixed too: the pi web-search package is gone from
`configs/pi/.pi/agent/settings.json` (and uninstalled from `~/.pi/agent/npm`), and the
`com.zeachco.llama-router.plist` comment no longer names it.

---

## Phase 0 — Unlock GTT (reboot; blocks everything)

> **Status: APPLIED 2026-11-04.** `/etc/limine-entry-tool.d/amdgpu-gtt.conf` + `limine-update`,
> rebooted and verified: `/proc/cmdline` carries `amdgpu.gttsize=131072 ttm.pages_limit=31457280`
> and `mem_info_gtt_total` = 134297145344 (125 GiB). Light-tier budget notes below that cite
> the 62.5 GiB cap are historical from here on. Do NOT raise the light tier's `--models-max` back to 5:
> the plan (2026-11-04) is to run GLM-5.3-Flash + GLM-4.7-Flash on the heavy router instead
> of qwen3.8, which needs the unlocked cap for itself. Step one is a measured load of 5.3
> alone (`los-drain`, `los-load GLM-5.3-Flash`); only if it lands well under ~95 GiB does
> the heavy service get `--models-max 2` and a smaller `[GLM-4.7-Flash-UD-Q4_K_XL]` KV
> (c=32768, np=1, ~18 GiB) beside it. History: the drop-in was first staged on the previous install and wiped by the
> 2026-09-14 reinstall; the 62.5 GiB cap is what the 2026-10-11 OOM hit.

Cmdline is assembled by **limine-entry-tool**, not read from `/etc/kernel/cmdline`.

`/etc/default/limine` sets the base with the `+=` operator:

```
KERNEL_CMDLINE[default]+="cryptdevice=... rw rootfstype=btrfs"
```

and per `limine-entry-tool.conf`, using `+=` there makes the tool **ignore
`/etc/kernel/cmdline` and `/proc/cmdline` outright**. Editing `/etc/kernel/cmdline` on this box
is a silent no-op no matter how many times `limine-update` runs. (Cost weeks here: the args sat
in `/etc/kernel/cmdline` from ~2026-08 until 2026-09-04 while GTT stayed at the 62.5 GiB default.)

Add a drop-in instead, matching the existing `resume.conf` / `rtc-alarm.conf` pattern:

```bash
pkexec tee /etc/limine-entry-tool.d/amdgpu-gtt.conf >/dev/null <<'EOF'
KERNEL_CMDLINE[default]+=" amdgpu.gttsize=131072 ttm.pages_limit=31457280"
EOF
pkexec limine-update
```

Use `pkexec`, not `sudo` -- there is no tty on this box for a `sudo` password prompt, so
`sudo limine-update` fails silently in a non-interactive context. hyprpolkitagent answers pkexec.

**Verify the UKI before rebooting** -- `limine-update` reporting success only means it built an
image, not that it picked up your parameters:

```bash
pkexec objcopy -O binary --only-section=.cmdline \
  /boot/EFI/Linux/omarchy_linux-omarchy.efi /dev/stdout | tr -d '\0'
```

(The UKI is `omarchy_linux-omarchy.efi` on the 2026-11 install; `/boot/EFI/Linux` is root-only,
so list it with `pkexec ls`.) Then after the reboot, verify both -- the first catches a cmdline that never made it in, the
second catches a param the running kernel rejected:

```bash
grep -o 'ttm.pages_limit=[0-9]*' /proc/cmdline
cat /sys/class/drm/card1/device/mem_info_gtt_total   # expect ~128 GiB, not 67152236544
```

`/sys/module/amdgpu/parameters/` has no `gttsize` entry even when the param took effect -- it is
declared with perm 0, so sysfs never exposes it. Use `modinfo amdgpu | grep gttsize` to confirm the
param still exists on a new kernel; check GTT via `mem_info_gtt_total`, never via sysfs params.

128 GiB GTT cap / 120 GiB TTM page cap. These are _caps_, not reservations — nothing is taken from
the OS.

- Leave BIOS UMA at 512 MB. Raising it _reduces_ usable memory.
- Do **not** add `amd_iommu=off` — it disables the NPU and breaks suspend, for a couple of benchmark
  points.

## Phase 1 — Router mode: one port, many models

Launch `llama-server` **without** `-m` and it starts as a router: it loads no model, never touches
the GPU (`server.cpp:134`), and spawns a **child process per model**, forwarding each request by the
`"model"` field in the JSON body (or `?model=` on GET endpoints). Models autoload on first request.

Why this fits the priorities:

- **Flexibility** — switch models by name, no restart. Per-model flags live in a git-tracked INI.
- **Stability** — one model per child process, so a crash or OOM kills that child, not the router,
  not the other models, not the endpoint.
- **Long sessions** — resumable SSE streams (see Phase 6) keep a generation alive across client
  disconnects.

Management endpoints: `POST /models/load`, `POST /models/unload`, `DELETE /models`, and
`GET /models/sse` for a live status feed.

### Two sharp edges

- **`--models-max` defaults to 4.** The router counts _models_, not _bytes_, and knows nothing about
  the GTT budget. Four loaded models with a 90.9 GiB one among them is an instant OOM. This is why
  there are two launchers below rather than one.
- **Cached models are always enumerated** (`server-models.cpp:506`, unconditional), before
  `--models-dir` and `--models-preset`. Filtering the big model out of a tier therefore means
  controlling `LLAMA_CACHE` as well as the model directory.

### Directory split

Filtering is by directory, which is the only mechanism the router gives us:

```
 ~/models/
 ├─ light/                              # ≤ ~45 GB, several can coexist (the 87 GiB Flash-Next is the exception)
 │   ├─ Qwen3-Coder-Next-UD-Q4_K_XL/
 │   ├─ Qwen3.8-Flash-Next/             # 3 shards, UD-IQ4_XS, ~87 GiB
 │   └─ GLM-4.7-Flash-Q4_K_M.gguf
 └─ heavy/                              # one at a time
     ├─ DeepSeek-V4-Flash-chat-v2/      # move the existing dir here
     └─ gpt-oss-120b-MXFP4.gguf         # ~63 GB — also heavy
```

Multi-shard and multimodal models go in a **subdirectory**; single files sit at top level. The
existing `DeepSeek-V4-Flash-chat-v2/` already has the right shape — just `mv` it under `heavy/`.

### The two launchers

**Implemented** in `llamacpp/shared/_llama.sh`. There are now **three** launchers, not two — the
cheap tier was split out onto :7071 (see "The cheap tier" below). The original fzf launcher over
the old daemon's model list and the `_los_free_memory` helper that stopped its resident runners
were both deleted when it was retired.

```bash
LOS_CONF_DIR="${LOS_CONF_DIR:-$HOME/dotfiles/llamacpp/archlinux}"

_los_router() {
  local tier="$1" max="$2"; shift 2
  ensure_llama_cpp || return 1
  LLAMA_CACHE="$HOME/.cache/llama.cpp-$tier" \
    "$LLAMA_CPP_BUILD/bin/llama-server" \
      --models-dir "$HOME/models/$tier" \
      --models-preset "$LOS_CONF_DIR/$tier.ini" \
      --models-max "$max" \
      --host 127.0.0.1 --port "${LOS_PORT:-7070}" \
      -to 3600 \
      "$@"
}

# Small/medium models, up to 5 resident -- matches llama-router.service's --models-max.
# DeepSeek-class is excluded by directory.
los-server-light() { _los_router light 5 "$@"; }

# One model at a time, the big ones.
los-server-heavy() { _los_router heavy 1 "$@"; }

# High-frequency shell traffic only, on its own port. See "The cheap tier".
los-server-cheap() { LOS_PORT="${LOS_PORT:-7071}" _los_router cheap 1 "$@"; }
```

`los-server-light` binds :7070, `los-server-cheap` :7071 and `los-server-heavy` :7072 — the same ports as the three
systemd units, so a foreground run of any tier behaves like its service. Run `los-drain` before a
heavy session: the routers do not coordinate memory (see "The heavy tier" below).
Extra args pass straight through, and children inherit the router's argv _and_ environment, so
`GGML_VK_FORCE_MAX_ALLOCATION_SIZE=… los-server-heavy` works as expected.

Separate `LLAMA_CACHE` per tier is what stops an `-hf` pull in one tier from showing up in the other.

### The cheap tier

`llama-router-cheap.service` on **:7071**, one model, loopback only. It is an *isolation*
boundary, not a performance tier, and the reason is a specific property of the router's
eviction:

- The victim is chosen by **pure LRU on `last_used`** — `pick_victim()` in
  `tools/server/server-models.cpp` — skipping only models that are mid-request or not yet ready.
- There is **no way to protect a model.** The `pin` preset key ("do not unload this model if
  models_max is exceeded") is *commented out* in `common/arg.cpp`.
- `last_used` is refreshed on every proxied **POST** (`proxy_request(..., update_last_used=true)`;
  `proxy_get` passes `false`, so `/slots` and `/metrics` polling is harmless — the RGB daemon is
  not a factor).

So the high-frequency POST callers — `summarize()` and `tab_autoname()` in
`variants/shared/_ai_tools.sh`, which fire on every herdr tab rename — kept the small model
permanently freshest and made the largest resident model the eviction victim during any idle gap
in a coding session. A tab title cost a multi-minute reload of qwen3.8.

Lowering `--models-max` does **not** fix this; it makes it worse, by turning a memory problem
into constant reload thrash. And at capacity the router does not fail fast, it *queues*
(`join()`: "models_max reached, request … queued at position"), so with `-to 3600` and a client
that has disabled its own timeout the symptom is an indefinite hang rather than a clean 503.

The fix is to take that traffic off the router entirely:

```bash
# ~/models/cheap holds symlinks, not copies. The mmproj sidecar is deliberately
# NOT linked: llama.cpp disables prefix cache reuse on any multimodal model, and
# this tier wants that reuse far more than it wants vision.
mkdir -p ~/models/cheap/gemma-4-E2B-it
ln -s ~/models/light/gemma-4-E2B-it-GGUF/gemma-4-E2B-it-Q4_K_M.gguf \
      ~/models/cheap/gemma-4-E2B-it/
```

The directory name **is** the model id, and `gemma-4-E2B-it` is exactly
`SUMMARIZE_MODEL`'s default, so `_ai_resolve_model()` takes its exact-match branch instead of
the case-insensitive substring fallback that exists to paper over the Linux/macOS naming split.

`variants/archlinux/profile.sh` exports `AI_LLAMA_URL=http://127.0.0.1:7071`; `_ai_url()`
resolves it at call time, so no shell helper needed a code change. It is set in the archlinux
profile rather than the shared one on purpose — the macOS box runs a single router and no cheap
tier, so there `AI_LLAMA_URL` stays unset and `_ai_url()` falls back to `LOS_URL` on :7070.

Two rules to keep this working:

1. **Do not add this port as an opencode or pi provider**, and do not point a fan-out subagent
   loop at the light tier's small models. Either move puts the eviction race back.
2. `gemma-4-E2B` stays present in `~/models/light` (auto-discovered from `--models-dir` with the
   `[*]` defaults) so the vision path still works there. Only its text weights are symlinked into
   the cheap tier.

Measured on the first cold start: 12s from request to completion including the ~3 GiB load —
comfortably inside `SUMMARIZE_TIMEOUT` (60s) and opencode's 300s `headerTimeout` default.

### Presets

`llamacpp/archlinux/light.ini` and `llamacpp/archlinux/heavy.ini`. Keys are CLI args without leading dashes;
short forms (`c`, `ngl`) and env-var names (`LLAMA_ARG_*`) work too. Precedence: router CLI args >
model section > `[*]` global section.

```ini
; llamacpp/archlinux/light.ini
version = 1

[*]
ngl = 999
fa = on
jinja = true
c = 65536
np = 2

[Qwen3-Coder-Next-UD-Q4_K_XL]
c = 262144
np = 2
```

```ini
; llamacpp/archlinux/heavy.ini
version = 1

[*]
ngl = 999
fa = on
jinja = true
no-warmup = true          ; large models hit allocator failures during warmup

[DeepSeek-V4-Flash-chat-v2]
c = 32768                 ; start here, then size up per Phase 2
np = 1
cache-type-k = q8_0
cache-type-v = q8_0       ; must equal k for deepseek4/MLA
```

Section names must match the ids the router assigns, so confirm against `GET /v1/models` rather than
guessing from filenames. Three keys are preset-only and not CLI args: `load-on-startup`,
`stop-timeout` (seconds before force-kill on unload, default 10), `dedup-cache-models`.

**Implemented**: the light tier runs as a systemd **user** service
(`~/.config/systemd/user/llama-router.service`, `WantedBy=default.target`), so hours-long loops
survive terminal exit. Installed by `llamacpp/archlinux/install.sh` (called from
`variants/archlinux/setup.sh`), which skips itself if `llama-server` has not been built yet. The
unit sets `CPUQuota=90%` by default — leaves headroom for the desktop during CPU-side work (warmup,
tokenization, anything not offloaded to the GPU). It also passes `--threads`/`--threads-batch` at
half of `nproc` by default, capping ggml's own thread pool the same way CPUQuota caps the cgroup.
Override either with `LOS_CPU_QUOTA=<percent>` / `LOS_THREADS=<n>` `bash
llamacpp/archlinux/install.sh` to re-render, or `systemctl --user edit
llama-router.service` to override `CPUQuota=` directly without touching the tracked template. The
same `LOS_THREADS` default applies to the manual `los-server-light`/`los-server-heavy` launchers in `_llama.sh`. The
heavy tier stays a manual `los-server-heavy` invocation, never a service, since it is mutually exclusive
with the light tier on :7070.

## Phase 2 — Size the context for a 90.9 GiB model

Budget: 125.08 GiB total, ~113 GiB free at idle, minus 90.9 GiB of weights → roughly **14–20 GiB**
for KV cache, compute buffers, and the Hyprland session. The old `LOS_CTX=131072 --parallel 2`
default was sized against a 27B model (~23.6 GiB GTT, per the existing comment in `_llama.sh`) and
will not survive here.

Measure, then write the result into `heavy.ini`:

1. Start at `c = 32768`, `np = 1`, with `no-warmup = true`. If RADV throws _"requested buffer size
   exceeds device memory allocation limit"_, set `GGML_VK_FORCE_MAX_ALLOCATION_SIZE=4294967295` —
   4 GiB is RADV's ceiling and going above it fails differently.
2. Read `llama_kv_cache: … KV buffer size` and `common_memory_breakdown_print` from the child's log,
   divide by 32768 for GiB/token, then scale `c` to fill the budget leaving ~8 GiB of desktop
   headroom.
3. **KV quant constraint:** `src/llama-context.cpp:3591` rejects `type_k != type_v` for MLA /
   `DEEPSEEK4`. Quantize both or neither; the asymmetric split some guides suggest will refuse to
   start.
4. Keep `np` and `c` moving together. `np` divides `c` between slots, and leaving it unset lets
   llama-server pick 4 slots that each advertise the full `c` while sharing it — concurrent agent
   requests then starve the cache and get a 500 `Context size has been exceeded.` that also wipes
   every active slot's prompt cache. (This is the reasoning already documented in `_llama.sh`; it
   applies per-child in router mode.)
5. Leave mmap at default for the first load. `--mmap 0` is often recommended for Strix Halo, but at
   90.9 GiB of 125 GiB a non-mmap load risks a transient double-copy. Watch `free -g` buff/cache and
   `mem_info_vram_used` during load; only switch if load time is unacceptable. With
   `zswap.enabled=0` and 250 GiB of disk swap, any spill becomes thrash, not slowdown.

## Phase 3 — Speculative decoding (biggest speed win; do before backend tuning)

Set these as preset keys so they apply per model rather than per launch.

- **DSpark/DFlash sidecar for DeepSeek V4 Flash.** Auto-discovery only fires for HF-cache-resolved
  models, and this one is a local file, so both keys are required: `model-draft = /abs/path` plus
  `spec-type = <name>`. Get the accepted type strings from `llama-server --help | grep -A3 spec-type`
  rather than guessing; `dspark` outranks `dflash` when both exist (`common/arg.cpp:552`). Sharded
  drafts _need_ an explicit `spec-type`, since inference only reads the first split's metadata
  (`common/arg.cpp:565`).
- **Ngram speculation needs no draft model at all** — a free win on coding loops, where output
  re-emits large spans of the prompt: `spec-ngram-mod-n-max`, `spec-ngram-mod-n-match`,
  `spec-ngram-simple-size-n` / `-m`. Try it in the `[*]` section of _both_ INIs.
- Tune `spec-draft-p-min` / `spec-draft-n-max` against the acceptance counters the server exports:
  `llamacpp:spec_decode_num_draft_tokens_total` vs `…_num_accepted_tokens_total` on
  `GET /metrics?model=<name>`. Keep speculation only where acceptance beats baseline.

## Phase 4 — Second build: HIP + rocWMMA

Keep `build/` (Vulkan) and add `build-hip/` so backends can be A/B'd without rebuilding. ROCm is
**not** installed system-wide — it used to be reachable only via the old daemon's bundled
`rocm_v7_2`, and with that daemon retired there is no ROCm on the box at all — so this pulls a
large SDK (Arch `extra`
currently carries 7.2.4, including `rocwmma`):

```bash
sudo pacman -S rocm-hip-sdk hipblas rocblas hipblaslt
cmake -S ~/dev/llama.cpp -B ~/dev/llama.cpp/build-hip \
  -DGGML_HIP=ON -DAMDGPU_TARGETS=gfx1151 -DGGML_HIP_ROCWMMA_FATTN=ON -DCMAKE_BUILD_TYPE=Release
cmake --build ~/dev/llama.cpp/build-hip -j
```

- `GGML_HIP_ROCWMMA_FATTN=ON` is what produces the long-context win; without it ROCm isn't worth the
  disk space.
- Test `GGML_HIP_NO_VMM` both ways. One Strix Halo writeup needed `-DGGML_HIP_NO_VMM=OFF` to reach
  GTT, then needed `--no-warmup` to survive the VMM allocator. The old daemon's bundled build
  runs `NO_VMM = 1` and still saw 62.5 GiB — confirming that cap is the kernel's, not this flag's.
- Watch for **llama.cpp #17917**, a ROCm 7.x prompt-processing regression on Strix Halo (you'd be on
  7.2.4). If measured pp at depth doesn't beat Vulkan, that's why — stay on Vulkan and revisit.
- A router runs **one binary**, so per-model backend choice isn't a preset key. Mixing backends means
  two routers on two ports (`LLAMA_CPP_BUILD=~/dev/llama.cpp/build-hip LOS_PORT=7072 los-server-heavy`), not
  two presets.

## Phase 5 — Model set

Download the router models into the tier directories under `~/models/` with
`llamacpp/archlinux/fetch-models.sh`. The same recipe also keeps the non-router Laya
encoder model at `~/models/laya`, and the `Bespoke-Nimble-9B-v3` decision model in the
light tier.

**`Bespoke-Nimble-9B-v3` is a classifier, not a chat model.** It is a llama.cpp decision
model (`ggml-org/Bespoke-Nimble-9B-v3-GGUF`, Q4_K_M, 6.32 GiB) whose GGUF carries
`<arch>.decision.type = nimble`. The light router reports it in `/v1/models` with
`architecture.output_modalities = ["decisions"]` straight from the GGUF metadata, and pi's
built-in `llama.cpp` provider lists it **only** as a classifier — it answers through
llama.cpp's `/v1/systemone` endpoint (the `typesafe-system-one` API) and never appears in
`/model`. `bin/llamacpp-sync` therefore keeps decision models out of the chat defs it writes
to `models.json` and `opencode.json`; pi discovers them from the router itself.

Two consequences worth knowing. First, pi only sees local classifiers while it is logged
into the built-in `llama.cpp` provider (`/login llama.cpp` pointed at `http://127.0.0.1:7070`,
or `LLAMA_BASE_URL` in the environment) — the `llamacpp` provider in `models.json` is chat
only. Second, because it shares the light router's `--models-max 5` and pure-LRU eviction, a
classify call that has to load it can evict `qwen3.8` and cost a multi-minute reload of the
default model. If that becomes a problem, the answer is a dedicated classifier router using
the cheap tier's isolation pattern, not raising `--models-max`.

**Every GGUF under `~/models` must have a line in that script.** This includes Laya, even
though it is not loaded by llama.cpp. It did not used to, and the
gap was invisible: `qwen3.8` — the default model for `opencode`'s `model`/`small_model`, four of
its agents, and pi's `defaultModel` — existed only as a **hardlink out of the old daemon's blob
store** (`find -links +1` shows the two shared inodes). Retiring that daemon would have left no
recipe for the
most important model on the box. `bin/llamacpp-audit` now enforces the invariant.

Two standing exceptions:

- **`qwen3.8` is fetched with `fetch_dir_model`, not `fetch`.** The pair on this box is a
  legacy quant (plain `Q4_K_M` named `qwen3.8-Q4_K_M.gguf`, 16810714464 bytes, projector
  931146016) where the recipe yields unsloth's `UD-Q4_K_M` and a 927607488-byte projector. Plain
  `fetch` would see both size mismatches and replace a working, self-consistent pair — and a
  second model GGUF in that directory would make the id resolve nondeterministically, since
  `scan_subdir()` takes whichever non-`mmproj` GGUF it iterates last. The guard skips the whole
  directory when it already holds a model. A fresh machine gets the unsloth pair; the id is
  `qwen3.8` either way, because it is the directory name.
- **DeepSeek V4 Flash is in the heavy fetch recipe.** Its chat-v2 mixed quant is published in
  `antirez/deepseek-v4-gguf`; every fetch picker includes it. Selecting it starts a 90.9 GiB
  download.

The **heavy tier appears in the fzf choice**, because its frontier model files are not
necessarily on disk and downloading the full set would add roughly 250 GB. The fetch script
itself keeps the tier behind `LOS_FETCH_HEAVY=1` so direct recipe runs cannot start it by
accident.


| Tier            | Model                                     | Quant                   | Size     | Expected                       | Role                                                                                                                                   |
| --------------- | ----------------------------------------- | ----------------------- | -------- | ------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------- |
| **Workhorse**   | `gpt-oss-120b` (117B-A5.1B)               | MXFP4                   | ~63 GB   | ~55 t/s tg                     | Default chat + agentic coding; best capability-per-token-rate here. Goes in `heavy/`.                                                   |
| ~~Loop engine~~ | ~~`unsloth/Qwen3-Coder-Next-GGUF`~~       | —                       | —        | —                              | **Removed.** `c901081` deleted the file and its `light.ini` section but left `generate-code` pointing at it; the router then held a child with `--alias` and no `--model`, stuck `loading` forever and — since `pick_victim()` skips models that are not ready — permanently holding one of five `--models-max` slots. `generate-code` then targeted GLM-4.7-Flash until that was retired too (2026-10-12); it now targets qwen3.8. |
| **Next arch**   | `unsloth/Qwen3.8-Flash-Next-GGUF` (125B+51B-A6B) | UD-IQ4_XS        | ~87 GiB  | TBD (6B active)                | Qwen4-preview arch: Gated DeltaNet + QSA hybrid attention (`qwen4exp`, llama.cpp master since 2026-09-05). Served text-only: the repo also ships an mmproj and MTP draft heads, neither wired — see the `heavy.ini` section for the MTP recipe and why it waits for Phase 0. |
| **Frontier**    | `unsloth/GLM-5.3-Flash-GGUF` (320B-A18B)  | UD-Q2_K_XL              | ~101 GiB | TBD                            | Multimodal GLM-5 Next architecture; heavy tier only, requires upstream PR #27754 until merged. |
| ~~Fan-out~~     | ~~`GLM-4.7-Flash` (30B class)~~           | ~~UD-Q4_K_XL~~          | 16.32 GiB | —                              | **Retired 2026-10-12.** ~27 GiB resident (17 weights + 202752-token MLA KV) beside qwen3.8's 32.5 GiB overflows the 62.5 GiB GTT the running kernel allows: fifth child in the 2026-10-11 OOM, then `amdgpu` "Not enough memory for command submission" twice on 2026-10-12 with only the two resident. Parked in `~/models/retired/`; the typing tier is on OpenRouter. **Reinstated 2026-11-04 on the heavy tier** (`~/models/heavy`, `heavy.ini`): loads alone on :7072 by request, never beside the light set. |
| **Capability**  | existing DeepSeek V4 Flash 284B-A13B      | custom IQ2_XXS/Q4_K mix | 90.9 GiB | ~13 t/s, more with speculation | Hard planning/architecture steps only — ~155 t/s prefill means a 20k-token turn costs ~2 min before the first token. Not a loop engine. |

Middle sizes are estimates from parameter count; DeepSeek and GLM are measured off disk.

### Per-slot context is not `--ctx-size`

`--ctx-size` sizes the whole KV **pool**. Without `--kv-unified` the router splits it across
`--parallel` slots, so one conversation gets `c/np`, and llama.cpp caps a slot there
(`server-context.cpp`, `llama_n_ctx_seq`). Under `--kv-unified` there is one shared pool and
every slot's `n_ctx_slot` is the full `c`, at the same total allocation.

This matters because clients advertise a context window, and advertising more than a slot
actually gets fails with `ERROR_TYPE_EXCEED_CONTEXT_SIZE` partway through a conversation rather
than refusing up front. Two ways it went wrong here:

- `bin/llamacpp-sync` derived pi's `contextWindow` straight from `--ctx-size`, overstating every
  model by a factor of `np`. It now computes the per-slot value (`per_slot_context()`).
- Raising `np` on a section without adding `kv-unified` silently divides the per-slot ceiling.
  `[GLM-4.7-Flash-UD-Q4_K_XL]` at `c=131072, np=4` yields 32768/slot, well under the 65536
  opencode advertises and the 131072 pi advertises — hence `kv-unified = true` on that section.

`bin/llamacpp-audit` checks this invariant across `light.ini`/`cheap.ini`/`heavy.ini` and both
client configs, including models with no INI section that inherit `[*]` via `--models-dir`.

## Phase 6 — Clients: picking a model on the fly

The router's model id is the only handle you need. Get the exact ids first — everything below uses
them verbatim:

```bash
curl -s localhost:7070/v1/models | jq -r '.data[].id'
```

Ids come from the directory/preset entry name, not the filename, so check rather than guess.

### curl / any OpenAI-compatible client

The model is a normal request field — no restart, no reconfiguration:

```bash
curl -s localhost:7070/v1/chat/completions -H 'Content-Type: application/json' -d '{
  "model": "Qwen3-Coder-Next-UD-Q4_K_XL",
  "messages": [{"role":"user","content":"hello"}],
  "cache_prompt": true
}'
```

- **GET endpoints take it as a query param instead**, URL-encoded:
  `curl -s 'localhost:7070/props?model=DeepSeek-V4-Flash-chat-v2'`. `/metrics` returns 400
  `model name is missing from the request` without it.
- **Autoload per request:** append `?autoload=false` to refuse loading a model that isn't resident
  (useful in a loop that must not stall for a 90 GiB load), or `?autoload=true` to force it when the
  router was started with `--no-models-autoload`.
- **Pre-load / evict explicitly** instead of waiting for the first request:
  `curl -X POST localhost:7070/models/load -d '{"model":"..."}'`, and `POST /models/unload` to free
  memory before switching tiers.

### opencode

`~/.config/opencode/opencode.json` — the keys of the `models` map _are_ the ids sent upstream, so add
one entry per router model. Reference them elsewhere as `provider/model`:

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "provider": {
    "llamacpp": {
      "npm": "@ai-sdk/openai-compatible",
      "name": "llama.cpp",
      "options": {
        "baseURL": "http://127.0.0.1:7070/v1",
        "timeout": false,        // a 90 GiB first load outlasts the default timeout
        "headerTimeout": false
      },
      "models": {
        "Qwen3-Coder-Next-UD-Q4_K_XL": {
          "name": "Qwen3 Coder Next",
          "limit": { "context": 262144, "output": 32768 },
          "tool_call": true
        },
        "DeepSeek-V4-Flash-chat-v2": {
          "name": "DeepSeek V4 Flash",
          "limit": { "context": 32768, "output": 8192 },
          "tool_call": true,
          "reasoning": true
        }
      }
    }
  },
  "model": "llamacpp/Qwen3-Coder-Next-UD-Q4_K_XL",
  "small_model": "llamacpp/GLM-4.7-Flash-Q4_K_M"
}
```

Switching on the fly, in order of convenience: the TUI model picker, `--model
llamacpp/<id>` on the CLI, or a per-agent `model` override in the `agent` section. `small_model`
routes cheap work (title generation) to the fan-out tier — worth pointing at the smallest model so it
never wakes a big one.

The `models` map is not maintained by hand: `bin/llamacpp-sync`
rebuilds it from `/v1/models` for every `llamacpp*` provider, which is what keeps
`limit.context` at the per-slot truth instead of the placeholder it used to drift to. It splices
only that one object, so the comments and the `agent`/`mcp` blocks around it survive; every other
key of an entry it finds — `name`, `tool_call`, a hand-set `reasoning` — is left alone.

### pi

`pi` has first-class support for exactly this setup — its docs call the endpoint "the router URL":

```
/login llama.cpp        # prompts for the router URL, default http://127.0.0.1:7070
/model                  # pick among the router's models
/llama                  # load one first, if started with --no-models-autoload
```

Or non-interactively:

```bash
export LLAMA_BASE_URL=http://127.0.0.1:7070
export LLAMA_API_KEY=noop
pi
```

`/model` reads the live model list from the router, so a model added to a preset shows up without
touching pi's config.

### herdr

`herdr` is a terminal workspace manager, not an LLM client — it starts _other_ agents in panes
(`--kind` accepts `pi`, `opencode`, `claude`, `codex`, …). There is no base URL or model to
configure in `config.toml`; the model comes from whichever agent runs in the pane, and per-launch
overrides pass through after `--`:

```bash
herdr agent start planner --kind pi --pane <id> -- --model DeepSeek-V4-Flash-chat-v2
```

That's the clean way to run a heavy planner in one pane and a light loop agent in another — both
against the same router, each naming its own model.

### Long sessions: resumable streaming

This is the answer to "long loops must not die". Send an `X-Conversation-Id` header on
`POST /v1/chat/completions` and the generation keeps running server-side when the socket drops —
while attached, peer disconnect is deliberately ignored and only `DELETE /v1/stream?conv_id=<id>`
stops it.

- Reattach: `GET /v1/stream?conv_id=<id>&from=N` (replays from offset N, then goes live).
- Status: `POST /v1/streams/lookup` with `{"conversation_ids": [...]}`. There is deliberately no
  listing route.
- Router mode proxies all three through a `conv_id → child` map; the id may carry a `::model` suffix
  for direct routing.

Two limits: the replay buffer is a **4 MiB ring** (oldest bytes dropped first; an offset below the
dropped prefix returns 400), and it is opt-in per request — only clients that send the header
benefit, which in practice means the custom programmatic client. Set `cache_prompt: true` there too;
for multi-turn loops prompt caching is the biggest win after speculation, since it stops re-prefilling
the whole conversation each turn.

## Verification

1. `cat /sys/class/drm/card1/device/mem_info_gtt_total` → ~128 GiB after the Phase 0 reboot.
2. `los-server-light`, then `curl -s localhost:7070/v1/models | jq -r '.data[].id'` → the light tier only, with
   **no DeepSeek entry**. That absence is the test that the directory + `LLAMA_CACHE` filtering works.
3. `killport 7070; los-server-heavy`, then the same call → DeepSeek present. Send it a request and confirm
   it loads. **Loading at all is the proof Phase 0 worked.** Check the child log for full offload: no
   CPU buffer for weight tensors, `llama_prepare_model_devices` reporting >100 GiB free.
4. A `/v1/chat/completions` call with a tool definition → well-formed `tool_calls` (validates
   `--jinja` against the deepseek4 template).
5. Autoload/LRU: on `los-server-light`, request two different models in sequence and watch `GET /models/sse`
   report `loading` → `loaded`, and the LRU unload once `--models-max` is hit. Confirm `free -g`
   returns to baseline after an unload.
6. On-the-fly switch: same curl twice with different `"model"` values, and an opencode session
   switching models mid-conversation without restarting the server.
7. Resumable stream: start a long generation with `X-Conversation-Id: test1`, kill the client
   mid-stream, then `GET /v1/stream?conv_id=test1&from=0` and confirm the generation continued.
8. `llama-bench -m <model> -p 512 -n 128 -fa 1 -ngl 999 -d 0 -d 32768 -d 131072` on **both** builds
   for the workhorse tier. The depth-131072 prefill row decides the default backend; record all rows.
9. Speculation A/B: same prompt with and without sidecar/ngram keys, comparing decode t/s and the
   `spec_decode_*` metrics.
10. Soak: one herdr-managed agent task for 30+ minutes, watching `free -g` and `mem_info_vram_used`
    for creep and the child log for slot/KV exhaustion — the exact failure Phase 2 step 4 describes.

## Sources

- [Strix Halo local LLM guide + benchmarks](https://hogeheer499-commits.github.io/strix-halo-guide/)
- [Strix Halo wiki — llama.cpp performance](https://strixhalo.wiki/AI/llamacpp-performance)
- [llama.cpp: Vulkan vs ROCm on Strix Halo](https://www.soothill.io/blog/2026/08/03/llamacpp-vulkan-vs-rocm-strix-halo/)
- [AMD Strix Halo backend benchmark grid](https://kyuz0.github.io/amd-strix-halo-toolboxes/)
- [llama.cpp #13024 — Vulkan allocation limit on very large models](https://github.com/ggml-org/llama.cpp/issues/13024)
- [llama.cpp #17917 — ROCm perf regression on Strix Halo](https://github.com/ggml-org/llama.cpp/issues/17917)
- [Running DeepSeek V4 Flash on AMD Strix Halo](https://tinycomputers.io/posts/running-deepseek-v4-flash-on-amd-strix-halo.html)
- [DeepSeek V4 Flash, up to 32 tok/s on Ryzen AI MAX+ 395](https://www.lucebox.com/blog/deepseek-v4-strix-halo)
- [unsloth/DeepSeek-V4-Flash-0731-GGUF](https://huggingface.co/unsloth/DeepSeek-V4-Flash-0731-GGUF)
- [Qwen3-Coder-Next technical report](https://arxiv.org/html/2603.00729v1)
- [Qwen3-Coder-Next vs gpt-oss-120b](https://artificialanalysis.ai/models/comparisons/qwen3-coder-next-vs-gpt-oss-120b)
- [pi — llama.cpp integration docs](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/llama-cpp.md)
- [opencode config schema](https://opencode.ai/config.json)

Router-mode specifics above are read from this checkout: `tools/server/README.md` ("Using multiple
models"), `tools/server/README-dev.md` ("Resumable streaming"), and
`tools/server/server-models.{h,cpp}`.
