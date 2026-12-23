#!/usr/bin/env python3
"""Collect Hue state for the olivier.hue bar widget.

Runs the openhue CLI with argument arrays (never a shell) and prints ONE
compact JSON line on stdout:

  {"configured": false}                      openhue missing or not paired
  {"configured": true, "error": "..."}       bridge unreachable / CLI error
  {"configured": true, "rooms": [...], "scenes": [...], "error": null}

Room row:   {"id": ..., "name": ..., "on": bool, "brightness": 0-100 | None}
Scene row:  {"id": ..., "name": ..., "room": <room name> | None}

The bar widget runs this when its card opens, every 30 s while the card is
open, and about a second after every command it sends (HueWidget.qml).

The bridge is a local device, but its answers are still untrusted input for
the bar: lists are capped, strings truncated, and the QML side renders
everything as plain text.

Field mapping against `openhue get rooms --json` / `get scenes --json` is
lenient on purpose: it looks for the CLIP v2 shapes first (metadata.name,
action.on.on, action.dimming.brightness, group.rid) and falls back to flat
ones, because the CLI has wrapped or renamed fields between versions.
TODO(pairing): pin the exact shape against a real bridge and tighten this.
"""

import json
import os
import shutil
import subprocess
import sys

MAX_ITEMS = 32
MAX_NAME = 64
TIMEOUT_S = 10


def config_paths():
    """Where openhue keeps its bridge key (both documented locations)."""
    xdg = os.environ.get("XDG_CONFIG_HOME") or os.path.expanduser("~/.config")
    return [
        os.path.expanduser("~/.openhue/config.yaml"),
        os.path.join(xdg, "openhue", "config.yaml"),
    ]


def is_paired():
    return any(os.path.exists(path) for path in config_paths())


def run_openhue(*args):
    """Return (ok, payload): parsed JSON on success, an error string on failure."""
    exe = shutil.which("openhue")
    if exe is None:
        return False, "openhue is not installed"
    try:
        proc = subprocess.run(
            [exe, *args],
            capture_output=True,
            text=True,
            timeout=TIMEOUT_S,
        )
    except subprocess.TimeoutExpired:
        return False, "openhue timed out"
    except OSError as exc:
        return False, "openhue failed to start: %s" % exc
    out = (proc.stdout or "").strip()
    if proc.returncode != 0:
        detail = (proc.stderr or "").strip() or out or "exit %d" % proc.returncode
        return False, detail[:300]
    try:
        return True, json.loads(out)
    except json.JSONDecodeError:
        return False, out[:300] or "empty output"


def _first(item, *paths):
    """First present value among dot-paths in a nested dict/list payload."""
    for path in paths:
        node = item
        for key in path.split("."):
            if isinstance(node, dict) and key in node:
                node = node[key]
            elif isinstance(node, list) and key.isdigit() and int(key) < len(node):
                node = node[int(key)]
            else:
                node = None
                break
        if node is not None:
            return node
    return None


def _id(item):
    raw = _first(item, "id", "rid", "metadata.id")
    return str(raw) if raw is not None else ""


def _name(item):
    raw = _first(item, "metadata.name", "name", "group.metadata.name")
    return str(raw)[:MAX_NAME] if raw is not None else ""


def _on(item):
    val = _first(item, "action.on.on", "on.on", "on", "group.action.on.on")
    if isinstance(val, bool):
        return val
    if isinstance(val, str):
        return val.lower() in ("true", "on", "1", "yes")
    return None


def _brightness(item):
    """Bridge brightness normalized to 0-100, or None.

    The CLI may report the raw CLIP scale (0-254 or 0-65534) instead of the
    0-100 the widget shows, so normalize by magnitude.
    """
    val = _first(item, "action.dimming.brightness", "dimming.brightness", "brightness")
    if not isinstance(val, (int, float)) or isinstance(val, bool):
        return None
    val = float(val)
    if val > 100:
        if val <= 255:
            val = val / 255.0 * 100.0
        else:
            val = val / 65534.0 * 100.0
    return int(round(val))


def _list(payload):
    if isinstance(payload, list):
        return payload
    if isinstance(payload, dict):
        data = payload.get("data")
        if isinstance(data, list):
            return data
    return None


def room_row(item):
    return {
        "id": _id(item),
        "name": _name(item),
        "on": _on(item),
        "brightness": _brightness(item),
    }


def scene_rows(items, room_names):
    rows = []
    for item in items:
        room_id = _first(item, "group.rid", "group.id", "room.id", "room")
        room_name = None
        if room_id is not None:
            room_name = room_names.get(str(room_id))
        if room_name is None:
            raw = _first(item, "group.metadata.name", "room.name")
            room_name = str(raw)[:MAX_NAME] if raw else None
        rows.append({"id": _id(item), "name": _name(item), "room": room_name})
    return rows


def emit(doc):
    sys.stdout.write(json.dumps(doc, separators=(",", ":")) + "\n")


def main():
    if shutil.which("openhue") is None or not is_paired():
        emit({"configured": False})
        return 0

    rooms_ok, rooms_payload = run_openhue("get", "rooms", "--json")
    scenes_ok, scenes_payload = run_openhue("get", "scenes", "--json")

    if not rooms_ok and not scenes_ok:
        error = rooms_payload if isinstance(rooms_payload, str) else "bridge error"
        emit({"configured": True, "error": error})
        return 0

    error = None
    if not rooms_ok:
        error = rooms_payload
    elif not scenes_ok:
        error = scenes_payload

    rooms = []
    if rooms_ok:
        rooms = [room_row(r) for r in (_list(rooms_payload) or [])[:MAX_ITEMS]]
    room_names = {r["id"]: r["name"] for r in rooms if r["id"]}

    scenes = []
    if scenes_ok:
        scenes = scene_rows((_list(scenes_payload) or [])[:MAX_ITEMS], room_names)

    emit({"configured": True, "rooms": rooms, "scenes": scenes, "error": error})
    return 0


if __name__ == "__main__":
    sys.exit(main())