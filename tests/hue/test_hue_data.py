#!/usr/bin/env python3
"""Test suite for the olivier.hue collector (hue_data.py).

Runs the collector against a stub `openhue` on PATH and a fake HOME: no
bridge, no real CLI, no bar needed. Pins the output contract the bar widget
parses -- one compact JSON line, the room and scene row shapes, the
not-paired and error paths, brightness normalization, name truncation, and
the list cap.

The stub prints CLIP-v2-shaped fixtures (metadata.name, action.on.on,
action.dimming.brightness, group.rid), the shape the collector maps first.
If a future openhue release changes the JSON, this suite keeps passing on
the old shape while the widget shows nothing: re-run it against the real
`openhue get rooms --json` output when that happens.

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

ROOMS_CLIP = json.dumps(
    {
        "data": [
            {
                "id": "g1",
                "metadata": {"name": "Living Room"},
                "action": {"on": {"on": True}, "dimming": {"brightness": 254}},
            },
            {
                "id": "g2",
                "metadata": {"name": "Studio"},
                "action": {"on": {"on": False}},
            },
        ]
    }
)

SCENES_CLIP = json.dumps(
    {
        "data": [
            {"id": "s1", "metadata": {"name": "Relax"}, "group": {"rid": "g1"}},
            {"id": "s2", "metadata": {"name": "Aurora"}},
        ]
    }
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


def run_collector(paired=True, with_openhue=True, **stub_kwargs):
    """Run the collector in a subprocess with a stub CLI and a fake HOME."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        bin_dir = tmp / "bin"
        bin_dir.mkdir()
        if with_openhue:
            make_stub(bin_dir, **stub_kwargs)
        home = tmp / "home"
        (home / ".config").mkdir(parents=True)
        if paired:
            (home / ".openhue").mkdir()
            (home / ".openhue" / "config.yaml").write_text("bridge_id: test\n")
        env = dict(os.environ)
        env["HOME"] = str(home)
        env["XDG_CONFIG_HOME"] = str(home / ".config")
        env["PATH"] = "%s:%s" % (bin_dir, env.get("PATH", ""))
        return subprocess.run(
            [sys.executable, "-B", str(COLLECTOR)],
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

    def test_not_paired_reports_unconfigured(self):
        proc = run_collector(paired=False)
        self.assertEqual(json.loads(proc.stdout), {"configured": False})

    def test_missing_cli_reports_unconfigured(self):
        proc = run_collector(paired=True, with_openhue=False)
        self.assertEqual(json.loads(proc.stdout)["configured"], False)

    def test_rooms_and_scenes_map_to_widget_rows(self):
        proc = run_collector(rooms_json=ROOMS_CLIP, scenes_json=SCENES_CLIP)
        doc = json.loads(proc.stdout)
        self.assertTrue(doc["configured"])
        self.assertIsNone(doc["error"])
        self.assertEqual(
            doc["rooms"][0],
            {"id": "g1", "name": "Living Room", "on": True, "brightness": 100},
        )
        self.assertFalse(doc["rooms"][1]["on"])
        self.assertIsNone(doc["rooms"][1]["brightness"])
        self.assertEqual(doc["scenes"][0], {"id": "s1", "name": "Relax", "room": "Living Room"})
        self.assertEqual(doc["scenes"][1], {"id": "s2", "name": "Aurora", "room": None})

    def test_brightness_normalized_from_clip_scales(self):
        rooms = json.dumps(
            {
                "data": [
                    {
                        "id": "a",
                        "metadata": {"name": "A"},
                        "action": {"on": {"on": True}, "dimming": {"brightness": 254}},
                    },
                    {
                        "id": "b",
                        "metadata": {"name": "B"},
                        "action": {"on": {"on": True}, "dimming": {"brightness": 32767}},
                    },
                    {
                        "id": "c",
                        "metadata": {"name": "C"},
                        "action": {"on": {"on": True}, "dimming": {"brightness": 50}},
                    },
                ]
            }
        )
        proc = run_collector(rooms_json=rooms, scenes_json=SCENES_CLIP)
        doc = json.loads(proc.stdout)
        self.assertEqual([r["brightness"] for r in doc["rooms"]], [100, 50, 50])

    def test_scene_failure_keeps_rooms_and_sets_error(self):
        proc = run_collector(rooms_json=ROOMS_CLIP, scenes_json=SCENES_CLIP, scenes_fail=True)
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
        many = json.dumps(
            {
                "data": [
                    {"id": "g%d" % i, "metadata": {"name": "Room %d" % i}}
                    for i in range(40)
                ]
            }
        )
        proc = run_collector(rooms_json=many, scenes_json=SCENES_CLIP)
        self.assertEqual(len(json.loads(proc.stdout)["rooms"]), 32)

    def test_long_names_are_truncated(self):
        rooms = json.dumps(
            {"data": [{"id": "x", "metadata": {"name": "L" * 100}, "action": {"on": {"on": True}}}]}
        )
        proc = run_collector(rooms_json=rooms, scenes_json=SCENES_CLIP)
        self.assertEqual(len(json.loads(proc.stdout)["rooms"][0]["name"]), 64)


if __name__ == "__main__":
    unittest.main()