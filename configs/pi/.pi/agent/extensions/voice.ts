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
 * Lines that arrive close together are one utterance: the message goes out after
 * QUIET_MS without a new line. While the agent works, the message is queued as a
 * follow-up and starts the next turn.
 *
 * Knob: AUDIO_MODE_WAKE (wake file path, same default as bin/micd).
 */

import { closeSync, openSync, readSync, statSync } from "node:fs";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const WAKE_FILE = process.env.AUDIO_MODE_WAKE || "/tmp/audio-mode.wake.txt";
const POLL_MS = 300;
/** Quiet time that ends one utterance. Whisper already splits at ~0.7 s pauses. */
const QUIET_MS = 1200;
const STATUS_KEY = "voice";
const GUIDELINE =
	"Voice mode is on. A user message that starts with [voice] is speech from the microphone. " +
	"Speech-to-text makes mistakes: guess the meaning from context. " +
	"Answer it out loud with the say tool, in one or two short plain sentences. " +
	"Write on screen only what does not work spoken (code, paths, lists), and keep it short.";

/** `[03:26:51 #3] text` -> { id: "3", text: "text" }. Unprefixed lines keep all text. */
function parseLine(line: string): { id: string | null; text: string } {
	const m = /^\[[^\]#]*?(?:#(\d+))?\]\s*(.*)$/.exec(line);
	return m ? { id: m[1] ?? null, text: m[2] } : { id: null, text: line };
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

	function start(c: Ctx) {
		ctx = c;
		if (on) return;
		on = true;
		offset = fileSize(); // only what you say from now on
		partial = "";
		pending = [];
		timer = setInterval(tick, POLL_MS);
		mark(c);
	}

	function stop(c?: Ctx) {
		on = false;
		if (timer) clearInterval(timer);
		timer = null;
		pending = [];
		if (c) mark(c);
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

	pi.on("before_agent_start", async (event, c) => {
		ctx = c;
		if (!on) return;
		const opts = event.systemPromptOptions;
		(opts.promptGuidelines ??= []).push(GUIDELINE);
	});

	pi.on("session_shutdown", async () => stop());
}
