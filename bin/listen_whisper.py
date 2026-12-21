#!/usr/bin/env python3
"""The `listen` whisper provider: mic -> ffmpeg -> VAD -> transcript lines.

Run by bin/listen (LISTEN_PROVIDER=whisper, the default) with the
faster-whisper venv's interpreter -- never by hand:
    ~/.local/share/listen-stt/bin/python ~/dotfiles/bin/listen_whisper.py

Output contract (micd, audio-mode and converse read it): one line per
utterance, `[HH:MM:SS #N] text`, stamped with the time the speech STARTED
(a 10 s answer is written about 11 s after it began). With LISTEN_EVENTS=1,
`[EVT] listening` / `[EVT] done` lines frame each utterance for the
keyboard-ring overlay (micd drives the los addon with them).

The pieces shared with the mock provider (line counter, word corrections,
the broken-pipe exit) live in listen_common.py.
"""

import os
import select
import subprocess
import sys
import time

import numpy as np
from faster_whisper import WhisperModel
from faster_whisper.vad import VadOptions, get_speech_timestamps

from listen_common import (
    apply_replacements,
    exit_quietly_on_broken_pipe,
    load_pairs,
    next_line_id,
    replacement_patterns,
)

SR = 16000
model_name = os.environ.get("LISTEN_MODEL", "small")
language = os.environ.get("LISTEN_LANGUAGE", "en") or None
source = os.environ.get("LISTEN_SOURCE", "mic")
silence_s = float(os.environ.get("LISTEN_SILENCE_MS", "700")) / 1000
max_utt_s = float(os.environ.get("LISTEN_MAX_UTTERANCE_S", "25"))

err = sys.stderr
print(f"listen: loading whisper model {model_name!r} ...", file=err)
model = WhisperModel(model_name, device="cpu", compute_type="int8")
print("listen: listening (Ctrl+C to stop)", file=err)

# Custom word corrections: `heard=correct` pairs, longest phrase first,
# whole-word and case-insensitive, the heard text's case carried over.
REPLACEMENTS = replacement_patterns(load_pairs())


def mic_candidates():
    cands = []
    explicit = os.environ.get("LISTEN_SOURCE_DEVICE")
    if explicit:
        cands.append(explicit)
    try:
        pactl = subprocess.run(["pactl", "get-default-source"],
                              capture_output=True, text=True, timeout=3)
        if pactl.returncode == 0 and pactl.stdout.strip():
            cands.append(pactl.stdout.strip())
    except (OSError, subprocess.TimeoutExpired):
        pass
    cands.append("default")
    return [c for i, c in enumerate(cands) if c not in cands[:i]]


