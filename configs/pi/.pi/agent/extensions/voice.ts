/**
 * voice — your speech wakes the agent, so a voice session needs no typing.
 *
 * bin/micd transcribes the microphone and copies only the lines addressed to the
 * agent (a wake phrase like "hey jarvis", plus a short follow-on and reply window) to the
 * wake file. This extension watches that file and sends each new utterance to the agent
 * as a user message. The agent answers with the say tool (which runs bin/ai-say), which
 * mutes the microphone while it speaks (say.ts), so its own voice does not come back as
 * a new message.
 *
 *   /voice on      start following the wake file (new lines only)
 *   /voice off     stop
 *   /voice         show the state
 *
 * Off by default, and per pane: every pi pane and every subagent loads this extension,
 * and only the pane where you typed /voice on may answer.
 *
 * Trigger word: while OFF, a light watcher still reads the wake file and watches for
 * "kokoro" in an utterance. Saying "kokoro ..." turns voice ON in this pane without
 * typing anything, and the utterance itself becomes the first message. The usual lock
 * decides: when another live pane already owns the microphone, the watcher stays quiet.
 *
 * Lines that arrive close together are one utterance: the message goes out after
 * QUIET_MS without a new line. While the agent works, the message is queued as a
 * follow-up and starts the next turn.
 *
 * Knob: AUDIO_MODE_WAKE (wake file path, same default as bin/micd).
 */

import {
	closeSync,
	openSync,
	readFileSync,
	readSync,
	statSync,
	unlinkSync,
	writeFileSync,
} from "node:fs";
import { execFile } from "node:child_process";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const WAKE_FILE =
	process.env.AUDIO_MODE_WAKE ||
	`${process.env.XDG_RUNTIME_DIR || "/tmp"}/audio-mode.wake.txt`;
const POLL_MS = 300;
/** Quiet time that ends one utterance. Whisper already splits at ~0.7 s pauses. */
const QUIET_MS = 1200;
const STATUS_KEY = "voice";

// ---- fast acknowledgement -------------------------------------------------
//
// The main model takes seconds to minutes. While it works, a small loaded model
// on the local router writes ONE sentence acknowledging the request, and this
// extension speaks it right away through bin/ai-say, so the speaker is never
// left in silence. The real answer follows later and refines it.
//
//   VOICE_ACK=0        turn the acknowledgement off entirely
//   VOICE_ACK_MODELS   comma-separated id substrings, in priority order
//                      (default "ministral": use it when it is loaded)
//   LOS_URL            router base (default http://127.0.0.1:7070)
//
// Nothing is cold-loaded for an ack: a model that is not resident is skipped.
// The microphone is muted around the playback, like the say tool does, so the
// acknowledgement cannot come back through the transcript as a new message.
const ACK_ROUTER = process.env.LOS_URL || "http://127.0.0.1:7070";
const AI_SAY = `${process.env.HOME ?? "~"}/dotfiles/bin/ai-say`;
const RUN_DIR = process.env.XDG_RUNTIME_DIR || "/tmp";
const MICD_STATE = `${RUN_DIR}/micd.state`;
const SPOKE_FILE = process.env.AUDIO_MODE_SPOKE || `${RUN_DIR}/audio-mode.spoke`;
const ACK_PROMPT =
	"User speaks through voice input, can you reply with just a short acknowledgement of reception " +
	"and that you will think, do and process it (another model also receives that and is calling " +
	"tools but is much slower). You cannot make any assumption: just say you will look into it when " +
	"the answer is uncertain, and answer something natural to hint that some work is being done. " +
	"Reply with only one sentence; your answer will directly be transferred to a text to voice.";

/** One ack in flight at a time: a second utterance during playback is skipped. */
let ackBusy = false;

async function ackModel(): Promise<string | null> {
	const hints = (process.env.VOICE_ACK_MODELS || "ministral")
		.split(",")
		.map((s) => s.trim().toLowerCase())
		.filter(Boolean);
	try {
		const res = await fetch(`${ACK_ROUTER}/v1/models`, { signal: AbortSignal.timeout(2000) });
		if (!res.ok) return null;
		const body = (await res.json()) as { data?: { id?: string; status?: { value?: string } }[] };
		const loaded = (body.data ?? [])
			.filter((m) => m.status?.value === "loaded" && m.id)
			.map((m) => m.id as string);
		for (const hint of hints) {
			const hit = loaded.find((id) => id.toLowerCase().includes(hint));
			if (hit) return hit;
		}
	} catch {
		return null;
	}
	return null;
}

