# specs/voice.md — the voice conductor (working title)

One Rust binary that owns the whole voice path — listening, speaking, and volume —
with a TUI in the foreground and a control API for the rest of the system. This spec
is the source of truth; the code follows it, and changes to the voice system start here.

**Status: draft for review. Not implemented yet.**

> **Decision (2026-12-24): voice starts inside `los`, as an addon behind a
> `voice` feature.** This resolves the "separate binary or a los feature?"
> question below. The reasoning: the addon API already has a control surface
> (`{"op":"voice",...}` fits `HardwareAddon::api`), `los` already owns the Kokoro
> socket client (`src/tts.rs`), and a compile-time feature is now a safe unit:
> `build-lib.sh` degrades the feature set, so a box where the voice addon does
> not compile simply drops it and builds the rest (the rule: an addon that fails
> to compile on a machine is disabled there, not fatal). The daemon keeps its
> shape — one process, no input loop — because slice 1 is the *speak* path only.
> The conductor vision below (listening, wake routing, TUI, volume) stays the
> target; the addon is its first step. The mic/listen half may still want an
> input loop the daemon lacks, and that is when "separate process" reopens —
> for the mic, not the speaker.

**Approach: conductor.** The Rust binary is the single app you run and control. The two
heavy pieces — Whisper transcription and Kokoro speech — stay Python models that the
conductor drives as backends. A full Rust port (whisper.cpp, Kokoro ONNX) is a later
option, not this.

The sibling of los (llamacpp OS): los is the control plane for the LLM router; the voice
conductor is the control plane for the voice path. It follows los's shape — one daemon in
the background, one TUI in the foreground, a control API on a unix socket — and can reuse
los's Kokoro socket client (`llamacpp/los/src/tts.rs`) and its api.rs pattern.

## Why — the current state

The voice path is spread across many pieces that coordinate through files, and each does
its own OS integration:

| Piece | Language | Role |
| --- | --- | --- |
| `listen` | bash + Python (faster-whisper) | mic → ffmpeg → VAD → transcript lines `[HH:MM:SS #N] text` |
| `micd` | Python | mic daemon: wake-phrase filter, state/stats files, tray host |
| `kokoro-serve` | Python (PyTorch) | TTS daemon: unix socket, speak/status, voice, preload/idle |
| `ai-say` | Python | TTS client: daemon + system-TTS fallbacks, volume ducking, load gate |
| `converse` | bash | push-to-talk: `listen` → opencode → `ai-say` |
| `voice.ts` / `say.ts` | TypeScript (pi) | wake file → `[voice]` messages; echo guard (mic mute), reply window |

The coordination is through files (the wake file, the spoken/stamp file, the line counter,
the mute setting), and the responsibilities overlap: wake filtering lives in `micd`
and the wake file it feeds `voice.ts`; volume lives in `ai-say` and `say.ts`. The mute-while-speaking
toggle is a config file with no control surface. This scatter is what the conductor replaces.

## Design

One Rust binary: a **daemon** that owns the voice path, a **TUI** (ratatui) that shows and
controls it, and a **control API** (unix socket, one JSON request/reply per line — the
los `api.rs` pattern) that the pi extensions and the CLI drive.

### What the daemon owns

1. **Listening.** Supervises the Whisper backend (the `listen` process) and owns the
   routing logic now spread across `micd` and the wake file it feeds `voice.ts`: the wake filter
   (hey / hello / jarvis), the follow-on window, and the reply window. It decides which
   utterances reach the agent and delivers them over the control API (replacing the wake
   file).
2. **Speaking.** Connects to the Kokoro daemon over its unix socket and sends speak
   requests (text, voice). It can manage the Kokoro daemon's lifecycle (load / unload /
   status), the way `los tts` does.
