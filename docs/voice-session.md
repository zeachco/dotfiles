# Voice Session

Running a voice conversation: you speak, `bin/micd` transcribes and filters, and the
agent answers out loud.

## micd

`bin/micd` is the one resident microphone daemon. It runs `bin/listen` (faster-whisper)
as a child process for the whole session. It keeps one transcript buffer and a tray
icon. The icon shows listening vs muted. The menu shows state, buffered and dropped
counts, and CPU use, and it can toggle recording or quit.

```sh
micd                 # run the daemon (tray icon)
micd query [-n N]    # print the buffered lines (newest N, default 20)
micd status          # is the daemon running, plus its stats
micd ctl <op> [on|off|toggle]   # drive a running daemon (see "Control")
```

The daemon writes its state to `$XDG_RUNTIME_DIR/micd.state` (daemon pid + listen pid)
and its stats to `$XDG_RUNTIME_DIR/micd.stats`.

It is the one microphone listener: do not start another listener beside it — two listeners fight for the microphone.

## Wake words

Only speech addressed to the agent reaches the buffer. A line passes when it contains
one of the wake phrases in its first few words:

```json
{
  "wake_phrases": ["hey bob", "computer", "jarvis", "please tell me", "kokoro"],
  "wake_window": 5
}
```

The config lives at `~/.config/micd/config.json`. Matching is case-insensitive and
word-boundary based, so "jarvison" does not match "jarvis". `wake_window` is how many
leading words get scanned (default 5).

Whisper splits a sentence at a pause. A pause of 1.5 s ends an utterance
(`LISTEN_SILENCE_MS` overrides; listen's own default is 700 ms and splits too
eagerly for conversation). Two conversation windows let the rest of the
sentence through:

- Follow window: a line within `MICD_FOLLOW_S` seconds (default 4) of a passing line
  also passes, if it has at least `MICD_MIN_WORDS` (default 2) letter-words.
- Reply window: speech that starts within `MICD_REPLY_S` seconds (default 5) after the
  agent finished talking passes without a wake phrase. The end of agent speech is
  stamped in `$XDG_RUNTIME_DIR/audio-mode.spoke` (written by pi's say tool /
  `bin/ai-say` path).

Passing lines go to two places: the buffer
(`~/.local/state/micd/transcript.log`, read by `micd query`) and the wake file
(`$AUDIO_MODE_WAKE`, default `$XDG_RUNTIME_DIR/audio-mode.wake.txt`; the wake file
carries verbatim speech, so it lives in the private runtime dir, not world-readable
`/tmp`). The wake file is what pi's
voice extension tails, so `/voice on` in pi works with micd running.

Everything else is transcribed but dropped. Kitchen noise, video chatter, and Whisper
hallucinations never reach the buffer.

## Control

`micd ctl <op> [on|off|toggle]` drives a running daemon. The client writes
`$XDG_RUNTIME_DIR/micd.cmd`; the daemon polls it and answers in
`$XDG_RUNTIME_DIR/micd.ack`. The answer comes back as one JSON line.

Ops:

- `status` — JSON snapshot of the daemon state.
- `record on|off|toggle` — start or stop listening. It starts/stops the listen child
  and saves the setting to the config.
- `mute on|off|toggle` — mute or unmute the microphone at the sound server
  (`pactl set-source-mute @DEFAULT_SOURCE@`). The listener keeps running; nothing
  reaches it while the source is muted. This is a deliberate mute that stays until
  you unmute.
- `clear` — truncate the buffer and the wake file, reset the counters. The voice
  extension treats a shrunken wake file as "start over".

The los TUI command palette (^P) lists three voice entries that run these exact
commands: "voice: enable/disable listening (micd)", "voice: mute/unmute the
microphone", and "voice: clear pending messages (micd)". Use them from the keyboard
ring, next to the models list.

## Keyboard ring

`bin/listen` can emit `[EVT] listening` and `[EVT] done` events around each
utterance. micd sets `LISTEN_EVENTS=1` when the config has `"ring": true`. It
forwards them as `los overlay listening|pass|drop|clear` events. The
framework-rgb los addon renders blue while listening; at the end of the
utterance it flashes the verdict twice: GREEN when a line passed the wake
gate (`pass`), RED when the utterance was dropped as noise or hallucination
(`drop`).

A short utterance used to emit done without listening first, so the ring flashed
instead of staying solid blue while you speak. listen now announces listening before
done, always.

## Voice wakes the agent (pi)

In pi, type `/voice on` in one pane. The voice extension
(`configs/pi/.pi/agent/extensions/voice.ts`) watches the wake file and sends each new
utterance as a user message, `[voice #3 #4] hey jarvis what time is it`. Lines that
arrive within 1.2 s of each other are one message. If the agent is busy, the message
waits as a follow-up. `/voice off` stops it. It is off by default and per pane, so
other panes and subagents never answer.