async function ackSentence(model: string, utterance: string): Promise<string | null> {
	try {
		const res = await fetch(`${ACK_ROUTER}/v1/chat/completions`, {
			method: "POST",
			headers: { "Content-Type": "application/json" },
			body: JSON.stringify({
				model,
				max_tokens: 80,
				temperature: 0.7,
				messages: [
					{ role: "system", content: ACK_PROMPT },
					{ role: "user", content: `<user_mic>${utterance}</user_mic>` },
				],
			}),
			signal: AbortSignal.timeout(9000),
		});
		if (!res.ok) return null;
		const body = (await res.json()) as { choices?: { message?: { content?: string } }[] };
		const text = (body.choices?.[0]?.message?.content ?? "").trim().replace(/\s+/g, " ");
		return text ? text.slice(0, 220) : null;
	} catch {
		return null;
	}
}

function pactl(args: string[]): Promise<string | null> {
	return new Promise((resolve) => {
		execFile("pactl", args, { timeout: 3000 }, (error, stdout) =>
			resolve(error ? null : stdout.trim()),
		);
	});
}

/** Mute the mic for the playback; returns the undo (a no-op when we did not mute). */
async function muteForAck(): Promise<() => Promise<void>> {
	const noop = async () => {};
	if (!existsCheck(MICD_STATE)) return noop;
	const before = await pactl(["get-source-mute", "@DEFAULT_SOURCE@"]);
	// "Mute: yes" means the user muted it: leave that alone.
	if (before === null || /yes/i.test(before)) return noop;
	if ((await pactl(["set-source-mute", "@DEFAULT_SOURCE@", "1"])) === null) return noop;
	return async () => {
		await new Promise((r) => setTimeout(r, 400));
		await pactl(["set-source-mute", "@DEFAULT_SOURCE@", "0"]);
	};
}

function existsCheck(path: string): boolean {
	try {
		statSync(path);
		return true;
	} catch {
		return false;
	}
}

/** Speak one ack sentence, mic muted, then open the reply window for the user. */
async function speakAck(sentence: string): Promise<void> {
	const unmute = await muteForAck();
	try {
		await new Promise<void>((resolve) => {
			execFile(
				AI_SAY,
				[sentence],
				{ timeout: 60_000, env: { ...process.env, KOKORO_ALLOW_LOAD: "1" } },
				() => resolve(),
			);
		});
	} finally {
		await unmute();
		if (existsCheck(MICD_STATE)) {
			try {
				writeFileSync(SPOKE_FILE, `${Math.floor(Date.now() / 1000)}\n`);
			} catch {
				// No reply window this time; the wake words still work.
			}
		}
	}
}

/** Fire-and-forget: pick a loaded fast model, write one sentence, speak it. */
function acknowledge(utterance: string): void {
	if ((process.env.VOICE_ACK ?? "1") === "0" || ackBusy) return;
	ackBusy = true;
	void (async () => {
		try {
			const model = await ackModel();
			if (!model) return;
			const sentence = await ackSentence(model, utterance);
			if (sentence) await speakAck(sentence);
		} catch {
			// An ack is a courtesy: any failure stays silent.
		} finally {
			ackBusy = false;
		}
	})();
}
const GUIDELINE =
	"Voice mode is on. A user message that starts with [voice] is speech from the microphone. " +
	"Speech-to-text makes mistakes: guess the meaning from context. " +
	"A short acknowledgement may already have been spoken while you were starting work; continue " +
	"naturally from it instead of repeating it (for example \"So about your question...\"). " +
	"EVERY answer MUST be spoken out loud with the say tool, which runs bin/ai-say: never leave a " +
	"voice answer as silent plain text. One or two short plain sentences, spoken. " +
	"If a new message arrives while you are still finishing the task behind the previous one, " +
	"say that you are finishing the first task first, then take up the new request. " + +
	"Write on screen only what does not work spoken (code, paths, lists), and keep it short.";

