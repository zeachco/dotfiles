# Voice Session

Running a voice conversation: you speak, `bin/audio-mode` transcribes and chimes, and the
agent answers out loud.

## Audio mode

`bin/audio-mode` is the one command for the whole loop:

```sh
audio-mode             # foreground; Ctrl+C stops
audio-mode --detach    # background; log in /tmp/audio-mode.log
audio-mode --status
audio-mode --stop
```

It starts `bin/listen` into a transcript file (default `/tmp/audio-mode.txt`) and plays a
soft two-tone chime when a new line carries real speech. The chime means "the utterance
reached the agent". It plays even when the agent is busy, so the speaker never has to guess
whether the mic was live. Lines that land in the same poll window share one chime.

Not every line chimes. A line needs `AUDIO_MODE_MIN_WORDS` letter-words (default 2) to fire
the chime, so noise fragments (". . . .") and single words ("you") stay quiet. This cannot
tell your voice from a video playing through the speakers, so a phrase like "thanks for
watching" still chimes; raise `AUDIO_MODE_MIN_WORDS` to filter more, or pause the video.

## Wake words

Only speech addressed to the agent reaches it. A line passes when its first word is
`hey`, `hello` or `jarvis` (any case, punctuation ignored): "Hey Jarvis, can you tell me
the time?" and "hey what's the time" pass, "Bob, can you tell me the time" does not.
Whisper splits a sentence at a pause, so a line within `AUDIO_MODE_FOLLOW_S` seconds
(default 4) of a passing line also passes, if it has at least `AUDIO_MODE_MIN_WORDS`
words. `AUDIO_MODE_WAKE_WORDS` changes the list; empty turns the filter off.

The full transcript keeps every line. Passing lines are also copied to the wake file
(`/tmp/audio-mode.wake.txt`), and only they chime. Check the filter with
`bin/audio-mode --check-wake < lines.txt`.

## Voice wakes the agent (pi)

In pi, type `/voice on` in one pane. The voice extension
(`configs/pi/.pi/agent/extensions/voice.ts`) watches the wake file and sends each new
utterance as a user message, `[voice #3 #4] hey jarvis what time is it`. Lines that
arrive within 1.2 s of each other are one message. If the agent is busy, the message
waits as a follow-up. `/voice off` stops it. It is off by default and per pane, so other
panes and subagents never answer.

Without `/voice on`, the agent is not woken by audio. It reads the new transcript lines
when the next user message arrives, then answers. In audio mode every reply is spoken,
not typed:

- in pi: the `say` tool (Kokoro, with the system TTS fallback)
- outside pi: `bin/ai-say`

## Microphone

Use the OS default source (`pactl get-default-source`). Do not hardcode
`LISTEN_SOURCE_DEVICE`. `audio-mode` re-checks the default about every 1.5 s and restarts
the listener when it changes, so switching microphones mid-session is followed
automatically (verified 2026-12-20 by flipping the default between mics).

The MX Brio webcam
(`alsa_input.usb-046d_MX_Brio_2622LV42HVG8-04.analog-stereo`) is the known-good spare if
the default ever goes silent.

Any mic also picks up media playing from the speakers. Ignore transcript lines that come
from a video or music, unless they are clearly addressed to the assistant. The chime
cannot tell the difference; the agent can.

## Transcript lines

Every line carries a `[HH:MM:SS #N]` prefix (added in `bin/listen`, commit 856e389), so
utterances can be matched to replies that arrive late. `#N` is a session-wide line id:
the counter in `${XDG_RUNTIME_DIR:-/tmp}/listen-counter` survives `listen` restarts
(mic switches respawn it), so ids stay unique.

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
- In audio mode the answer is spoken: one or two sentences of plain prose. No markdown,
  no code blocks, no file paths. Do the work first, then say what you did.

## Echo

- While audio-mode runs, pi's `say` tool mutes the default microphone during playback
  (plus 0.4 s), then unmutes it. A microphone you muted yourself stays muted. You
  cannot interrupt the agent while it speaks. If pi dies in the middle of a reply, the
  microphone can stay muted: `pactl set-source-mute @DEFAULT_SOURCE@ 0`.

- PipeWire `module-echo-cancel` muted the whole microphone on this box (tested 2026-12-20).
  Do not reuse that recipe. Filter the assistant's own speech at the text level instead:
  ignore transcript lines that match what the assistant just said, then erase them by
  id with `bin/audio-mode --erase-id N`. Erasing blanks the line in place
  (`[HH:MM:SS #N] (erased)`), so the line count stays and the chime watcher does not
  lose sync.