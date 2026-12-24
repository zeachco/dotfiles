#!/usr/bin/env python3
"""Test suite for the olivier.hue collector (hue_data.py).

Runs the collector against a stub `openhue` on PATH and a fake HOME: no
bridge, no real CLI, no bar needed. Pins the output contract the bar widget
parses -- one compact JSON line, the room and scene row shapes, the
not-installed / not-paired / error paths, brightness normalization, name
truncation, and the list caps.

The fixtures below mirror the real openhue 0.27 payloads captured on
2026-12-23 (`openhue get rooms --json` and `get scenes --json`): PascalCase
struct fields, room state under GroupedLight.HueData, scenes carrying their
room in Parent. If a future openhue release changes the JSON, re-run this
suite against the real output.

Run:  python3 -B tests/hue/test_hue_data.py
"""

import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
COLLECTOR = (
    HERE.parent.parent
    / "configs"
    / "omarchy"
    / ".config"
    / "omarchy"
    / "plugins"
    / "olivier.hue"
    / "hue_data.py"
)


def room(rid, name, on, brightness=None):
    hue = {"on": {"on": on}}
    if brightness is not None:
        hue["dimming"] = {"brightness": brightness}
    return {
        "Id": rid,
        "Name": name,
        "Type": "room",
        "GroupedLight": {"Id": "gl-" + rid, "HueData": hue},
    }


def scene(sid, name, room_name, room_type="room"):
    parent = None
    if room_name is not None:
        parent = {"Id": "p-" + sid, "Name": room_name, "Type": room_type}
    return {"Id": sid, "Name": name, "Type": "scene", "Parent": parent}


ROOMS_REAL = json.dumps(
    [
        room("r1", "Bedroom", True, 60.08),
        room("r2", "Salon", False),
    ]
)

SCENES_REAL = json.dumps(
    [
        scene("s1", "Relax", "Bedroom"),
        scene("s2", "Nightlight", "Bedroom"),
        scene("s3", "Soho", "Salon"),
        scene("s4", "Orphan", None),
    ]
)


