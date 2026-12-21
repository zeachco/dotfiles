// Tests for voice-common/common.ts — the runtime-path rule shared by pi's
// voice.ts and say.ts, bin/micd and bin/ai-say. The rule under test:
// $XDG_RUNTIME_DIR when the session sets it, else a 0700 dir under
// $XDG_CACHE_HOME -- never bare /tmp. A divergence once made say.ts stamp
// /tmp while micd watched ~/.cache/voice, so the reply window silently
// never opened on boxes without $XDG_RUNTIME_DIR.
//
// common.ts has no pi imports, so it loads straight from the repo source;
// each case gets a fresh module instance because the runtime paths are
// computed once at import time (the query string busts the ESM cache).
//
// Run: node --test tests/voice/

import test from "node:test";
import assert from "node:assert/strict";
import {
	chmodSync,
	existsSync,
	mkdtempSync,
	readFileSync,
	statSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const COMMON = join(
	ROOT,
	"configs",
	"pi",
	".pi",
	"agent",
	"extensions",
	"voice-common",
	"common.ts",
);

const ENV_KEYS = [
	"XDG_RUNTIME_DIR",
	"XDG_CACHE_HOME",
	"XDG_CONFIG_HOME",
	"AUDIO_MODE_WAKE",
	"AUDIO_MODE_SPOKE",
];

/** Import common.ts once per env shape; `undefined` means "unset". */
async function loadCommon(env) {
	const saved = Object.fromEntries(ENV_KEYS.map((k) => [k, process.env[k]]));
	for (const k of ENV_KEYS) {
		if (env[k] === undefined) delete process.env[k];
		else process.env[k] = env[k];
	}
	try {
		return await import(`${pathToFileURL(COMMON).href}?case=${Math.random()}`);
	} finally {
		for (const k of ENV_KEYS) {
			if (saved[k] === undefined) delete process.env[k];
			else process.env[k] = saved[k];
		}
	}
}

test("runtime dir: XDG_RUNTIME_DIR wins and every file lives under it", async () => {
	const xdg = mkdtempSync(join(tmpdir(), "common-xdg-"));
	const m = await loadCommon({ XDG_RUNTIME_DIR: xdg });
	assert.equal(m.RUN_DIR, xdg);
	assert.equal(m.MICD_STATE, join(xdg, "micd.state"));
	assert.equal(m.WAKE_FILE, join(xdg, "audio-mode.wake.txt"));
	assert.equal(m.SPOKE_FILE, join(xdg, "audio-mode.spoke"));
});

test("runtime dir: without XDG_RUNTIME_DIR the fallback is a private cache dir, never /tmp", async () => {
	const cache = mkdtempSync(join(tmpdir(), "common-cache-"));
	const m = await loadCommon({ XDG_RUNTIME_DIR: undefined, XDG_CACHE_HOME: cache });
	const dir = join(cache, "voice");
	assert.equal(m.RUN_DIR, dir);
	assert.equal(statSync(dir).mode & 0o777, 0o700, "the fallback dir is private");
	assert.ok(
		m.SPOKE_FILE.startsWith(`${dir}/`),
		"the spoke file stays inside the private dir",
	);
});

test("env overrides: AUDIO_MODE_WAKE and AUDIO_MODE_SPOKE win over the defaults", async () => {
	const xdg = mkdtempSync(join(tmpdir(), "common-ovr-"));
	const m = await loadCommon({
		XDG_RUNTIME_DIR: xdg,
		AUDIO_MODE_WAKE: "/custom/wake.txt",
		AUDIO_MODE_SPOKE: "/custom/spoke",
	});
	assert.equal(m.WAKE_FILE, "/custom/wake.txt");
	assert.equal(m.SPOKE_FILE, "/custom/spoke");
});

test("listenerRunning: false with no state file, true once a listener state exists", async () => {
	const xdg = mkdtempSync(join(tmpdir(), "common-listen-"));
	const m = await loadCommon({ XDG_RUNTIME_DIR: xdg });
	assert.equal(m.listenerRunning(), false);
	// The old bin/audio-mode state file still counts (an older box keeps working).
	writeFileSync(join(xdg, "audio-mode.state"), "1\n");
	assert.equal(m.listenerRunning(), true);
	writeFileSync(m.MICD_STATE, "1\n");
	assert.equal(m.listenerRunning(), true);
});

test("muteMic: pactl is called only while a listener runs", async () => {
	const xdg = mkdtempSync(join(tmpdir(), "common-mute-"));
	const bin = mkdtempSync(join(tmpdir(), "common-bin-"));
	const log = join(xdg, "pactl.log");
	// A fake pactl: records every call and answers get-source-mute with
	// "Mute: no" (the user had not muted it).
	writeFileSync(
		join(bin, "pactl"),
		`#!/bin/sh\nprintf '%s\\n' "$*" >> "${log}"\n[ "$1" = "get-source-mute" ] && echo "Mute: no"\nexit 0\n`,
	);
	chmodSync(join(bin, "pactl"), 0o755);
	const savedPath = process.env.PATH;
	process.env.PATH = `${bin}:${savedPath}`;
	try {
		const m = await loadCommon({ XDG_RUNTIME_DIR: xdg, XDG_CONFIG_HOME: xdg });
		// No listener: the gate closes before pactl is ever called.
		const undo0 = await m.muteMic();
		await undo0();
		assert.equal(existsSync(log), false, "no pactl call while the listener is off");
		// Listener running: mute, then the undo unmutes after the tail.
		writeFileSync(m.MICD_STATE, "1\n");
		const undo1 = await m.muteMic();
		await undo1();
		const calls = readFileSync(log, "utf8");
		assert.match(calls, /set-source-mute @DEFAULT_SOURCE@ 1/);
		assert.match(calls, /set-source-mute @DEFAULT_SOURCE@ 0/);
	} finally {
		process.env.PATH = savedPath;
	}
});