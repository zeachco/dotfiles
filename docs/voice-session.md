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

The agent is not woken by audio. It reads the new transcript lines when the next user
message arrives, then answers. In audio mode every reply is spoken, not typed:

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

Every line carries a `[HH:MM:SS]` prefix (added in `bin/listen`, commit 856e389), so
utterances can be matched to replies that arrive late.

## Reply style

- Short mention first, then the answer. Do not rephrase everything the user said.
- In audio mode the answer is spoken: one or two sentences of plain prose. No markdown,
  no code blocks, no file paths. Do the work first, then say what you did.

## Echo

- PipeWire `module-echo-cancel` muted the whole microphone on this box (tested 2026-12-20).
  Do not reuse that recipe. Filter the assistant's own speech at the text level instead:
  ignore transcript lines that match what the assistant just said.