def make_stub(bin_dir, rooms_json=None, scenes_json=None, rooms_fail=False, scenes_fail=False):
    """Write a stub openhue printing fixture JSON per subcommand."""
    lines = ["#!/bin/sh"]
    for sub, payload, fail in (
        ("rooms", rooms_json, rooms_fail),
        ("scenes", scenes_json, scenes_fail),
    ):
        if fail:
            lines.append(
                'if [ "$1 $2" = "get %s" ]; then echo "bridge timeout" >&2; exit 1; fi' % sub
            )
        elif payload is not None:
            # The fixtures hold double quotes only, so single-quoting them
            # for the shell is safe.
            lines.append(
                'if [ "$1 $2" = "get %s" ]; then printf \'%%s\\n\' \'%s\'; exit 0; fi'
                % (sub, payload)
            )
    lines.append("exit 1")
    stub = bin_dir / "openhue"
    stub.write_text("\n".join(lines) + "\n")
    stub.chmod(stub.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def run_collector(paired=True, with_openhue=True, last_scenes=None, extra_args=None, **stub_kwargs):
    """Run the collector in a subprocess with a stub CLI and a fake HOME."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        bin_dir = tmp / "bin"
        bin_dir.mkdir()
        if with_openhue:
            make_stub(bin_dir, **stub_kwargs)
        home = tmp / "home"
        config_home = home / ".config"
        config_home.mkdir(parents=True)
        if paired:
            (config_home / "openhue").mkdir()
            (config_home / "openhue" / "config.yaml").write_text("bridge: 192.0.2.1\n")
            if last_scenes:
                (config_home / "openhue" / "last-scene.json").write_text(json.dumps(last_scenes))
        env = dict(os.environ)
        env["HOME"] = str(home)
        env["XDG_CONFIG_HOME"] = str(config_home)
        env["PATH"] = "%s:/usr/bin:/bin" % bin_dir
        return subprocess.run(
            [sys.executable, "-B", str(COLLECTOR)] + (extra_args or []),
            capture_output=True,
            text=True,
            env=env,
            timeout=30,
        )


class TestHueData(unittest.TestCase):
    def test_output_is_one_json_line(self):
        proc = run_collector(paired=False)
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(len(proc.stdout.strip().splitlines()), 1)

    def test_missing_cli_reports_not_installed(self):
        proc = run_collector(paired=True, with_openhue=False)
        self.assertEqual(json.loads(proc.stdout), {"installed": False, "configured": False})

    def test_installed_but_not_paired(self):
        proc = run_collector(paired=False)
        self.assertEqual(json.loads(proc.stdout), {"installed": True, "configured": False})

    def test_rooms_and_scenes_map_to_widget_rows(self):
        proc = run_collector(rooms_json=ROOMS_REAL, scenes_json=SCENES_REAL)
        doc = json.loads(proc.stdout)
        self.assertEqual(doc["installed"], True)
        self.assertEqual(doc["configured"], True)
        self.assertIsNone(doc["error"])
        self.assertEqual(
            doc["rooms"][0],
            {"id": "r1", "name": "Bedroom", "on": True, "brightness": 60},
        )
        self.assertFalse(doc["rooms"][1]["on"])
        self.assertIsNone(doc["rooms"][1]["brightness"])
        # Scenes come back alpha-ordered within the whole list (the widget
        # groups them per room, so bridge order would be random to the eye).
        self.assertEqual(
            [(s["name"], s["room"]) for s in doc["scenes"]],
            [("Nightlight", "Bedroom"), ("Orphan", None), ("Relax", "Bedroom"), ("Soho", "Salon")],
        )
        self.assertEqual(doc["scenes"][0], {"id": "s2", "name": "Nightlight", "room": "Bedroom"})
        self.assertEqual(doc["scenes"][3], {"id": "s3", "name": "Soho", "room": "Salon"})

    def test_brightness_normalized_from_raw_scales(self):
        rooms = json.dumps(
            [
                room("a", "A", True, 60.08),
                room("b", "B", True, 254),
                room("c", "C", True, 32767),
                room("d", "D", True, 50),
            ]
        )
        proc = run_collector(rooms_json=rooms, scenes_json=SCENES_REAL)
        doc = json.loads(proc.stdout)
        self.assertEqual([r["brightness"] for r in doc["rooms"]], [60, 100, 50, 50])

    def test_scene_outside_a_room_has_no_room(self):
        proc = run_collector(rooms_json=ROOMS_REAL, scenes_json=SCENES_REAL)
        doc = json.loads(proc.stdout)
        orphan = [s for s in doc["scenes"] if s["name"] == "Orphan"][0]
        self.assertIsNone(orphan["room"])

    def test_scene_failure_keeps_rooms_and_sets_error(self):
        proc = run_collector(rooms_json=ROOMS_REAL, scenes_json=SCENES_REAL, scenes_fail=True)
        doc = json.loads(proc.stdout)
        self.assertTrue(doc["configured"])
        self.assertIn("bridge timeout", doc["error"])
        self.assertEqual(len(doc["rooms"]), 2)
        self.assertEqual(doc["scenes"], [])

    def test_both_failing_reports_error_without_rooms(self):
        proc = run_collector(rooms_fail=True, scenes_fail=True)
        doc = json.loads(proc.stdout)
        self.assertTrue(doc["configured"])
        self.assertIn("bridge timeout", doc["error"])
        self.assertNotIn("rooms", doc)

    def test_lists_are_capped(self):
        many_rooms = json.dumps([room("r%d" % i, "Room %d" % i, False) for i in range(40)])
        many_scenes = json.dumps([scene("s%d" % i, "Scene %d" % i, "Room 0") for i in range(200)])
        proc = run_collector(rooms_json=many_rooms, scenes_json=many_scenes)
        doc = json.loads(proc.stdout)
        self.assertEqual(len(doc["rooms"]), 32)
        self.assertEqual(len(doc["scenes"]), 128)

    def test_long_names_are_truncated(self):
        rooms = json.dumps([room("x", "L" * 100, True)])
        proc = run_collector(rooms_json=rooms, scenes_json=SCENES_REAL)
        self.assertEqual(len(json.loads(proc.stdout)["rooms"][0]["name"]), 64)

    def test_scenes_are_alpha_ordered_case_insensitively(self):
        scenes = json.dumps(
            [
                scene("s1", "relax", "Bedroom"),
                scene("s2", "Aurora", "Bedroom"),
                scene("s3", "Soho", "Salon"),
            ]
        )
        proc = run_collector(rooms_json=ROOMS_REAL, scenes_json=scenes)
        names = [s["name"] for s in json.loads(proc.stdout)["scenes"]]
        self.assertEqual(names, ["Aurora", "relax", "Soho"])

    def test_last_scenes_read_from_state_file(self):
        proc = run_collector(
            rooms_json=ROOMS_REAL,
            scenes_json=SCENES_REAL,
            last_scenes={"Bedroom": "Relax"},
        )
        doc = json.loads(proc.stdout)
        self.assertEqual(doc["lastScenes"], {"Bedroom": "Relax"})

    def test_last_scenes_absent_is_empty(self):
        proc = run_collector(rooms_json=ROOMS_REAL, scenes_json=SCENES_REAL)
        self.assertEqual(json.loads(proc.stdout)["lastScenes"], {})

    def test_set_scene_command_records_the_last_scene(self):
        proc = run_collector(
            rooms_json=ROOMS_REAL,
            scenes_json=SCENES_REAL,
            extra_args=["set", "scene", "Relax", "-r", "Bedroom"],
        )
        doc = json.loads(proc.stdout)
        self.assertEqual(doc["lastScenes"], {"Bedroom": "Relax"})

    def test_other_commands_do_not_touch_the_state_file(self):
        proc = run_collector(
            rooms_json=ROOMS_REAL,
            scenes_json=SCENES_REAL,
            extra_args=["set", "room", "Bedroom", "--on"],
        )
        self.assertEqual(json.loads(proc.stdout)["lastScenes"], {})

    def test_set_scene_without_room_is_ignored(self):
        proc = run_collector(
            rooms_json=ROOMS_REAL,
            scenes_json=SCENES_REAL,
            extra_args=['set', 'scene', 'Soho'],
        )
        self.assertEqual(json.loads(proc.stdout)['lastScenes'], {})


if __name__ == "__main__":
    unittest.main()