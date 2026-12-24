#!/usr/bin/env python3
"""Collect Hue state for the olivier.hue bar widget.

Runs the openhue CLI with argument arrays (never a shell) and prints ONE
compact JSON line on stdout:

  {"installed": false, "configured": false}   openhue is not on PATH
  {"installed": true, "configured": false}    openhue present, bridge not paired
  {"installed": true, "configured": true, "error": "..."}   bridge unreachable
  {"installed": true, "configured": true, "rooms": [...], "scenes": [...], "error": null}

Room row:  {"id": ..., "name": ..., "on": bool | None, "brightness": 0-100 | None}
Scene row: {"id": ..., "name": ..., "room": <room name> | None}

The bar widget runs this when its card opens, every 30 s while the card is
open, and about a second after every command it sends (HueWidget.qml).

Pinned against openhue 0.27 on 2026-12-23 (`openhue get rooms --json` and
`openhue get scenes --json`):

  room:  {Id, Name, Type: "room", GroupedLight: {HueData: {
            on: {on: bool}, dimming: {brightness: 60.08}}}}
  scene: {Id, Name, Type: "scene", Parent: {Id, Name, Type: "room"}}

The bridge is a local device, but its answers are still untrusted input for
the bar: lists are capped, strings truncated, and the QML side renders
everything as plain text.
"""

import json
import os
import shutil
import subprocess
import sys

CONFIG_DIR = os.path.join(
    os.environ.get("XDG_CONFIG_HOME") or os.path.expanduser("~/.config"), "openhue"
)
# The last scene activated per room, so the widget can highlight it. Machine
# state next to the bridge key, never part of the payload.
LAST_SCENE_FILE = "last-scene.json"
MAX_ROOMS = 32
MAX_SCENES = 128
MAX_NAME = 64
TIMEOUT_S = 10


def config_paths():
    """Where openhue keeps its bridge key: $XDG_CONFIG_HOME/openhue, else ~/.openhue."""
    xdg = os.environ.get("XDG_CONFIG_HOME") or os.path.expanduser("~/.config")
    return [
        os.path.expanduser("~/.openhue/config.yaml"),
        os.path.join(xdg, "openhue", "config.yaml"),
    ]


def is_paired():
    return any(os.path.exists(path) for path in config_paths())


def load_last_scenes():
    """{"room name": scene name} from the state file, or {}."""
    try:
        with open(os.path.join(CONFIG_DIR, LAST_SCENE_FILE)) as handle:
            data = json.load(handle)
    except (OSError, ValueError):
        return {}
    if not isinstance(data, dict):
        return {}
    return {
        str(k)[:MAX_NAME]: str(v)[:MAX_NAME] for k, v in data.items() if k and v
    }


def save_last_scenes(scenes):
    """Merge the touched rooms into the state file (best effort)."""
    if not scenes:
        return
    try:
        merged = load_last_scenes()
        merged.update(scenes)
        os.makedirs(CONFIG_DIR, exist_ok=True)
        tmp = os.path.join(CONFIG_DIR, LAST_SCENE_FILE + ".tmp")
        with open(tmp, "w") as handle:
            json.dump(merged, handle, separators=(",", ":"))
        os.replace(tmp, os.path.join(CONFIG_DIR, LAST_SCENE_FILE))
    except OSError:
        pass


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
    raw = _first(item, "Id", "id", "rid", "metadata.id")
    return str(raw) if raw is not None else ""


def _name(item):
    # "Name" first: openhue 0.27 prints Go struct field names (PascalCase).
    raw = _first(item, "Name", "name", "metadata.name", "group.metadata.name")
    return str(raw)[:MAX_NAME] if raw is not None else ""


def _bool(val):
    if isinstance(val, bool):
        return val
    if isinstance(val, dict) and "on" in val:
        return _bool(val["on"])
    if isinstance(val, str):
        return val.lower() in ("true", "on", "1", "yes")
    return None


def _on(item):
    return _bool(
        _first(
            item,
            "GroupedLight.HueData.on.on",
            "action.on.on",
            "on.on",
            "on",
            "group.action.on.on",
        )
    )


def _brightness(item):
    """Bridge brightness normalized to 0-100, or None.

    openhue 0.27 reports brightness as a 0-100 float (60.08). Older or raw
    CLIP output may use the 0-254 (or 0-65534) scale; normalize by magnitude.
    """
    val = _first(
        item,
        "GroupedLight.HueData.dimming.brightness",
        "action.dimming.brightness",
        "dimming.brightness",
        "brightness",
    )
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
        parent = item.get("Parent")
        room_name = None
        if isinstance(parent, dict) and parent.get("Type") == "room" and parent.get("Name"):
            room_name = str(parent["Name"])[:MAX_NAME]
        if room_name is None:
            room_id = _first(item, "Parent.Id", "group.rid", "group.id", "room.id")
            if room_id is not None:
                room_name = room_names.get(str(room_id))
        if room_name is None:
            raw = _first(item, "group.metadata.name", "room.name")
            if raw:
                room_name = str(raw)[:MAX_NAME]
        rows.append({"id": _id(item), "name": _name(item), "room": room_name})
    # The widget shows one room's scenes at a time; alpha order makes a long
    # room (37 scenes here) easy to scan instead of bridge order.
    rows.sort(key=lambda r: (r["name"].lower(), r["id"]))
    return rows


def emit(doc):
    sys.stdout.write(json.dumps(doc, separators=(",", ":")) + "\n")


def parse_last_scene_args(args):
    """{"room": scene} from `set scene <name> ... -r <room>`, or {}.

    Only the exact shape the widget sends is remembered: a bare scene name,
    or one with -r/--room. Anything else (dynamic palettes, other commands)
    is ignored, so the file cannot fill with junk.
    """
    if not args or args[0] != "set" or len(args) < 3 or args[1] != "scene":
        return {}
    name = args[2]
    if not name or name.startswith("-"):
        return {}
    room = None
    for i in range(3, len(args) - 1):
        if args[i] in ("-r", "--room"):
            room = args[i + 1]
            break
    if not room or room.startswith("-"):
        return {}
    return {room[:MAX_NAME]: name[:MAX_NAME]}


def main():
    if shutil.which("openhue") is None:
        emit({"installed": False, "configured": False})
        return 0
    if not is_paired():
        emit({"installed": True, "configured": False})
        return 0

    # `set scene <name> -r <room>` is a fire-and-forget command from the bar;
    # remember which room's scene was last activated so the widget highlights
    # it on the next fetch.
    save_last_scenes(parse_last_scene_args(sys.argv[1:]))

    rooms_ok, rooms_payload = run_openhue("get", "rooms", "--json")
    scenes_ok, scenes_payload = run_openhue("get", "scenes", "--json")

    if not rooms_ok and not scenes_ok:
        error = rooms_payload if isinstance(rooms_payload, str) else "bridge error"
        emit({"installed": True, "configured": True, "error": error})
        return 0

    error = None
    if not rooms_ok:
        error = rooms_payload
    elif not scenes_ok:
        error = scenes_payload

    rooms = []
    if rooms_ok:
        rooms = [room_row(r) for r in (_list(rooms_payload) or [])[:MAX_ROOMS]]
    room_names = {r["id"]: r["name"] for r in rooms if r["id"]}

    scenes = []
    if scenes_ok:
        scenes = scene_rows((_list(scenes_payload) or [])[:MAX_SCENES], room_names)

    emit(
        {
            "installed": True,
            "configured": True,
            "rooms": rooms,
            "scenes": scenes,
            "error": error,
            "lastScenes": load_last_scenes(),
        }
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())