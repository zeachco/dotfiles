#!/usr/bin/env python3
"""Pieces shared by the two `listen` providers (whisper and mock).

Imported by listen_whisper.py and listen_mock.py, which bin/listen (the bash
entry point) picks and execs. One implementation of each piece, so the two
providers cannot drift apart -- the line counter and the word-correction
parsing used to exist twice, once per embedded copy.

The pieces:
  * next_line_id: the line-id counter, a file that survives listen restarts
    (mic switches respawn listen), so every emitted line keeps a unique #N;
  * parse_pair / load_pairs: `heard=correct` corrections from
    LISTEN_WORD_REPLACEMENTS and LISTEN_WORDS_FILE;
  * replacement_patterns / apply_replacements: whole-word/phrase matching
    in one pass (a correction is never rewritten by another), carrying the
    case of the heard text over (Lug -> Log, LUG -> LOG);
  * exit_quietly_on_broken_pipe: a downstream reader exited early.
"""

import os
import re
import sys

# Line ids: a counter that survives listen restarts (mic switches respawn
# listen), so every emitted line keeps a unique `#N` for its whole session.
# audio-mode --erase-id N uses it to blank echo lines in place.
COUNTER_FILE = os.environ.get("LISTEN_COUNTER_FILE") or os.path.join(
    os.environ.get("XDG_RUNTIME_DIR", "/tmp"), "listen-counter"
)


def next_line_id():
    """The next line id, written back so restarts keep counting up.

    A counter file that cannot be read starts from 0; one that cannot be
    written still answers -- the id is for the line, not for the file.
    """
    try:
        with open(COUNTER_FILE) as fh:
            n = int(fh.read() or 0)
    except (OSError, ValueError):
        n = 0
    n += 1
    try:
        with open(COUNTER_FILE, "w") as fh:
            fh.write(str(n))
    except OSError:
        pass
    return n


def parse_pair(text):
    """One `heard=correct` correction, or None when the pair is malformed.

    Both sides must be non-empty after stripping: `a=`, `=b` and bare text
    are not corrections.
    """
    heard, sep, correct = text.partition("=")
    heard, correct = heard.strip(), correct.strip()
    return (heard, correct) if sep and heard and correct else None


def load_pairs():
    """Every word correction, longest phrase first (`log file` wins `log`).

    From LISTEN_WORD_REPLACEMENTS (`;`-separated pairs) and LISTEN_WORDS_FILE
    (one pair per line, `#` comments allowed). A missing words file means no
    corrections from it, never an error.
    """
    pairs = []
    for part in os.environ.get("LISTEN_WORD_REPLACEMENTS", "").split(";"):
        pair = parse_pair(part)
        if pair:
            pairs.append(pair)
    words_file = os.environ.get("LISTEN_WORDS_FILE") or os.path.expanduser(
        "~/.config/listen/words.txt"
    )
    try:
        with open(words_file) as fh:
            for raw in fh:
                pair = parse_pair(raw.split("#", 1)[0])
                if pair:
                    pairs.append(pair)
    except OSError:
        pass
    pairs.sort(key=lambda p: -len(p[0]))
    return pairs


def replacement_patterns(pairs):
    """One whole-word/phrase matcher for every pair, case-insensitive.

    Returns a (compiled pattern, heard -> correct lookup) tuple, or None
    when there are no pairs. The alternatives are joined longest phrase
    first (load_pairs' order), so at each position the longest heard phrase
    wins (`log file` beats `log`); the `\\b` anchors keep `log` from
    matching inside `logger`.
    """
    if not pairs:
        return None
    pattern = re.compile(
        r"\b(?:" + "|".join(re.escape(heard) for heard, _ in pairs) + r")\b",
        re.IGNORECASE,
    )
    lookup = {}
    for heard, correct in pairs:
        lookup.setdefault(heard.lower(), correct)
    return pattern, lookup


def apply_replacements(text, patterns):
    """Apply the corrections in one pass, carrying the case of the heard
    text over (Lug -> Log, LUG -> LOG).

    One pass matters: a correction is never re-scanned, so `log file` ->
    `log book` cannot then be rewritten by a `log` -> `login` pair (the
    result `log book` stays). Applying the pairs one after another, as this
    used to, rewrote every correction with the pairs behind it.
    """
    if patterns is None:
        return text
    pattern, lookup = patterns

    def sub(match):
        word = match.group(0)
        correct = lookup[word.lower()]
        if word.isupper():
            return correct.upper()
        if word.islower():
            return correct.lower()
        if word[:1].isupper():
            return correct[:1].upper() + correct[1:]
        return correct

    return pattern.sub(sub, text)


def exit_quietly_on_broken_pipe():
    """A downstream reader exited early (e.g. `ai-say` finished): point
    stdout at devnull and stop, without a BrokenPipeError traceback."""
    os.dup2(os.open(os.devnull, os.O_WRONLY), sys.stdout.fileno())
    raise SystemExit(0)