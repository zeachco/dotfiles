#!/usr/bin/env python3
"""The `listen` mock provider: lorem ipsum on a timer, no mic, no model.

Run by bin/listen (LISTEN_PROVIDER=mock) with the system python3 -- the test
suite and demos use it. Same output contract as the whisper provider:
`[HH:MM:SS #N] text` lines from the shared line counter (listen_common.py).

The word-correction knobs work too, but single words only: the mock streams
word by word, so a phrase pair can never match mid-stream and is dropped
here (the whisper provider keeps phrases).

Knobs: LISTEN_MAX_WORDS (default 100), LISTEN_CHUNK (words per line,
default 4), LISTEN_DELAY (seconds between words, default 0.08).
"""

import os
import random
import sys
import time

from listen_common import exit_quietly_on_broken_pipe, load_pairs, next_line_id

# Single-word corrections only (see the module docstring): phrase pairs are
# dropped here, kept by the whisper provider.
FIX = {heard.lower(): correct for heard, correct in load_pairs() if " " not in heard}

WORDS = (
    "lorem ipsum dolor sit amet consectetur adipiscing elit sed do "
    "eiusmod tempor incididunt ut labore et dolore magna aliqua ut enim "
    "ad minim veniam quis nostrud exercitation ullamco laboris nisi ut "
    "aliquip ex ea commodo consequat duis aute irure dolor in "
    "reprehenderit in voluptate velit esse cillum dolore eu fugiat "
    "nulla pariatur excepteur sint occaecat cupidatat non proident "
    "sunt in culpa qui officia deserunt mollit anim id est laborum"
).split()

max_words = int(os.environ.get("LISTEN_MAX_WORDS", "100"))
chunk = int(os.environ.get("LISTEN_CHUNK", "4"))
delay = float(os.environ.get("LISTEN_DELAY", "0.08"))

out = sys.stdout
emitted = 0
try:
    while emitted < max_words:
        take = min(chunk, max_words - emitted)
        out.write(time.strftime("[%H:%M:%S") + f" #{next_line_id()}] ")
        for i, word in enumerate(random.sample(WORDS, take)):
            if i > 0:
                out.write(" ")
            out.write(FIX.get(word.lower(), word))
            out.flush()
            emitted += 1
            time.sleep(delay)
            if emitted >= max_words:
                break
        out.write("\n")
        out.flush()
except KeyboardInterrupt:
    out.write("\n")
    out.flush()
    raise SystemExit(130)
except BrokenPipeError:
    exit_quietly_on_broken_pipe()