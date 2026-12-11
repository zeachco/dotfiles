#!/usr/bin/env python3
"""In-process Kokoro speech: the path bin/ai-say takes when there is no daemon, or with
KOKORO_ALLOW_LOAD=1. This LOADS the model (~1 GiB, 7-9 s), so bin/ai-say only runs it
after an explicit opt-in; `los-tts speak` is the other one.

Run by bin/ai-say with the venv interpreter -- never by hand:
    ~/.local/share/kokoro-tts/bin/python ~/dotfiles/bin/kokoro-speak.py

Text in, float32 mono 24 kHz PCM out (bin/ai-say pipes it to pw-play):
    KOKORO_TEXT set  -> one speak of that text (bin/ai-say's argv mode)
    otherwise        -> one speak per non-blank stdin line

Env:
    KOKORO_TEXT      text to speak instead of stdin
    KOKORO_VOICE     voice (af_heart default)
    HF_HUB_OFFLINE   1: the model was downloaded during setup; stay local and quiet
"""
import os
import sys
import warnings

import numpy as np
from kokoro import KPipeline

warnings.filterwarnings(
    "ignore",
    message="dropout option adds dropout after all but last recurrent layer.*",
    category=UserWarning,
)
warnings.filterwarnings(
    "ignore",
    message="`torch.nn.utils.weight_norm` is deprecated.*",
    category=FutureWarning,
)


def main():
    pipeline = KPipeline(lang_code="a", repo_id="hexgrad/Kokoro-82M")
    voice = os.environ.get("KOKORO_VOICE") or "af_heart"

    def speak(text):
        for _, _, audio in pipeline(text, voice=voice):
            sys.stdout.buffer.write(np.asarray(audio, dtype=np.float32).tobytes())
            sys.stdout.buffer.flush()

    if "KOKORO_TEXT" in os.environ:
        text = os.environ["KOKORO_TEXT"].strip()
        if not text:
            raise SystemExit('Usage: say TEXT  or  printf "TEXT" | say')
        speak(text)
    else:
        received_text = False
        for line in sys.stdin:
            if text := line.strip():
                received_text = True
                speak(text)
        if not received_text:
            raise SystemExit('Usage: say TEXT  or  printf "TEXT" | say')


if __name__ == "__main__":
    main()