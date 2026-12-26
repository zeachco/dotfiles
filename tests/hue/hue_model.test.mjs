// Tests for the Hue widget's pure logic (configs/omarchy/.config/omarchy/
// plugins/olivier.hue/HueModel.js), which HueWidget.qml imports as
// "HueModel.js". The file carries a `module.exports` guard purely so a node
// test can load it; Quickshell never sees that branch.
//
// plain() is the security pin: bridge-supplied room and scene names reach
// Omarchy-owned components (Button, PopupCard) whose Text format the plugin
// cannot set, so markup characters must be stripped before they get there.
// A regression here would put untrusted text into a rich-text sink.
//
// Run: node --test tests/hue/

import test from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const MODEL = join(
  HERE,
  "..",
  "..",
  "configs",
  "omarchy",
  ".config",
  "omarchy",
  "plugins",
  "olivier.hue",
  "HueModel.js",
);

const require = createRequire(import.meta.url);
const {
  anyRoomOn,
  allBrightness,
  allRoomsArgs,
  MAX_ROOMS_PER_CMD,
  plain,
  scenesForRoom,
  lastSceneFor,
  GLYPH_ON,
  GLYPH_OFF,
  GLYPH_REFRESH,
  GLYPH_CHEVRON_RIGHT,
  GLYPH_CHEVRON_DOWN,
} = require(MODEL);

test("anyRoomOn is false for empty, missing, or all-off rooms", () => {
  assert.equal(anyRoomOn([]), false);
  assert.equal(anyRoomOn(undefined), false);
  assert.equal(anyRoomOn([{ id: "1", on: false }]), false);
  assert.equal(anyRoomOn([{ id: "1", on: null }]), false);
});

test("anyRoomOn is true when one room is on", () => {
  assert.equal(anyRoomOn([{ id: "1", on: false }, { id: "2", on: true }]), true);
});

test("allRoomsArgs chunks room ids by MAX_ROOMS_PER_CMD and ends with --on/--off", () => {
  const rooms = Array.from({ length: 23 }, (_, i) => ({ id: "r" + i, on: false }));
  const on = allRoomsArgs(rooms, true);
  assert.equal(on.length, 3); // 10 + 10 + 3
  assert.equal(on[0][0], "set");
  assert.equal(on[0][1], "room");
  assert.equal(on[0].length, MAX_ROOMS_PER_CMD + 3); // set room + 10 ids + flag
  assert.equal(on[0][MAX_ROOMS_PER_CMD + 2], "--on");
  assert.deepEqual(on[2], ["set", "room", "r20", "r21", "r22", "--on"]);
  assert.equal(allRoomsArgs(rooms, false)[0].at(-1), "--off");
});

test("allRoomsArgs skips rooms without an id and handles empty input", () => {
  assert.deepEqual(allRoomsArgs([], true), []);
  assert.deepEqual(allRoomsArgs(null, false), []);
  assert.deepEqual(allRoomsArgs([null, {}, { id: "b" }], false), [
    ["set", "room", "b", "--off"],
  ]);
});

test("allRoomsArgs adds --brightness only when turning on with a level", () => {
  const rooms = [
    { id: "a", on: true },
    { id: "b", on: true },
  ];
  assert.deepEqual(allRoomsArgs(rooms, true, 42.6), [
    ["set", "room", "a", "b", "--on", "--brightness", "43"],
  ]);
  // A level with --off is meaningless: drop it.
  assert.deepEqual(allRoomsArgs(rooms, false, 50), [
    ["set", "room", "a", "b", "--off"],
  ]);
  assert.deepEqual(allRoomsArgs(rooms, true, null), [
    ["set", "room", "a", "b", "--on"],
  ]);
});

test("allBrightness averages the rooms that are on and report a level", () => {
  assert.equal(allBrightness([]), null);
  assert.equal(allBrightness(null), null);
  assert.equal(allBrightness([{ on: false, brightness: 80 }]), null);
  assert.equal(allBrightness([{ on: true, brightness: null }]), null);
  assert.equal(
    allBrightness([
      { on: true, brightness: 40 },
      { on: true, brightness: 100 },
      { on: false, brightness: 10 },
      { on: true, brightness: undefined },
    ]),
    70,
  );
  assert.equal(allBrightness([{ on: true, brightness: 33 }, { on: true, brightness: 34 }]), 34);
});

test("plain removes tags and stray angle brackets, keeps the rest", () => {
  assert.equal(plain("Living Room"), "Living Room");
  assert.equal(plain("<b>x</b>"), "x");
  assert.equal(
    plain('<img src="https://example.invalid/x.png">onmouseover'),
    "onmouseover",
  );
  // A <...> pair is read as one tag and removed with its contents.
  assert.equal(plain("a < b > c"), "a  c");
  assert.equal(plain("5 < 6"), "5  6");
  assert.equal(plain(null), "");
  assert.equal(plain(undefined), "");
  assert.equal(plain(42), "42");
});

test("scenesForRoom keeps bridge order and only that room's scenes", () => {
  const scenes = [
    { id: "1", name: "Relax", room: "Bedroom" },
    { id: "2", name: "Soho", room: "Salon" },
    { id: "3", name: "Rest", room: "Bedroom" },
    { id: "4", name: "Orphan", room: null },
  ];
  assert.deepEqual(
    scenesForRoom(scenes, "Bedroom").map((s) => s.name),
    ["Relax", "Rest"],
  );
  assert.deepEqual(scenesForRoom(scenes, "Bureau"), []);
  assert.deepEqual(scenesForRoom(scenes, ""), []);
  assert.deepEqual(scenesForRoom(null, "Bedroom"), []);
});

test("lastSceneFor: pending room reads the optimistic map, others the state file", () => {
  const state = { Bedroom: "Relax", Salon: "Soho" };
  const optimistic = { Bureau: "Tokyo" };
  // No pending room: the state file rules.
  assert.equal(lastSceneFor("Bedroom", state, "", optimistic), "Relax");
  assert.equal(lastSceneFor("Salon", state, "", optimistic), "Soho");
  assert.equal(lastSceneFor("Bureau", state, "", optimistic), "");
  // The pending room reads the optimistic map, not the state file.
  assert.equal(lastSceneFor("Bureau", state, "Bureau", optimistic), "Tokyo");
  assert.equal(lastSceneFor("Bureau", state, "Bureau", {}), "");
  // A pending room that is not this room changes nothing here.
  assert.equal(lastSceneFor("Bedroom", state, "Bureau", optimistic), "Relax");
  assert.equal(lastSceneFor("", state, "", optimistic), "");
  assert.equal(lastSceneFor("Bedroom", null, "", null), "");
});

test("glyphs are the md set past U+FFFF", () => {
  assert.equal(GLYPH_ON.codePointAt(0), 0xf0335);
  assert.equal(GLYPH_OFF.codePointAt(0), 0xf0e4f);
  assert.equal(GLYPH_REFRESH.codePointAt(0), 0xf0450);
  assert.equal(GLYPH_CHEVRON_RIGHT.codePointAt(0), 0xf0142);
  assert.equal(GLYPH_CHEVRON_DOWN.codePointAt(0), 0xf0140);
});