3. **Volume.** Owns the two volume behaviours that are now split: ducking (lower the other
   apps while the agent speaks — `ai-say`'s Ducker) and the echo guard (mute the mic while
   the agent speaks — `say.ts`'s pactl mute, with the mute-while-speaking toggle). Both
   become conductor settings on the control API, not config files.
4. **The chime.** Plays the receipt chime (the old `audio-mode` had one; the micd path
   replaced it with the ring flash and the spoken reply).

### What stays Python (the backends)

- **Whisper transcription** — the `listen` backend (faster-whisper, VAD). The conductor
  spawns and supervises it and reads its transcript lines. It does not reimplement it.
- **Kokoro speech** — the `kokoro-serve` daemon (PyTorch). The conductor talks to it over
  the existing socket. It does not reimplement it. *Revised 2026-12-24: see "The Kokoro
  exception" below — speech no longer has to be Python.*

A backend going away is a status the TUI shows, not a crash.

### The Kokoro exception (2026-12-24)

Speech is the one backend los now also runs **in process**, behind the `tts-native`
feature. It synthesizes with `any-tts` (candle) instead of opening the Kokoro socket.

Why the exception, and not the same rule for Whisper: the socket path drags in a Python
venv, a Python version that still exists on the box, torch wheels for that version, and a
service unit per OS. None of those are dependencies of los, and each is a way for the voice
to vanish. On 2026-12-24 the macOS venv died because mise dropped the Python 3.11 its
interpreter symlink pointed at, and the voice went with it — nothing in los was broken.

What it costs, and why it is a feature and not the default:

- `any-tts` pulls candle and a multilingual grapheme-to-phoneme (772 crates). A clean build
  is minutes, not seconds.
- The weights are ~330 MB per box. They are the hexgrad/Kokoro-82M Hugging Face cache — the
  same files the Python daemon leaves — or `$LOS_KOKORO_DIR`. Nothing is downloaded.
- Synthesis is about 1.8x real time on one CPU core: a four-second sentence takes a little
  over two seconds. Fine for a reply ack, not for streaming.

So `build-lib.sh` attempts the feature only where the weights are already on disk, the same
rule `framework-rgb` follows for `framework_tool`, and the degrade loop drops it like any
feature that does not compile. A box without the weights keeps the socket path and the
system-TTS fallback unchanged.

Measured on Apple Silicon, 2026-12-24: CPU synthesized at 1.8x real time, the `metal`
feature at 0.8x. For an 82M model the GPU upload costs more than it saves, so the feature
is built CPU-only and no per-OS acceleration is configured.

### Backend interfaces

- **Kokoro:** the existing unix-socket protocol (speak: text + voice + allow_load; status).
  Same client shape as `llamacpp/los/src/tts.rs`.
- **Whisper:** the `listen` stdout contract — `[HH:MM:SS #N] text` lines, with the line-id
  counter surviving restarts. The conductor keeps that contract, so the backend is
  swappable (the `listen` script today, a headless whisper worker later).

### Control API

One unix socket, one JSON request/reply per line (los `api.rs`). Verbs, at least:
`status`, `speak`, `listen on|off`, `mute on|off`, `voice <name>`, `tts load|unload|status`,
`duck on|off`. This replaces the wake file, the spoken/stamp file, and the
mute-while-speaking setting with one interface. The pi extensions become thin clients:
`voice.ts` receives utterances from the conductor instead of tailing a file; `say.ts` asks
the conductor to speak instead of running `ai-say` directly.

### The TUI

Ratatui, drawn in whatever pane it was typed (los's model). Shows: backend status
(whisper up? Kokoro loaded + RSS), mic mute state, ducking state, current voice, wake
words, listening on/off, and a live transcript. Controls: toggle listening, toggle mute,
set voice, load / unload Kokoro, ducking on/off. This replaces the tray-icon control surface
micd has today.

### Proposed layout

Voice starts as an addon in the `los` crate (decision above), not a separate
binary:

```
llamacpp/los/
  addons/voice/          the voice addon: feature `voice`; slice 1 is the
                         speak path (Kokoro socket client via src/tts.rs,
                         system-TTS fallback, spoke stamp).
                         api(): {"op":"voice", action: speak|status}
  src/tts.rs             already there: the Kokoro socket path + status
  src/cli.rs             `los voice` verb
  build-lib.sh           compiles the addon when it can; drops it when it
                         cannot — a broken voice build never sinks the daemon
```

The standalone layout below stays the target for the *listening* half (the
conductor), to be revisited when that slice is designed:

```
voice/                        (or a los feature — see Open questions)
  Cargo.toml
  src/
    main.rs      CLI dispatch + version stamp (los build.rs pattern)
    config.rs    every knob and path, one decision each
    api.rs       the control API: unix socket, JSON request/reply per line
    daemon.rs    the event loop: supervise backends, wake/routing, volume, chime
    stt.rs       the Whisper backend: spawn + supervise `listen`, read transcript lines
    tts.rs       the Kokoro backend: unix-socket client (los tts.rs pattern)
    volume.rs    ducking + mic mute (pactl / PipeWire)
    state.rs     the status the TUI and the API render
    tui.rs       the ratatui TUI
  voice.service               systemd --user unit template (Linux)
```

Dependencies, on purpose: `serde`, `serde_json`, `ratatui` (with crossterm), `libc`. No
async runtime — the tick is a handful of small socket reads, the los model.

## Slice 1: the speak path (what gets built first)

The `voice` addon's first slice moves the *speak* path out of `bin/ai-say`
(Python) and into the daemon, behind the `voice` feature:

- `addons/voice/` with an `api()` surface: `{"op":"voice","action":"speak",...}`
  and `status`.
- Speak: one connection to the Kokoro socket (`src/tts.rs` owns the path rules),
  float32 PCM back, played through a player child — pw-play on Linux; a
  WAV-wrapped `afplay` on macOS. Today's `ai-say` dies on macOS because it only
  knows pw-play; the addon must not repeat that.
- Gate: speak only when Kokoro is already loaded, unless the request is
  explicit (`los voice speak`), mirroring `KOKORO_ALLOW_LOAD`. Never load a
  model just to speak — the RAM budget belongs to the router.
- Fallback when Kokoro cannot speak: `say` (macOS), else `espeak-ng`, else
  `espeak`.
- Stamp the spoke file (`$XDG_RUNTIME_DIR/audio-mode.spoke`, else
  `~/.cache/voice/audio-mode.spoke`) after speech ends — `voice.ts` reads it for
  the reply window. Same contract as `ai-say` today.
- CLI: `los voice [speak TEXT...|status]`.
- Not in slice 1: ducking (the pactl/pw-play volume dance — slice 2), the mic
  and listen path, the control API's set/listen/unlisten/mute ops. `bin/ai-say`
  keeps working until slice 2 flips the `say` tool over to `los voice speak`.

Because the feature is compile-time and `build-lib.sh` degrades, a box where
the voice addon does not compile drops the addon at build time and keeps
`ai-say` as the speaker; a box that builds it gets the daemon path. No runtime
flag, no dead config.

## Migration (incremental)

1. Build the `voice` addon in `los` (slice 1 above): speak path, status,
   fallback, spoke stamp, `los voice` CLI. Nothing is removed yet.
2. Flip the clients: the `say` tool and `converse` call `los voice speak`;
   ducking ports into the addon; `ai-say` becomes a shim, then goes away.
3. Move the wake/routing logic from `micd` into the voice path (conductor slice).
4. Move volume (ducking + echo guard) from `ai-say` + `say.ts` into the voice
   path.
5. Build the TUI surface (los's TUI or the conductor's, per the open question).
6. Retire `micd` and the coordination files. The backends stay.

Each step leaves the system working; an old piece is removed only after the new
path covers it.

## Non-goals (for now)

- A full Rust port of Whisper or Kokoro. The conductor drives the Python backends.
  (whisper.cpp + a Kokoro ONNX export is the later "full port" option.)
- Replacing the pi extensions. They stay, as clients of the control API.
- The OS tray icon. The TUI is the control surface.

## Open questions

- **Name.** los is "llama.cpp OS". What is this? Working title: the voice conductor.
- ~~**Separate binary or a los feature?**~~ **Resolved 2026-12-24: a los addon**
  (see the decision at the top). Slice 1 is the speak path; the daemon keeps its
  no-input-loop shape. The question reopens for the mic/listen half, if that
  slice needs an input loop the daemon does not have.
- **Mic capture.** The conductor delegates capture to `listen` / ffmpeg for now. Owning
  capture in Rust is a later option.
- ~~**`ai-say`'s fate.**~~ **Decided: a thin client, then gone.** Slice 2 flips
  the `say` tool to `los voice speak` and ports ducking; `ai-say` becomes a shim
  and then goes away. Until then it stays the speaker on boxes that did not
  build the voice addon.