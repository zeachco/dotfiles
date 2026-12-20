# Voice Session

Running a voice conversation with the `bin/listen` speech-to-text script and the `say` tool.

## Setup

- Listener: `~/dotfiles/bin/listen` (faster-whisper, runtime in `~/.local/share/listen-stt`).
  Run it in the background into a file and read new lines as they arrive.
- Microphone: the MX Brio webcam
  (`alsa_input.usb-046d_MX_Brio_2622LV42HVG8-04.analog-stereo`).
  The Sony wireless-controller microphone is a dead noise floor on this box. Do not use it.
- The Brio also picks up media playing from the speakers. Ignore transcript lines that come
  from a video or music, unless they are clearly addressed to the assistant.
- Every transcript line carries a `[HH:MM:SS]` prefix (added in `bin/listen`, commit 856e389),
  so utterances can be matched to replies that arrive late.

## Reply style

- Short mention first, then the answer. Do not rephrase everything the user said.

## Echo

- PipeWire `module-echo-cancel` muted the whole microphone on this box (tested 2026-12-20).
  Do not reuse that recipe. Filter the assistant's own speech at the text level instead:
  ignore transcript lines that match what the assistant just said.