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
const { anyRoomOn, plain, sceneLabel, GLYPH_ON, GLYPH_OFF, GLYPH_REFRESH } =
  require(MODEL);

test("anyRoomOn is false for empty, missing, or all-off rooms", () => {
  assert.equal(anyRoomOn([]), false);
  assert.equal(anyRoomOn(undefined), false);
  assert.equal(anyRoomOn([{ id: "1", on: false }]), false);
  assert.equal(anyRoomOn([{ id: "1", on: null }]), false);
});

test("anyRoomOn is true when one room is on", () => {
  assert.equal(anyRoomOn([{ id: "1", on: false }, { id: "2", on: true }]), true);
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

test("sceneLabel joins name and room, plain-text safe", () => {
  assert.equal(sceneLabel({ name: "Relax", room: "Living Room" }), "Relax · Living Room");
  assert.equal(sceneLabel({ name: "Aurora" }), "Aurora");
  assert.equal(sceneLabel({ name: "<b>x</b>", room: "<i>r</i>" }), "x · r");
  assert.equal(sceneLabel(null), "");
});

test("glyphs are the md lightbulb pair past U+FFFF", () => {
  assert.equal(GLYPH_ON.codePointAt(0), 0xf0335);
  assert.equal(GLYPH_OFF.codePointAt(0), 0xf0e4f);
  assert.equal(GLYPH_REFRESH.codePointAt(0), 0xf0450);
});