Only ONE session may own the microphone at a time: several panes can load the
extension, but `/voice on` claims `$XDG_RUNTIME_DIR/pi-voice.lock` first. A second
pane that asks while a live holder exists is refused with a warning naming the
holder pid; run `/voice off` there first. The holder refreshes the lock every 5 s;
a lock whose process died or stopped refreshing goes stale after 15 s and is
reclaimed automatically. `/voice off` and pane shutdown release it.

Without `/voice on`, the agent is not woken by audio. In voice mode every reply is
spoken, not typed:

- in pi: the `say` tool (Kokoro via `bin/ai-say`; the model loads on demand so a
  reply is always spoken with Kokoro)
- outside pi: `bin/ai-say` directly

## The trigger word: "kokoro"

"kokoro" is both a wake phrase and the trigger that turns voice mode on. While a pane
is OFF, its voice extension still watches the wake file for the word; saying
"kokoro ..." switches that pane to voice mode without typing, and the utterance itself
becomes the first message. The single-owner lock decides between panes: when another
live pane already owns the microphone, the watcher stays quiet and the owner answers.
A pane that is already ON answers "kokoro ..." like any other wake line.

## Fast acknowledgement

The main model takes seconds to minutes. While it works, a small loaded model writes
one sentence acknowledging the request, and the voice extension speaks it right away
through `bin/ai-say`, so you are never left in silence. The real answer follows later
and refines it ("So about your question...").

- The model comes from the local router (`LOS_URL`, default http://127.0.0.1:7070).
  Only a RESIDENT model is used; nothing is cold-loaded for an ack.
  `VOICE_ACK_MODELS` lists id substrings in priority order (default `ministral`).
- `VOICE_ACK=0` turns the acknowledgement off.
- The microphone is muted around the playback, like the say tool does, so the
  acknowledgement cannot come back through the transcript as a new message.
- One ack at a time: a second utterance during playback is skipped.

## Microphone

Use the OS default source (`pactl get-default-source`). Do not hardcode
`LISTEN_SOURCE_DEVICE`.

micd does not auto-follow microphone switches. `bin/listen` resolves the default at
spawn and keeps it. If the default source changes, restart micd.

The MX Brio webcam
(`alsa_input.usb-046d_MX_Brio_2622LV42HVG8-04.analog-stereo`) is the known-good spare
if the default ever goes silent.

Any mic also picks up media playing from the speakers. The wake-word filter drops
video chatter that does not start with a wake phrase, but a line like "hey jarvis
thanks for watching" would still pass. The agent can tell the difference.

## Transcript lines

Every line carries a `[HH:MM:SS #N]` prefix (added in `bin/listen`). The stamp is when
the speech started, not when the line was written. `#N` is a session-wide line id:
the counter in `${XDG_RUNTIME_DIR:-/tmp}/listen-counter` survives listen restarts, so
ids stay unique.

There is no chime in the micd path. The ring flash and the agent's spoken reply are
the feedback that an utterance landed.

## Custom words

Whisper mishears some words the same way every time (`log` becomes `Lug`). Fix them
with a correction map, one `Heard=Correct` pair per line in
`~/.config/listen/words.txt` (`#` comments allowed), or inline with
`LISTEN_WORD_REPLACEMENTS='Lug=Log;...'` (`;` between pairs). Matching is
whole-word/phrase and case-insensitive, and the case is carried over (`Lug` to `Log`,
`LUG` to `LOG`; longer phrases win). `bin/listen` applies the map after transcription
and before the line is written. A missing words file means no corrections.

## Reply style

- Short mention first, then the answer. Do not rephrase everything the user said.
- In voice mode the answer is spoken: one or two sentences of plain prose. No markdown,
  no code blocks, no file paths. Do the work first, then say what you did.
- If a new request arrives while the previous task is still being finished, the agent
  says it is finishing the first task first, then takes up the new request.

## Echo

- While micd runs, pi's `say` tool mutes the default microphone during playback
  (plus 0.4 s tail), then unmutes it. A microphone you muted yourself stays muted.
  You cannot interrupt the agent while it speaks. If pi dies in the middle of a
  reply, the microphone can stay muted: `pactl set-source-mute @DEFAULT_SOURCE@ 0`.

- `micd ctl mute` is separate from this. It is a deliberate mute that stays until you
  unmute.

- PipeWire `module-echo-cancel` muted the whole microphone on this box (tested
  2026-12-20). Do not reuse that recipe. Filter the assistant's own speech at the
  text level instead: ignore transcript lines that match what the assistant just
  said.