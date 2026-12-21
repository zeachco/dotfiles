// Tests for the voice loop: the wake filter in bin/audio-mode (--check-wake) and
// configs/pi/.pi/agent/extensions/voice.ts (wake file -> user messages).
//
// The extension only has `import type` from pi, so a .mts copy imports cleanly under
// node 26 type stripping. It runs against a fake pi that records sendUserMessage.
// No microphone, no sound card, no pi needed.
//
// Run: node --test tests/voice/

import test from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import {
	appendFileSync,
	copyFileSync,
	mkdtempSync,
	readFileSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const AUDIO_MODE = join(ROOT, "bin", "audio-mode");
const EXT_SRC = join(ROOT, "configs", "pi", ".pi", "agent", "extensions", "voice.ts");

const NOW = 1_800_000_000; // pinned clock for the filter (AUDIO_MODE_NOW)
const NO_SPOKE = join(tmpdir(), "voice-test-no-spoke-file");
// The extension now fires a fast-model acknowledgement on every flushed
// utterance. Tests must never reach the router or the sound card: off here.
process.env.VOICE_ACK = "0";
// Single-owner lock: give every test run its own lock file so a human pane
// holding the real one cannot reject them.
process.env.VOICE_LOCK = join(mkdtempSync(join(tmpdir(), "voice-lock-")), "pi-voice.lock");

/** `[HH:MM:SS #id] text`, stamped `offset` seconds from NOW in local time. */
function line(offset, id, text) {
	const hms = new Date((NOW + offset) * 1000).toTimeString().slice(0, 8);
	return `[${hms} #${id}] ${text}`;
}

function checkWake(lines, env = {}) {
	const out = execFileSync("bash", [AUDIO_MODE, "--check-wake"], {
		input: lines.join("\n") + "\n",
		env: { ...process.env, AUDIO_MODE_NOW: String(NOW), AUDIO_MODE_SPOKE: NO_SPOKE, ...env },
	}).toString();
	return out.split("\n").filter(Boolean);
}

/** Speech ended `offset` seconds from NOW: a speech-end file for the reply window. */
function spokeAt(offset) {
	const f = join(mkdtempSync(join(tmpdir(), "voice-spoke-")), "spoke");
	writeFileSync(f, `${NOW + offset}\n`);
	return f;
}

test("wake filter: only lines that start with a wake word pass", () => {
	const passed = checkWake(
		[
			"[03:00:01 #1] Hey Jarvis, can you tell me the time?",
			"[03:00:02 #2] Bob can you tell me the time",
			"[03:00:03 #3] hey what's the time",
			"[03:00:04 #4] Hello? Are you there?",
			"[03:00:05 #5] Jarvis! open the log",
			"[03:00:06 #6] Heyday was great",
			"[03:00:07 #7] They said hey to me",
			"[03:00:08 #8] JARVIS what time",
			"[03:00:09 #9] (erased)",
		],
		{ AUDIO_MODE_FOLLOW_S: "0" },
	);
	assert.deepEqual(
		passed.map((l) => l.match(/#(\d+)\]/)[1]),
		["1", "3", "4", "5", "8"],
	);
});

test("wake filter: a follow-on line passes inside the window, noise does not", () => {
	const passed = checkWake([
		line(-6, 1, "Bob, what time is it"),
		line(-5, 2, "Jarvis."),
		line(-2, 3, "what time is it right now"),
		line(-1, 4, "you"),
	]);
	assert.deepEqual(passed.map((l) => l.split("] ")[1]), ["Jarvis.", "what time is it right now"]);
	// A line that starts more than 4 s after the last passing line was seen needs a wake word.
	assert.deepEqual(checkWake([line(-1, 1, "Jarvis, hello"), line(6, 2, "and then this")]).length, 1);
});

test("reply window: an answer right after the agent spoke needs no wake word", () => {
	const answer = "yes please do that";
	// Started 3 s after the speech ended: passes.
	assert.equal(checkWake([line(-3, 1, answer)], { AUDIO_MODE_SPOKE: spokeAt(-6) }).length, 1);
	// A long answer: started 2 s after the end, written 15 s later. The start counts.
	assert.equal(checkWake([line(-13, 1, answer)], { AUDIO_MODE_SPOKE: spokeAt(-15) }).length, 1);
	// Started 8 s after the end: silence closed the window.
	assert.equal(checkWake([line(-4, 1, answer)], { AUDIO_MODE_SPOKE: spokeAt(-12) }).length, 0);
	// Started before the speech ended (echo of the agent's own voice): rejected.
	assert.equal(checkWake([line(-5, 1, answer)], { AUDIO_MODE_SPOKE: spokeAt(-1) }).length, 0);
	// Noise inside the window stays out.
	assert.equal(checkWake([line(-3, 1, "you")], { AUDIO_MODE_SPOKE: spokeAt(-6) }).length, 0);
	// AUDIO_MODE_REPLY_S=0 turns the window off.
	assert.equal(
		checkWake([line(-3, 1, answer)], { AUDIO_MODE_SPOKE: spokeAt(-6), AUDIO_MODE_REPLY_S: "0" }).length,
		0,
	);
});

test("reply window: a stamp from before midnight is read as yesterday", () => {
	// 23:59:58 read at 00:00:03 is 5 s ago, not 23 h ahead.
	const midnight = new Date(2027, 0, 2, 0, 0, 3).getTime() / 1000;
	const out = execFileSync("bash", [AUDIO_MODE, "--check-wake"], {
		input: "[23:59:58 #1] yes please do that\n",
		env: {
			...process.env,
			AUDIO_MODE_NOW: String(midnight),
			AUDIO_MODE_SPOKE: (() => {
				const f = join(mkdtempSync(join(tmpdir(), "voice-spoke-")), "spoke");
				writeFileSync(f, `${midnight - 7}\n`);
				return f;
			})(),
		},
	}).toString();
	assert.equal(out.trim(), "[23:59:58 #1] yes please do that");
});

test("wake filter: custom wake words, and empty words turn it off", () => {
	const only = checkWake(["[1 #1] computer, lights", "[2 #2] hey there"], {
		AUDIO_MODE_WAKE_WORDS: "computer",
		AUDIO_MODE_FOLLOW_S: "0",
	});
	assert.deepEqual(only, ["[1 #1] computer, lights"]);
	const off = checkWake(["[1 #1] Bob, what time is it", "[2 #2] you"], { AUDIO_MODE_WAKE_WORDS: "" });
	assert.deepEqual(off, ["[1 #1] Bob, what time is it"]);
});

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

test("voice extension: wake file lines become user messages", async () => {
	const dir = mkdtempSync(join(tmpdir(), "voice-test-"));
	const wake = join(dir, "wake.txt");
	const ext = join(dir, "voice.mts");
	copyFileSync(EXT_SRC, ext);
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

		// audio-mode restart truncates the file: read from the top again.
		idle = true;
		writeFileSync(wake, "[03:01:00 #1] hey after restart\n");
		await sleep(1800);
		assert.deepEqual(sent[2], ["[voice #1] hey after restart", null]);

		const ev = { systemPromptOptions: {} };
		await on.before_agent_start(ev, ctx);
		assert.equal(ev.systemPromptOptions.promptGuidelines.length, 1);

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
	const ext2 = join(dir, "voice.mts");
	copyFileSync(EXT_SRC, ext2);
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
	const ext = join(dir, "voice.mts");
	copyFileSync(EXT_SRC, ext);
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