/** `[03:26:51 #3] text` -> { id: "3", text: "text" }. Unprefixed lines keep all text. */
function parseLine(line: string): { id: string | null; text: string } {
	const m = /^\[[^\]#]*?(?:#(\d+))?\]\s*(.*)$/.exec(line);
	return m ? { id: m[1] ?? null, text: m[2] } : { id: null, text: line };
}

// ---- single owner ----------------------------------------------------------
//
// Several pi panes can load this extension, and only ONE may answer the wake
// file: two owners would send the same utterance twice and speak over each
// other. `/voice on` therefore claims $XDG_RUNTIME_DIR/pi-voice.lock first.
// The lock names the holder (pid + kernel start time, so a reused pid does
// not look like a live owner) and is refreshed every HEARTBEAT_MS while on;
// a lock whose holder died or stopped refreshing is stale and gets reclaimed.
// `/voice off` and session shutdown release it.
const LOCK_FILE = process.env.VOICE_LOCK || `${RUN_DIR}/pi-voice.lock`;
const HEARTBEAT_MS = 5000;
const LOCK_TTL_MS = 15000;

/** The trigger word: an utterance containing it turns voice on with no typing (see
 *  watchTick). Word-boundary checked, case-insensitive. */
const TRIGGER = /\bkokoro\b/i;

/** Kernel start time of a pid (stat field 22), or null when it is gone. */
function procStart(pid: number): string | null {
	try {
		const rest = readFileSync(`/proc/${pid}/stat`, "utf8").split(") ")[1].split(" ");
		return rest[19] ?? null;
	} catch {
		return null;
	}
}

function selfStamp(): string {
	return `${process.pid} ${procStart(process.pid) ?? "?"}`;
}

/** The pid holding the lock now, or null when free or stale. */
function lockHolder(): string | null {
	let age = Infinity;
	let raw = "";
	try {
		age = Date.now() - statSync(LOCK_FILE).mtimeMs;
		raw = readFileSync(LOCK_FILE, "utf8");
	} catch {
		return null;
	}
	if (age > LOCK_TTL_MS) return null;
	const [pidS, start] = raw.trim().split(/\s+/);
	const pid = Number(pidS);
	if (!Number.isFinite(pid) || pid <= 0 || !start) return null;
	// Same pid but a different start time = the recorded process is gone.
	if (procStart(pid) !== start) return null;
	return pidS;
}

/** Claim the lock. False when another live session holds it. */
function acquireLock(): boolean {
	for (let attempt = 0; attempt < 2; attempt++) {
		try {
			closeSync(openSync(LOCK_FILE, "wx"));
			writeFileSync(LOCK_FILE, `${selfStamp()}\n`);
			return true;
		} catch (err) {
			if ((err as NodeJS.ErrnoException).code !== "EEXIST") throw err;
			const holder = lockHolder();
			if (holder === String(process.pid)) return true; // ours from an earlier on
			if (holder !== null) return false; // someone else owns it
			try {
				unlinkSync(LOCK_FILE); // stale: reclaim
			} catch {
				return false;
			}
		}
	}
	return false;
}

function releaseLock(): void {
	try {
		if (readFileSync(LOCK_FILE, "utf8").startsWith(`${process.pid} `)) unlinkSync(LOCK_FILE);
	} catch {
		// Already gone, or never ours: nothing to release.
	}
}

type Ctx = {
	isIdle(): boolean;
	ui: {
		setStatus(key: string, value: string | undefined): void;
		notify(msg: string, level: "info" | "warning" | "error"): void;
		theme: { fg(color: string, text: string): string };
	};
};

export default function (pi: ExtensionAPI) {
	let on = false;
	let offset = 0;
	let partial = "";
	let pending: { id: string | null; text: string }[] = [];
	let lastLineAt = 0;
	let timer: ReturnType<typeof setInterval> | null = null;
	let beat: ReturnType<typeof setInterval> | null = null;
	let watch: ReturnType<typeof setInterval> | null = null;
	let ctx: Ctx | null = null;

	function fileSize(): number {
		try {
			return statSync(WAKE_FILE).size;
		} catch {
			return 0;
		}
	}

	function readNew(): string {
		const size = fileSize();
		// audio-mode truncates the file when it restarts: start again from the top.
		if (size < offset) {
			offset = 0;
			partial = "";
		}
		if (size === offset) return "";
		const fd = openSync(WAKE_FILE, "r");
		try {
			const buf = Buffer.alloc(size - offset);
			readSync(fd, buf, 0, buf.length, offset);
			offset = size;
			return buf.toString("utf8");
		} finally {
			closeSync(fd);
		}
	}

	function flush() {
		if (!pending.length || !ctx) return;
		const ids = pending.map((p) => p.id).filter(Boolean).map((id) => `#${id}`);
		const text = pending.map((p) => p.text).join(" ");
		pending = [];
		const message = `[voice${ids.length ? " " + ids.join(" ") : ""}] ${text}`;
		if (ctx.isIdle()) pi.sendUserMessage(message);
		else pi.sendUserMessage(message, { deliverAs: "followUp" });
		// Speak a short acknowledgement now; the real answer follows later.
		acknowledge(text);
	}

	function tick() {
		let chunk = "";
		try {
			chunk = readNew();
		} catch {
			return; // file vanished between stat and open: try again next tick
		}
		if (chunk) {
			const lines = (partial + chunk).split("\n");
			partial = lines.pop() ?? ""; // a line without its newline yet
			for (const line of lines) {
				const p = parseLine(line.trim());
				if (!p.text || p.text === "(erased)") continue;
				pending.push(p);
				lastLineAt = Date.now();
			}
		}
		if (pending.length && Date.now() - lastLineAt >= QUIET_MS) flush();
	}

	function mark(c: Ctx) {
		c.ui.setStatus(STATUS_KEY, on ? c.ui.theme.fg("accent", "voice:on") : undefined);
	}

	function start(c: Ctx, opts?: { silent?: boolean; preserveOffset?: boolean }) {
		ctx = c;
		if (on) return;
		if (!acquireLock()) {
			// The trigger path stays quiet: a pane that already owns the microphone
			// answers the utterance, and a warning in every idle pane is noise.
			if (!opts?.silent) {
				const holder = lockHolder() ?? "another session";
				c.ui.notify(
					`voice is already on in pi session ${holder}: only one session may answer ` +
						`the microphone. Run /voice off there first, or wait for it to die ` +
						`(the lock reclaims itself after ${LOCK_TTL_MS / 1000} s of silence).`,
					"warning",
				);
			}
			return;
		}
		on = true;
		// A manual /voice on skips past everything already said; the trigger path
		// keeps the offset so the triggering utterance itself is delivered.
		if (!opts?.preserveOffset) offset = fileSize();
		partial = "";
		pending = [];
		timer ??= setInterval(tick, POLL_MS);
		beat ??= setInterval(() => {
			try {
				writeFileSync(LOCK_FILE, `${selfStamp()}\n`);
			} catch {
				// Lock vanished mid-flight: the next tick() or stop() deals with it.
			}
		}, HEARTBEAT_MS);
		mark(c);
	}

	/** The OFF-state watcher: read new wake-file bytes, but only act on the trigger
	 *  word. One stat per tick in the common case; the read path is tick()'s. */
	function watchTick() {
		if (on || !ctx) return;
		let chunk = "";
		try {
			chunk = readNew();
		} catch {
			return; // file vanished between stat and open: try again next tick
		}
		if (!chunk) return;
		const lines = (partial + chunk).split("\n");
		partial = lines.pop() ?? ""; // a line without its newline yet
		const seen = lines.map((l) => l.trim()).filter((t) => t && t !== "(erased)");
		const hit = seen.findIndex((t) => TRIGGER.test(t));
		if (hit < 0) return;
		// "kokoro ...": turn on and make this line (and anything right behind it in
		// the same read) the first message; the normal QUIET_MS window coalesces
		// further lines.
		const c = ctx;
		start(c, { silent: true, preserveOffset: true });
		if (!on) return; // another pane owns it: stay off, say nothing
		pending = seen.slice(hit).map(parseLine);
		lastLineAt = Date.now();
	}

	function stop(c?: Ctx) {
		on = false;
		if (timer) clearInterval(timer);
		timer = null;
		if (beat) clearInterval(beat);
		beat = null;
		releaseLock();
		pending = [];
		if (c) mark(c);
	}

	// The watcher lives for the whole session, on or off: it is what lets "kokoro"
	// switch a pane to voice mode with no typing. Started once, idempotent.
	function startWatching() {
		watch ??= setInterval(watchTick, POLL_MS);
	}

	pi.registerCommand("voice", {
		description: "Voice mode: /voice on | off — speech from bin/audio-mode wakes the agent",
		handler: async (args, c) => {
			const arg = args.trim().toLowerCase();
			if (arg === "on") {
				start(c);
				c.ui.notify(
					`voice on: following ${WAKE_FILE}. Start lines with a wake phrase ("hey jarvis", "hey bob", ...). ` +
						"Is micd running? (micd -- check: micd status)",
					"info",
				);
			} else if (arg === "off") {
				stop(c);
				c.ui.notify("voice off", "info");
			} else {
				c.ui.notify(`voice is ${on ? "on" : "off"} (${WAKE_FILE}). Usage: /voice on | off`, "info");
			}
		},
	});

	pi.on("session_start", async (_event, c) => {
		ctx = c;
		startWatching();
	});

	pi.on("before_agent_start", async (event, c) => {
		ctx = c;
		if (!on) return;
		const opts = event.systemPromptOptions;
		(opts.promptGuidelines ??= []).push(GUIDELINE);
	});

	pi.on("session_shutdown", async () => {
		stop();
		if (watch) clearInterval(watch);
		watch = null;
	});
}
