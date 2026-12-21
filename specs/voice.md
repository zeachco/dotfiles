# specs/voice.md — the voice conductor (working title)

One Rust binary that owns the whole voice path — listening, speaking, and volume —
with a TUI in the foreground and a control API for the rest of the system. This spec
is the source of truth; the code follows it, and changes to the voice system start here.

**Status: draft for review. Not implemented yet.**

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
| `audio-mode` | bash | always-on loop: runs `listen`, wake filter → wake file, chime, reply window |
| `kokoro-serve` | Python (PyTorch) | TTS daemon: unix socket, speak/status, voice, preload/idle |
| `ai-say` | Python | TTS client: daemon + system-TTS fallbacks, volume ducking, load gate |
| `converse` | bash | push-to-talk: `listen` → opencode → `ai-say` |
| `voice.ts` / `say.ts` | TypeScript (pi) | wake file → `[voice]` messages; echo guard (mic mute), reply window |

The coordination is through files (the wake file, the spoken/stamp file, the line counter,
the mute setting), and the responsibilities overlap: wake filtering lives in `micd`,
`audio-mode`, and `voice.ts`; volume lives in `ai-say` and `say.ts`. The mute-while-speaking
toggle is a config file with no control surface. This scatter is what the conductor replaces.

## Design

One Rust binary: a **daemon** that owns the voice path, a **TUI** (ratatui) that shows and
controls it, and a **control API** (unix socket, one JSON request/reply per line — the
los `api.rs` pattern) that the pi extensions and the CLI drive.

### What the daemon owns

1. **Listening.** Supervises the Whisper backend (the `listen` process) and owns the
   routing logic now spread across `micd`, `audio-mode`, and `voice.ts`: the wake filter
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
4. **The chime.** Plays the receipt chime (now `audio-mode`'s job).

### What stays Python (the backends)

- **Whisper transcription** — the `listen` backend (faster-whisper, VAD). The conductor
  spawns and supervises it and reads its transcript lines. It does not reimplement it.
- **Kokoro speech** — the `kokoro-serve` daemon (PyTorch). The conductor talks to it over
  the existing socket. It does not reimplement it.

A backend going away is a status the TUI shows, not a crash.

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
set voice, load / unload Kokoro, ducking on/off. This replaces the planned tray icon —
`audio-mode-tray` stays unbuilt.

### Proposed layout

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

## Migration (incremental)

1. Build the conductor daemon + control API; it supervises the existing `listen` and
   Kokoro backends. Nothing is removed yet.
2. Move the wake/routing logic from `micd` + `audio-mode` into the conductor.
3. Move volume (ducking + echo guard) from `ai-say` + `say.ts` into the conductor.
4. Build the TUI.
5. Switch `voice.ts` and `say.ts` to the conductor's control API.
6. Retire `micd`, `audio-mode`, and the coordination files. The backends stay.

Each step leaves the system working; an old piece is removed only after the conductor
covers it.

## Non-goals (for now)

- A full Rust port of Whisper or Kokoro. The conductor drives the Python backends.
  (whisper.cpp + a Kokoro ONNX export is the later "full port" option.)
- Replacing the pi extensions. They stay, as clients of the control API.
- The OS tray icon. The TUI is the control surface.

## Open questions

- **Name.** los is "llama.cpp OS". What is this? Working title: the voice conductor.
- **Separate binary or a los feature?** los already has a Kokoro client, a TUI, and a
  control API. The conductor could be its own binary (this spec assumes) or a los addon /
  mode. Decide before the layout is fixed.
- **Mic capture.** The conductor delegates capture to `listen` / ffmpeg for now. Owning
  capture in Rust is a later option.
- **`ai-say`'s fate.** Does it become a thin client of the conductor, or stay as the
  fallback path for when the conductor is down?