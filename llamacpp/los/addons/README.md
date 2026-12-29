# los addons — hardware feedback for the llama.cpp box

One folder per hardware-feedback addon. An addon renders what the los daemon
already knows — the Framework keyboard-LED ring (`framework-rgb/`) is the
first one — so the box has **one** process polling the router instead of a
second daemon doing it on the side (issue #5).

```
llamacpp/los/
  addons/
    README.md              this file
    framework-rgb/         the keyboard-LED ring (feature: framework-rgb)
      mod.rs               the addon: pattern logic + the animation thread
      helper.rs            the root write path (los-rgb-helper, a [[bin]])
    echo/                  the minimal second example: a journal status line
                           (feature: echo)
  src/addons.rs            the HardwareAddon trait + the registry
  src/hoststats.rs         the box stats every addon reads (CPU/RAM/disk/net/temp)
```

An addon is a **feature-gated module inside the los crate**, not a separate
process and not a separate crate. The code lives in its own folder here;
`src/addons.rs` pulls it in behind `#[cfg(feature = ...)]` with a `#[path]`
include. The core builds with zero addon dependencies, and a box without the
addon's hardware never even compiles the code (see "Building").

## How an addon runs

1. The daemon starts. It builds the registry (`src/addons.rs::registry()` —
   one entry per enabled feature) and calls `start()` on each addon the prefs
   file does not disable (see "Runtime enable/disable"). A `start()` failure
   disables that addon: the reason is logged and the daemon runs on. A missing
   device never takes the daemon down.
2. Every full gather (the daemon's heartbeat, an SSE wake, a slot flip) ends
   with `on_tick(&snapshot)` on every addon that is ON, in registration order.
3. The addon never polls the router. The snapshot IS the daemon's own
   observation, so the rules it carries are inherited, not reimplemented:
   `/slots` is probed only for models reporting `loaded`, and **a sleeping
   model is never probed** (a `/slots` probe on a sleeper would RELOAD its
   weights and reset its idle timer). An addon that queries the router itself
   re-introduces the bug this layer exists to remove.

Two contracts to keep:

- `on_tick` must stay **cheap** — the tick waits for every addon. Heavy work
  (an animation thread, a device with a slow write) belongs in a thread the
  addon owns, started in `start()` and fed through a mutex (see
  `framework-rgb/mod.rs`).
- An addon must **degrade silently**: router down renders the down state
  (red ring here), never a crash, never a panic. A panicking addon is a bug
  in the addon — the daemon cannot catch it.

## The snapshot, field by field

`on_tick` receives the daemon's `Snapshot` (`src/daemon.rs`). This is the
same object the TUI and `los status` render.

| Field | Type | What it is |
| --- | --- | --- |
| `ts` | `u64` | Unix seconds of the gather. |
| `router_url` | `String` | The router the daemon watches (`LOS_URL`). |
| `router_up` | `bool` | The router answered `/v1/models` this gather. `false` = down. |
| `models` | `Vec<Model>` | One entry per model the router serves, in router order. |
| `models[].id` | `String` | The model id. |
| `models[].state` | `String` | `loaded` \| `sleeping` \| `loading` \| `unloaded` \| `failed` \| ... (the router's own word). |
| `models[].slots` | `Option<Slots>` | `{total, busy, cached}` — **only for `loaded` models**; `None` for everything else (sleepers are never probed). |
| `models[].args` | `Vec<String>` | The child's resolved argv (`--model` path, `--ctx-size`, ...). Empty for models the router has not started. |
| `models[].gtt` | `u64` | Bytes pinned as amdgpu GTT (Linux, loaded only); 0 elsewhere. |
| `models[].bytes` | `u64` | Weights on disk (shards summed). |
| `models[].n_ctx`, `meta_size`, `preset`, `architecture`, `context_length` | | The card's other fields (preview data). |
| `gpu` | `Gpu` | `{temp_c, busy_pct, gtt_used, gtt_total}`, all `Option`. amdgpu sysfs; all `None` on macOS. |
| `free_gtt` | `Option<u64>` | `gtt_total - gtt_used`. |
| `tts` | `Option<Tts>` | The Kokoro TTS daemon: `{loaded, busy}`. `None` when there is none. |
| `measured` | `Map<id, u64>` | Measured footprints: id → bytes pinned as GTT. |
| `ops` | `Vec<OpInfo>` | Loads/unloads/restarts in flight from any client: `{model, phase, started}`. |
| `tok_s` | `Option<f64>` | Generation speed across the loaded models, tokens/s. `None` without `--metrics` or while nothing generates. |
| `tok_s_history` | `Vec<f64>` | The speed history, one sample per daemon loop iteration, oldest first. |
| `sessions` | `Vec<SessionSpeed>` | The models generating right now: `{id, tok_s}`. |
| `warnings` | `Vec<String>` | The warnings panel (the rising-swap detector today). |
| `host` | `Host` | The box stats, `{cpu_pct, ram_fraction, disk_bytes_per_s, network_bits_per_s, temp_c}` — collected by the daemon's own sampler (`src/hoststats.rs`) on every gather. Zeros before the first gather. |

The rates in `host` are RAW (bytes/s, bits/s). Turning them into a 0–1
pressure fraction is the addon's business (a cap like "1000 MB/s is full" is
a rendering choice, not a core fact) — see `framework-rgb`'s
`MAX_DISK_MBPS`/`MAX_NETWORK_MBPS`.

## The trait, and registering a new addon

`src/addons.rs`:

```rust
pub trait HardwareAddon: Send + Sync {
    fn name(&self) -> &str;                              // for the log lines
    fn start(&self) -> Result<(), String> { Ok(()) }     // once, before the loop
    fn on_tick(&self, snap: &Snapshot) {}                // after every gather
    fn stop(&self) -> Result<(), String> { Ok(()) }      // when disabled at runtime
}
```

To add one:

1. Create `addons/<name>/mod.rs` with a struct implementing the trait.
2. Add the feature to `Cargo.toml`: `<name> = []` (addon deps go here too —
   keep them few; the core's dependency list is deliberately short).
3. Include the module in `src/addons.rs`:

   ```rust
   #[cfg(feature = "<name>")]
   #[path = "../addons/<name>/mod.rs"]
   pub mod <name>;
   ```

   and a push in `registry()`.
4. If the addon needs an install step (a root helper, a udev rule, a
   firmware file), add it to `llamacpp/los/setup.sh` behind the same
   "skip gracefully when the hardware is missing" rule `framework-rgb` uses.

The daemon discovers addons at compile time (the feature list) — there is no
runtime discovery, no dynamic loading: one binary, one process, no plugin ABI
to keep stable.

## Building, enabling, installing

- **Core build (no hardware, no addon code):** `cargo build --release`. Every
  feature is off by default; this is what every box without the hardware
  runs.
- **Enable an addon:** `cargo build --release --features <name>`. The
  framework-rgb feature needs no external dependencies (std + the crate's own
  serde); a box without `framework_tool` simply never enables it.
- **`llamacpp/los/setup.sh`** turns `monitoring` on always (it needs no
  hardware, only the request path every box runs) and `framework-rgb` on when
  `framework_tool` is on PATH — the graceful skip the old
  `framework-ryzen/setup.sh` had. `los.sh` (the `los` wrapper) applies the same
  rules when it rebuilds from source, so a source edit never drops an addon.
- **Tests without the hardware:** the pattern logic is pure and unit-tested
  (`cargo test --features framework-rgb`); the frame the ring would show is
  printable — see "Testing without the hardware" below.

## Runtime enable/disable

Build-time features decide what is COMPILED IN; the daemon decides what is
RUNNING. The TUI's command palette (**^P** → "plugins") and the CLI toggle
individual addons without a rebuild:

```
los addons                     # the compiled-in addons and their state
los addon framework-rgb off    # stop it (the ring goes to its off state)
los addon framework-rgb on     # start it again
```

In the TUI, **^P** opens the command palette; its "plugins" entry opens the
addons popup: up/down to move, enter to toggle, esc to close. The popup's list is live — a toggle from the CLI (or another
client) shows there too.

How it works, and what an addon must do to take part:

- The daemon keeps a **disabled set** (names). Disabled addons are skipped in
  `on_tick` — "off" means no ticks, not ticks the addon must filter itself.
- Disabling calls the addon's `stop()`: stop everything `start()` began
  (threads, device handles) and leave the device in its off state. The default
  is a no-op; `framework-rgb` signals its animation thread, joins it (at most
  one 100 ms tick) and writes its off frame — white at the lowest intensity
  (`DIM_WHITE`), not black: black would read as "no power".
- Enabling calls `start()` again. Make `start()` safe to call twice: the first
  call after boot, and every re-enable.
- The disabled set is **persisted** (`~/.local/state/los/addons.json`,
  `LOS_ADDON_PREFS` to override), so a disable survives a daemon restart; the
  daemon logs `addon <name> disabled (preference)` for those at startup. A
  `start()` failure joins the runtime set (the popup shows it off and the
  toggle retries it) but does not rewrite the prefs file on its own — the
  file holds the user's intent.

## Testing without the hardware

`framework-rgb` has a dry-run mode: `LOS_RGB_DRY_RUN=1` prints every frame to
the daemon's journal instead of writing the LEDs:

```
journalctl --user -u los.service -f
# framework-rgb (dry run): 0x00FF00 0x595959 0x00FF00 ... 
```

Run the daemon with the feature on and the knob set; the frames follow the
router state exactly as the LEDs would. The `echo` addon is the same idea at
the whole-snapshot level: one journal line per meaningful change, no device at
all.

## monitoring (the traffic view)

The `monitoring` addon is the ported `sniff_llms`: every chat that passes
through los's request path (:7080), its full content and tool calls, search,
and a usage dashboard — one fullscreen view inside the TUI: **^M** opens it on
the chat list, **^S** straight on the stats dashboard (the ^P palette lists it
too). Design record: `specs/monitoring.md`.

- It compiles unconditionally (`--features monitoring` in setup.sh and los.sh):
  no hardware dependency, no external crates beyond the core set.
- Capture happens in the proxy: the request path already holds every body in
  plaintext, so there is no packet capture, no ngrep, no elevation. Agent CLIs
  (claude-code, codex) talk TLS straight to their providers; the addon tails
  their transcript directories instead (`~/.claude/projects`,
  `~/.codex/sessions`).
- The daemon keeps chats in memory only; the usage TSV
  (`~/.local/state/los/monitoring/usage.tsv`, imported from the old sniff store
  on first run) is the one persisted artifact, plus explicit `d` dumps.
- Each chat carries where it came from and where it went: the tab strip
  prefixes the chat name with a local (`⌂`, loopback or private network) or
  remote (`◦`, public address) icon from the client IP, and the detail card
  shows the client IP and the backend the request was redirected to under
  Backend.
- CLI: `los monitoring [status|snapshot|usage]` reads the live store over the
  control socket. Runtime toggle: the usual `los addon monitoring off/on`.
- Tests: `cargo test --features monitoring` (domain parsing, the store, the
  tailers against fixture transcripts, and the view's rendering).

## voice (the speak path)

The `voice` addon (specs/voice.md, slice 1) moves the *speak* path out of
`bin/ai-say` and into the daemon: one Kokoro socket speak (float32 PCM back,
played through pw-play on Linux, a WAV-wrapped afplay on macOS), the
system-TTS fallback (`say` / `espeak-ng` / `espeak`) when Kokoro cannot
speak, and the spoke-file stamp (`audio-mode.spoke`) that `voice.ts` reads
for the reply window — the same contract `ai-say` keeps.

- Feature `voice`: no hardware, no new dependencies. It degrades at runtime
  (no Kokoro → system TTS), and build-lib.sh drops the addon at build time
  when it does not compile — a broken voice build never sinks the daemon.
- api surface: `{"op":"voice","action":"status"}` (the Kokoro state plus the
  fallback binary) and `{"op":"voice","action":"speak","text":...}` with an
  optional `voice` and `allow_load` (default false).
- The gate: a speak only loads Kokoro when the request is explicit
  (`allow_load`, which `los voice speak` sets), mirroring `KOKORO_ALLOW_LOAD`
  — never load a model just to speak; the RAM budget belongs to the router.
- CLI: `los voice [status|speak TEXT]`. Runtime toggle: the usual
  `los addon voice off/on`.
- Tests: `cargo test --features voice` (the WAV header, the fallback
  selection, the spoke-path rule, the request builder).

## Privileges

The daemon runs as the user. Some hardware needs root to write:
`framework_tool --rgbkbd` refuses without it ("Must be root to get SMBIOS
data", then "Not a Framework Laptop" as the fallback). The old design answered
that with a root daemon polling the router on its own; the addon design keeps
ONE daemon and shrinks the root half to a single write.

**The framework-rgb model — a tiny root helper under sudo:**

- `los-rgb-helper` (`addons/framework-rgb/helper.rs`, built as a second
  `[[bin]]`) does one thing: read `0xRRGGBB` colors from stdin, validate
  every token, exec `framework_tool --rgbkbd 0 <colors>`, exit. No polling, no
  network, no config, no disk writes.
- `setup.sh` installs it **root-owned** (`/usr/local/bin/los-rgb-helper`,
  mode 755) with a sudoers rule, once, behind `sudo`:

  ```
  <user> ALL=(root) NOPASSWD: /usr/local/bin/los-rgb-helper
  ```

- The rule is exact on purpose — **no argument wildcard**. Root can only ever
  run this binary with no arguments; the only input is the color list on
  stdin. The daemon invokes it with `sudo -n` (non-interactive: a missing rule
  fails fast, it never prompts).
- The helper must be root-owned and NOT user-writable. A NOPASSWD rule on a
  path the user can write (like `~/.local/bin/los.bin`) would hand root to
  anything running as the user. `/usr/local/bin` + `sudo install` keeps that
  out.
- Failure degrades silently: no helper installed, no rule, `framework_tool`
  gone — the addon logs at most once a minute and keeps the last frame. The
  daemon never dies because the LEDs could not be written.

**For other hardware (LCD, serial, network):** most of it does NOT need root.
A serial LCD is `/dev/ttyUSB*` or `/dev/ttyACM*` (add the user to `uucp`/
`dialout`, or a udev rule); an I2C/HAT display is `/dev/i2c-*` (the `i2c`
group); an LED strip on GPIO is `/dev/gpiomem` (the `gpio` group); a network
device (an ESP32 panel, a NUT upsender) needs nothing at all. Prefer those:
an addon that writes a device file as the user needs no helper, no sudoers
rule, and no root-owned binary. Reach for the helper pattern only when the
device truly requires root, and keep the helper's contract as small as
framework-rgb's: one action, arguments validated, nothing else in the binary.

## Worked examples

**`framework-rgb/` — the port (issue #5).** The pattern logic (the 4-stop
gradient, the rod dimming, the rotation ramps, the gap pressure colors) and
its unit tests moved verbatim from the old root daemon
(`framework-ryzen/framework-rgb`). What changed: the poll loop is gone (the
snapshot feeds the addon), the system metrics moved to `src/hoststats.rs`,
the LED write goes through the root helper, and router-down now shows solid
red (the issue's acceptance criteria; the old daemon's "down" was a dim
pattern). The animation thread keeps the old daemon's clock: the rotation and
the blink advance from elapsed time, and a frame is written only when it
changed — the old daemon rewrote the ring every loop even when nothing moved.

**`echo/` — the minimal second example.** No thread, no device, no
privileges: `on_tick` formats one line (router up/down, busy/total slots,
tok/s, CPU, RAM, temp) and logs it when it changes. It proves the pattern
generalizes — an addon is "read the snapshot, render it" — and doubles as a
debugging tool for what the daemon sees.
## huggingface (the GGUF search)

The `huggingface` addon (specs/huggingface.md) turns the TUI's model-list
filter into a HuggingFace GGUF search. Once the trimmed filter has more than 3
characters, the TUI calls the daemon's `huggingface` op and appends the hits
after the local models as `huggingface` rows. Enter on one asks to download it:
the daemon reads the model's GGUF header (a 256 KiB byte-range fetch), the
resources-aware advisor (src/model_presets, specs/model-presets.md) proposes
the preset options that fit this box, and the popup becomes the preset picker.

- Feature `huggingface`: no hardware and no new dependencies; it shells out to
  `curl` like `proxy.rs`, and returns an error when offline or without `curl`.
  `build-lib.sh` attempts it on every box.
- Daemon side (`daemon.rs`): the `{"op":"huggingface",...}` control surface
  (`search`, `details`, `download`, `job`, `cancel`) and one download job at a
  time on a thread `stop()` cancels and joins. Files download with
  `curl -L --fail --retry 10 --retry-all-errors -C -` (resumable, complete
  files skipped). After landing, the job writes the `.provenance` rows, writes
  the chosen preset as the model's `[id]` section in models.ini, and reloads
  the router.
- Pure rules (`domain.rs`): quant preference (`UD-Q4_K_M`, `Q4_K_M`, ...),
  shard and projector selection, the destination id (file stem at top level;
  `<repo minus -GGUF>-<quant>` in a subdirectory for shards or a projector),
  provenance upsert and the ini section fallback — all unit-tested.
- CLI: `los huggingface [search <query>|details <repo>|download <repo> [single|parallel|share]|job|cancel]`.
  Runtime toggle: the usual `los addon huggingface off/on`.
- Tests: `cargo test --features huggingface` (parsers, selection, destination,
  registration texts, the view's formatters, the TUI's remote rows and the
  preset picker popup).
