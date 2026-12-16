// Tests for the tray plugin's pure logic (configs/omarchy/.config/omarchy/
// plugins/olivier.tray/TrayModel.js), which Tray.qml imports as "TrayModel.js".
//
// The file carries a `module.exports` guard purely so a node test can load it;
// Quickshell never sees that branch. The rules it pins are the ones that decide
// which tray icons the bar swallows: LocalSend's item (fresh id every launch,
// useless menu) is always hidden, and a Dropbox tray item is hidden only when
// the bar already shows the omarchy.dropbox widget -- otherwise hiding it would
// leave no Dropbox surface at all. A regression here silently drops or doubles
// tray icons on the bar, so each branch gets a test.
//
// Run: node --test tests/tray/

import test from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const MODEL = join(HERE, "..", "..", "configs", "omarchy", ".config", "omarchy", "plugins", "olivier.tray", "TrayModel.js");

const require = createRequire(import.meta.url);
const { itemNamed, entryId, layoutHasWidget, ownedByOmarchy } = require(MODEL);

const item = (fields) => ({ id: "", title: "", tooltipTitle: "", ...fields });

test("itemNamed matches id, title or tooltipTitle, case-insensitively", () => {
  assert.equal(itemNamed(item({ id: "org.localsend.App" }), "localsend"), true);
  assert.equal(itemNamed(item({ title: "Dropbox" }), "dropbox"), true);
  assert.equal(itemNamed(item({ tooltipTitle: "LocalSend" }), "localsend"), true);
  assert.equal(itemNamed(item({ title: "Something else" }), "localsend"), false);
});

test("itemNamed survives missing or null items", () => {
  assert.equal(itemNamed(null, "localsend"), false);
  assert.equal(itemNamed(undefined, "localsend"), false);
  // An item with no fields at all: every text() collapses to "".
  assert.equal(itemNamed({}, "localsend"), false);
});

test("entryId reads strings and object ids, rejects empties", () => {
  assert.equal(entryId("omarchy.dropbox"), "omarchy.dropbox");
  assert.equal(entryId({ id: "omarchy.dropbox" }), "omarchy.dropbox");
  // Numeric ids become strings; empty, null and absent ids are "" (never match).
  assert.equal(entryId({ id: 42 }), "42");
  assert.equal(entryId({ id: "" }), "");
  assert.equal(entryId({ id: null }), "");
  assert.equal(entryId({}), "");
  assert.equal(entryId(null), "");
});

test("layoutHasWidget scans left, center and right sections", () => {
  const layout = {
    left: ["omarchy.menu", { id: "omarchy.dropbox" }],
    center: { notAnArray: true },
    right: [{ id: "omarchy.tray" }],
  };
  assert.equal(layoutHasWidget(layout, "omarchy.menu"), true);
  assert.equal(layoutHasWidget(layout, "omarchy.dropbox"), true);
  assert.equal(layoutHasWidget(layout, "omarchy.tray"), true);
  assert.equal(layoutHasWidget(layout, "omarchy.absent"), false);
  // A missing or malformed layout is "no widget", never a crash.
  assert.equal(layoutHasWidget(null, "omarchy.dropbox"), false);
  assert.equal(layoutHasWidget({}, "omarchy.dropbox"), false);
});

test("ownedByOmarchy always hides LocalSend, whatever the layout", () => {
  assert.equal(ownedByOmarchy(item({ id: "org.localsend.App-9f2" }), null), true);
  assert.equal(ownedByOmarchy(item({ title: "LocalSend" }), {}), true);
});

test("ownedByOmarchy hides Dropbox only when the bar already has its widget", () => {
  const dropbox = item({ title: "Dropbox" });
  const withWidget = { left: [{ id: "omarchy.dropbox" }] };
  const withoutWidget = { left: [{ id: "omarchy.menu" }] };
  assert.equal(ownedByOmarchy(dropbox, withWidget), true);
  assert.equal(ownedByOmarchy(dropbox, withoutWidget), false);
  assert.equal(ownedByOmarchy(dropbox, null), false);
});

test("ownedByOmarchy leaves unrelated items visible", () => {
  const layout = { left: [{ id: "omarchy.dropbox" }] };
  assert.equal(ownedByOmarchy(item({ id: "org.steam" }), layout), false);
  assert.equal(ownedByOmarchy(item({ title: "Bluetooth" }), layout), false);
  assert.equal(ownedByOmarchy(null, layout), false);
});