def try_mic(device):
    proc = subprocess.Popen(
        ["ffmpeg", "-hide_banner", "-loglevel", "error",
         "-f", "pulse", "-i", device,
         "-ar", str(SR), "-ac", "1", "-f", "s16le", "pipe:1"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    r, _, _ = select.select([proc.stdout], [], [], 2.0)
    if not r:
        proc.kill()
        proc.wait()
        return None
    first = proc.stdout.read(4096)
    if not first:
        proc.kill()
        proc.wait()
        return None
    return proc, first


def audio_stream():
    if source == "stdin":
        while chunk := sys.stdin.buffer.read(65536):
            yield chunk
        return
    if source == "file":
        path = os.environ.get("LISTEN_FILE")
        if not path:
            raise SystemExit("listen: LISTEN_SOURCE=file needs LISTEN_FILE")
        proc = subprocess.Popen(
            ["ffmpeg", "-hide_banner", "-loglevel", "error", "-i", path,
             "-ar", str(SR), "-ac", "1", "-f", "s16le", "pipe:1"],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        while chunk := proc.stdout.read(65536):
            yield chunk
        return
    cmd = os.environ.get("LISTEN_MIC_CMD")
    if cmd:
        proc = subprocess.Popen(cmd, shell=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        while chunk := proc.stdout.read(65536):
            yield chunk
        return
    for device in mic_candidates():
        opened = try_mic(device)
        if opened is None:
            print(f"listen: input {device!r} unavailable, trying next", file=err)
            continue
        proc, first = opened
        yield first
        while chunk := proc.stdout.read(65536):
            yield chunk
        return
    raise SystemExit("listen: no working audio input device found")


def to_float32(raw):
    return np.frombuffer(raw, dtype=np.int16).astype(np.float32) / 32768.0


def transcribe(audio):
    if len(audio) < SR * 0.3:
        return ""
    segments, _ = model.transcribe(audio, language=language, beam_size=1, vad_filter=True)
    return " ".join(seg.text.strip() for seg in segments).strip()


# The `[HH:MM:SS]` stamp is when the speech STARTED, not when the line is written:
# a 10 s answer is written about 11 s after it began, and bin/audio-mode compares
# the start against its reply window. `started` is wall-clock seconds.
def emit(text, started):
    stamp = time.strftime("[%H:%M:%S", time.localtime(started)) + f" #{next_line_id()}] "
    sys.stdout.write(stamp + apply_replacements(text, REPLACEMENTS) + "\n")
    sys.stdout.flush()


# Voice-overlay events (LISTEN_EVENTS=1, consumed by micd -> los overlay):
# `[EVT] listening` once when speech starts, `[EVT] done` when the utterance
# ends. Off by default: bare `listen | something` keeps its pure transcript.
EVENTS = os.environ.get("LISTEN_EVENTS", "") == "1"
speaking = False


def evt(kind):
    global speaking
    speaking = kind == "listening"
    if EVENTS:
        sys.stdout.write(f"[EVT] {kind}\n")
        sys.stdout.flush()


vad_opts = VadOptions(
    threshold=0.65,
    min_speech_duration_ms=300,
    max_speech_duration_s=max_utt_s,
    min_silence_duration_ms=int(silence_s * 1000),
    speech_pad_ms=200,
)

buffer = np.array([], dtype=np.float32)
tail_samples = int(SR * silence_s)
# Wall-clock seconds of the most recent buffer sample; `at` reads it live.
arrived = time.time()


def at(i):
    """Wall-clock seconds when buffer sample `i` was captured.

    The mic is real time, so the last sample arrived about `arrived`, and
    sample `i` sits (len(buffer) - i) / SR seconds before that. `arrived` and
    `buffer` are read live, so each pass just refreshes `arrived`.
    """
    return arrived - (len(buffer) - i) / SR


try:
    for raw in audio_stream():
        buffer = np.concatenate([buffer, to_float32(raw)])
        arrived = time.time()
        stamps = get_speech_timestamps(buffer, vad_opts, sampling_rate=SR)
        cut = None
        for seg in stamps:
            if len(buffer) - seg["end"] >= tail_samples:
                # A short utterance can finish inside the first pass that sees
                # it. Announce `listening` first so the ring goes blue before
                # the done flash: done-without-listening read as a stray blink.
                if not speaking:
                    evt("listening")
                text = transcribe(buffer[seg["start"]:seg["end"]])
                if text:
                    emit(text, at(seg["start"]))
                evt("done")
                cut = min(seg["end"] + SR // 10, len(buffer))
                break
        if cut is not None:
            buffer = buffer[cut:]
        else:
            # No finished utterance yet: speech sitting in the buffer means
            # the user is talking right now -- fire `listening` once.
            if stamps and not speaking:
                evt("listening")
            elif not stamps and speaking:
                evt("done")
            if buffer.size > SR * (max_utt_s + 5):
                mid = buffer.size // 2
                text = transcribe(buffer[:mid])
                if text:
                    emit(text, at(0))
                buffer = buffer[mid:]
    arrived = time.time()
    for seg in get_speech_timestamps(buffer, vad_opts, sampling_rate=SR):
        text = transcribe(buffer[seg["start"]:seg["end"]])
        if text:
            emit(text, at(seg["start"]))
    if speaking:
        evt("done")
except KeyboardInterrupt:
    print("listen: stopped", file=err)
    raise SystemExit(130)
except BrokenPipeError:
    # Downstream reader exited early (e.g. `ai-say` finished); stop quietly.
    exit_quietly_on_broken_pipe()