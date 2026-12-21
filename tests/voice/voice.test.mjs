// Tests for configs/pi/.pi/agent/extensions/voice.ts (wake file -> user messages).
// The wake filter that feeds the wake file is bin/micd's; its tests live in
// tests/listen/test_listen.py.
//
// The extension only has `import type` from pi, so a .mts copy imports cleanly under
// node 26 type stripping. It runs against a fake pi that records sendUserMessage.
// No microphone, no sound card, no pi needed.
//
// Run: node --test tests/voice/

import test from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import {
	appendFileSync,
	copyFileSync,
	cpSync,
	mkdtempSync,
	readFileSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const EXT_DIR = join(ROOT, "configs", "pi", ".pi", "agent", "extensions");
const EXT_SRC = join(EXT_DIR, "voice.ts");

/** Copy voice.ts + the voice-common/ helpers it imports into a tmpdir and
 *  return the .mts path. The helper module must travel with the extension:
 *  voice.ts imports ./voice-common/common.ts by a relative path. */
function copyExtension(dir) {
	cpSync(join(EXT_DIR, "voice-common"), join(dir, "voice-common"), { recursive: true });
	const ext = join(dir, "voice.mts");
	copyFileSync(EXT_SRC, ext);
	return ext;
}

// The extension now fires a fast-model acknowledgement on every flushed
// utterance. Tests must never reach the router or the sound card: off here.
process.env.VOICE_ACK = "0";
// Keep the extension's runtime dir (micd state, spoke file) inside the test:
// never probe the machine's real $XDG_RUNTIME_DIR. common.ts reads it once at
// import time, so it must be set before the first import below.
process.env.XDG_RUNTIME_DIR = mkdtempSync(join(tmpdir(), "voice-xdg-"));
// Single-owner lock: give every test run its own lock file so a human pane
// holding the real one cannot reject them.
process.env.VOICE_LOCK = join(mkdtempSync(join(tmpdir(), "voice-lock-")), "pi-voice.lock");

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

test("voice extension: wake file lines become user messages", async () => {
	const dir = mkdtempSync(join(tmpdir(), "voice-test-"));
	const wake = join(dir, "wake.txt");
	const ext = copyExtension(dir);
	writeFileSync(wake, "[03:00:00 #1] hey old line before on\n");
	process.env.AUDIO_MODE_WAKE = wake;
	const { default: voice } = await import(pathToFileURL(ext).href);

	const cmds = {};
	const on = {};
	const sent = [];
	let idle = true;
	voice({
		registerCommand: (n, d) => (cmds[n] = d),
		on: (e, h) => (on[e] = h),
		sendUserMessage: (m, o) => sent.push([m, o?.deliverAs ?? null]),
	});
	const ctx = { isIdle: () => idle, ui: { setStatus() {}, notify() {}, theme: { fg: (_c, t) => t } } };

	try {
		// Off by default: nothing is read before /voice on.
		const off = { systemPromptOptions: {} };
		await on.before_agent_start(off, ctx);
		assert.equal(off.systemPromptOptions.promptGuidelines, undefined);

		await cmds.voice.handler("on", ctx);
		await sleep(500);
		assert.equal(sent.length, 0, "lines from before /voice on are skipped");

		// Two lines close together are one message; erased lines are dropped.
		appendFileSync(wake, "[03:00:01 #2] Hey Jarvis.\n");
		await sleep(500);
		appendFileSync(wake, "[03:00:02 #3] what time is it\n[03:00:03 #4] (erased)\n");
		await sleep(700);
		assert.equal(sent.length, 0, "waits for the quiet time");
		await sleep(1100);
		assert.deepEqual(sent, [["[voice #2 #3] Hey Jarvis. what time is it", null]]);

		// Agent busy: queued as a follow-up.
		idle = false;
		appendFileSync(wake, "[03:00:09 #5] hello again\n");
		await sleep(1800);
		assert.deepEqual(sent[1], ["[voice #5] hello again", "followUp"]);

		// The listener truncates the file when it restarts: read from the top again.
		idle = true;
		writeFileSync(wake, "[03:01:00 #1] hey after restart\n");
		await sleep(1800);
		assert.deepEqual(sent[2], ["[voice #1] hey after restart", null]);

		const ev = { systemPromptOptions: {} };
		await on.before_agent_start(ev, ctx);
		assert.equal(ev.systemPromptOptions.promptGuidelines.length, 1);
		// The guideline must arrive whole: a `+ +` typo once turned its last
		// sentence into a literal NaN (unary plus on a string).
		assert.match(ev.systemPromptOptions.promptGuidelines[0], /Write on screen only/);
		assert.doesNotMatch(ev.systemPromptOptions.promptGuidelines[0], /NaN/);

		await cmds.voice.handler("off", ctx);
		appendFileSync(wake, "[03:01:05 #2] hey ignored\n");
		await sleep(1800);
		assert.equal(sent.length, 3, "off ignores new lines");
	} finally {
		await on.session_shutdown?.();
	}
});

test("voice extension: only one session owns the microphone", async () => {
	// A live foreign holder (a real process, recorded with its kernel start
	// time) blocks /voice on; once it dies the lock is reclaimed.
	const dir = mkdtempSync(join(tmpdir(), "voice-owner-"));
	const lock = join(dir, "pi-voice.lock");
	const wake = join(dir, "wake.txt");
	writeFileSync(wake, "");
	const child = spawn("sleep", ["30"], { stdio: "ignore" });
	const rest = readFileSync(`/proc/${child.pid}/stat`, "utf8").split(") ")[1].split(" ");
	writeFileSync(lock, `${child.pid} ${rest[19]}\n`);

	process.env.VOICE_LOCK = lock;
	process.env.AUDIO_MODE_WAKE = wake;
	const ext2 = copyExtension(dir);
	const { default: voice } = await import(pathToFileURL(ext2).href);

	const cmds = {};
	const on = {};
	const notes = [];
	const sent = [];
	voice({
		registerCommand: (n, d) => (cmds[n] = d),
		on: (e, h) => (on[e] = h),
		sendUserMessage: (m) => sent.push(m),
	});
	const ctx = {
		isIdle: () => true,
		ui: { setStatus() {}, notify: (m) => notes.push(m), theme: { fg: (_c, t) => t } },
	};
	try {
		await cmds.voice.handler("on", ctx);
		assert.match(notes.join("\n"), /already on in pi session/i, "refused while owned");
		appendFileSync(wake, "[03:00:00 #1] hey jarvis hello\n");
		await sleep(1800);
		assert.equal(sent.length, 0, "the refused session hears nothing");

		child.kill("SIGKILL");
		await sleep(50);
		const notes2 = [];
		ctx.ui.notify = (m) => notes2.push(m);
		await cmds.voice.handler("on", ctx);
		assert.doesNotMatch(
			notes2.join("\n"),
			/already on in pi session/i,
			"reclaimed once the holder died",
		);
		appendFileSync(wake, "[03:00:10 #2] hey jarvis again\n");
		await sleep(1800);
		assert.deepEqual(sent, ["[voice #2] hey jarvis again"]);
	} finally {
		child.kill("SIGKILL");
		await on.session_shutdown?.();
	}
});

test("voice extension: saying kokoro turns voice on with no typing", async () => {
	const dir = mkdtempSync(join(tmpdir(), "voice-test-"));
	const wake = join(dir, "wake.txt");
	const ext = copyExtension(dir);
	writeFileSync(wake, "");
	process.env.AUDIO_MODE_WAKE = wake;
	const { default: voice } = await import(pathToFileURL(ext).href + "?trigger");

	const cmds = {};
	const on = {};
	const sent = [];
	let idle = true;
	voice({
		registerCommand: (n, d) => (cmds[n] = d),
		on: (e, h) => (on[e] = h),
		sendUserMessage: (m, o) => sent.push([m, o?.deliverAs ?? null]),
	});
	const ctx = { isIdle: () => idle, ui: { setStatus() {}, notify() {}, theme: { fg: (_c, t) => t } } };

	try {
		await on.session_start({}, ctx);

		// Off and silent while the word is absent.
		appendFileSync(wake, "[04:00:00 #1] just kitchen noise\n");
		await sleep(1800);
		assert.equal(sent.length, 0, "no trigger word, nothing happens");

		// The trigger line turns voice on and becomes the first message itself.
		appendFileSync(wake, "[04:00:05 #2] kokoro what time is it\n");
		await sleep(1800);
		assert.deepEqual(sent, [["[voice #2] kokoro what time is it", null]]);

		// Voice stays on: the next utterance needs no /voice on.
		appendFileSync(wake, "[04:00:09 #3] and remind me later\n");
		await sleep(1800);
		assert.deepEqual(sent[1], ["[voice #3] and remind me later", null]);

		// And /voice off still stops answering: without the word, nothing happens.
		await cmds.voice.handler("off", ctx);
		appendFileSync(wake, "[04:00:13 #4] kitchen noise again\n");
		await sleep(1800);
		assert.equal(sent.length, 2, "off stops answering plain speech");

		// The trigger survives /voice off by design: saying it again turns on.
		appendFileSync(wake, "[04:00:17 #5] kokoro one more time\n");
		await sleep(1800);
		assert.deepEqual(sent[2], ["[voice #5] kokoro one more time", null]);
	} finally {
		await on.session_shutdown?.();
	}
});