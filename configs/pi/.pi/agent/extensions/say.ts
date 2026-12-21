/**
 * say — text-to-speech tool: Kokoro when it is loaded, the system TTS otherwise.
 *
 * Lets the model speak a short, natural English summary of what it just did, through
 * ~/dotfiles/bin/ai-say (fully local).
 *
 * The gate: Kokoro-82M is ~1 GiB of RAM and a few seconds of every core to load, on a box
 * whose one budget is RAM shared with the llama.cpp router. A summary is not worth that,
 * so nothing in this path ever loads the model:
 *
 *   - bin/ai-say runs with KOKORO_ALLOW_LOAD=1: it speaks with the resident Kokoro
 *     model when the daemon (bin/kokoro-serve, kokoro-tts.service) reports it loaded,
 *     and LOADS it when it is not, so a reply is always Kokoro. The system-TTS fallback
 *     (macOS `say`, Linux `espeak-ng`) only remains for a box whose Kokoro runtime is
 *     missing entirely.
 *   - the tool is always in the active set; the footer says which voice is armed.
 *
 * State is re-probed on session_start and before every run (the socket answers in ~1 ms),
 * so the footer follows `los tts load` / `los drain` without a /reload.
 *
 * Echo guard: while bin/micd listens, the microphone hears this voice and whisper
 * writes it back into the transcript. So the tool mutes the default microphone for the
 * playback (plus a short tail for speaker latency), then restores it. A microphone the
 * user had already muted stays muted. No listener running, or no pactl (macOS): no
 * muting. The mute is a setting: ~/.config/audio-mode/mute-while-speaking ("on" /
 * "off"; no file = on).
 *
 * Reply window: when the speech ends (mic back on), the tool writes the time to
 * $XDG_RUNTIME_DIR/audio-mode.spoke. bin/micd lets speech that starts within 5 s
 * of it through without a wake word: if you answer at once, you answer the agent.
 */

import { execFile } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { createConnection } from "node:net";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

const SAY_BIN = `${process.env.HOME ?? "~"}/dotfiles/bin/ai-say`;
const MAX_CHARS = 600;
const TOOL = "say";
/**
 * Mirror of the canonical socket path rule (bin/kokoro-serve _socket_path):
 * KOKORO_SOCKET wins; else $XDG_RUNTIME_DIR/kokoro-tts.sock; else
 * /tmp/kokoro-tts-<uid>.sock -- the uid suffix keeps the /tmp fallback from
 * colliding with another user's daemon in world-writable /tmp.
 */
function kokoroSocket(): string {
	if (process.env.KOKORO_SOCKET) return process.env.KOKORO_SOCKET;
	const xdg = process.env.XDG_RUNTIME_DIR;
	if (xdg) return `${xdg}/kokoro-tts.sock`;
	return `/tmp/kokoro-tts-${process.getuid()}.sock`;
}
const SOCKET = kokoroSocket();
/** Status probe timeout: a socket that does not answer is treated as no daemon. */
const PROBE_MS = 1000;
/** Two probes in the same breath (session_start then the first run) are one probe. */
const CACHE_MS = 5000;

type TtsState = "loaded" | "unloaded" | "none";

/** Ask the resident daemon whether its model is resident. Never blocks for long. */
function kokoroState(): Promise<TtsState> {
	return new Promise((resolve) => {
		let sock: ReturnType<typeof createConnection>;
		try {
			sock = createConnection({ path: SOCKET });
		} catch {
			resolve("none");
			return;
		}
		let settled = false;
		const done = (state: TtsState) => {
			if (settled) return;
			settled = true;
			sock.destroy();
			resolve(state);
		};
		sock.setTimeout(PROBE_MS, () => done("none"));
		sock.on("error", () => done("none"));
		sock.on("connect", () => sock.write('{"op":"status"}\n'));
		let buf = "";
		sock.on("data", (chunk) => {
			buf += chunk.toString("utf8");
			const nl = buf.indexOf("\n");
			if (nl < 0) return;
			try {
				const reply = JSON.parse(buf.slice(0, nl)) as { ok?: boolean; loaded?: boolean };
				done(reply.ok ? (reply.loaded ? "loaded" : "unloaded") : "none");
			} catch {
				done("none");
			}
		});
	});
}

/** Echo guard + reply window need to know a listener is running. bin/micd is
 *  the resident listener now ($XDG_RUNTIME_DIR/micd.state); the old
 *  bin/audio-mode state file is still honored so an older box keeps working. */
const RUN_DIR = process.env.XDG_RUNTIME_DIR || "/tmp";
const MICD_STATE = `${RUN_DIR}/micd.state`;
const AUDIO_MODE_STATE = `${RUN_DIR}/audio-mode.state`;
function listenerRunning(): boolean {
	return existsSync(MICD_STATE) || existsSync(AUDIO_MODE_STATE);
}
/** Speech-end file read by bin/micd (the reply window there). */
const SPOKE_FILE = process.env.AUDIO_MODE_SPOKE || `${RUN_DIR}/audio-mode.spoke`;
/** The mute-while-speaking setting; toggled by hand (no tray exists for it). */
const MUTE_SETTING = `${process.env.XDG_CONFIG_HOME || `${process.env.HOME}/.config`}/audio-mode/mute-while-speaking`;

function muteWhileSpeaking(): boolean {
	try {
		return readFileSync(MUTE_SETTING, "utf8").trim().toLowerCase() !== "off";
	} catch {
		return true; // no file: the default is on
	}
}
/** Keep the microphone muted this long after playback: speaker latency and room echo. */
const UNMUTE_TAIL_MS = 400;

function pactl(args: string[]): Promise<string | null> {
	return new Promise((resolve) => {
		execFile("pactl", args, { timeout: 3000 }, (error, stdout) =>
			resolve(error ? null : stdout.trim()),
		);
	});
}

/**
 * Mute the default microphone while audio-mode listens. Returns the function that
 * undoes it; that function does nothing when this call did not mute.
 */
async function muteMicForSpeech(): Promise<() => Promise<void>> {
	const noop = async () => {};
	if (!listenerRunning() || !muteWhileSpeaking()) return noop;
	const before = await pactl(["get-source-mute", "@DEFAULT_SOURCE@"]);
	// null = no pactl or no source; "Mute: yes" = the user muted it, leave it alone.
	if (before === null || /yes/i.test(before)) return noop;
	if ((await pactl(["set-source-mute", "@DEFAULT_SOURCE@", "1"])) === null) return noop;
	return async () => {
		await new Promise((r) => setTimeout(r, UNMUTE_TAIL_MS));
		await pactl(["set-source-mute", "@DEFAULT_SOURCE@", "0"]);
	};
}

async function speak(text: string, signal: AbortSignal): Promise<{ ok: boolean; output: string }> {
	const unmute = await muteMicForSpeech();
	try {
		return await speakRaw(text, signal);
	} finally {
		await unmute();
		markSpeechEnd();
	}
}

/** Open the reply window: tell the listener (bin/micd) the speech just ended. */
function markSpeechEnd() {
	if (!listenerRunning()) return;
	try {
		writeFileSync(SPOKE_FILE, `${Math.floor(Date.now() / 1000)}\n`);
	} catch {
		// No reply window this time; the wake words still work.
	}
}

function speakRaw(text: string, signal: AbortSignal): Promise<{ ok: boolean; output: string }> {
	return new Promise((resolve) => {
		const child = execFile(
			SAY_BIN,
			[text],
			{
				timeout: 180_000,
				maxBuffer: 10 * 1024 * 1024,
				windowsHide: true,
				// A reply is always spoken with Kokoro: load the model when it is
				// not resident instead of dropping to the robotic system TTS.
				env: { ...process.env, KOKORO_ALLOW_LOAD: "1" },
			},
			(error, _stdout, stderr) => {
				if (!error) {
					resolve({ ok: true, output: "" });
				} else if ((error as NodeJS.ErrnoException & { killed?: boolean }).killed) {
					resolve({ ok: false, output: "say was cancelled" });
				} else {
					resolve({ ok: false, output: (stderr || error.message).trim() });
				}
			},
		);
		const abort = () => child.kill("SIGTERM");
		signal.addEventListener("abort", abort, { once: true });
		child.once("exit", () => signal.removeEventListener("abort", abort));
	});
}

export default function (pi: ExtensionAPI) {
	let state: TtsState = "none";
	let probedAt = 0;

	async function probe(force = false): Promise<TtsState> {
		if (!force && Date.now() - probedAt < CACHE_MS) return state;
		const now = await kokoroState();
		state = now;
		probedAt = Date.now();
		return now;
	}

	// Only the two ui members mark() needs; pi's own context type is not importable here
	// (the extension runs from a bundled pi, with no type declarations on disk).
	type Ui = { setStatus(key: string, value: string | undefined): void; theme: { fg(color: string, text: string): string } };

	/** Which voice is armed, for the footer: Kokoro when loaded, the system TTS otherwise. */
	function mark(ui: Ui) {
		ui.setStatus("say", ui.theme.fg("dim", state === "loaded" ? "say:kokoro" : "say:system"));
	}

	pi.on("session_start", async (_event, ctx) => {
		await probe(true);
		mark(ctx.ui);
	});

	// Fires once per run: picks up `los tts load` (and los drain) in a session that is
	// already open, without a /reload. Subagents also load this extension, so the probe
	// stays cheap and cached (CACHE_MS) unless something actually asks.
	pi.on("before_agent_start", async (_event, ctx) => {
		await probe();
		mark(ctx.ui);
	});

	pi.registerTool({
		name: TOOL,
		label: "Say",
		description: [
			"Speak a short summary of what you just did, out loud, in natural spoken English.",
			"Call this once after finishing a unit of work (a fix, a feature, a test run).",
			"The voice is the local Kokoro model when it is loaded, and the system TTS",
			"(espeak-ng on Linux, say on macOS) when it is not: a robotic voice, but still spoken.",
			"Write for listening, not reading: one or two sentences, plain words, no markdown,",
			"no code identifiers, no file paths (say 'the fetch script', not '/home/.../fetch.sh').",
			"Example: \"Fixed the broken theme reload, and all 12 tests pass.\"",
		].join(" "),
		promptGuidelines: [
			"say always speaks: with Kokoro when the model is loaded, with the system TTS otherwise.",
		],
		parameters: Type.Object({
			text: Type.String({
				description:
					"The summary to speak. Short natural English, 1-2 sentences, max 600 characters.",
			}),
		}),
		async execute(_id, params, signal) {
			const text = params.text.trim();
			if (!text) {
				return {
					content: [{ type: "text" as const, text: "say: empty text, nothing spoken." }],
					details: {},
				};
			}
			if (text.length > MAX_CHARS) {
				return {
					content: [
						{
							type: "text" as const,
							text: `say: text is ${text.length} characters; keep it under ${MAX_CHARS} and call again with a shorter summary.`,
						},
					],
					details: {},
				};
			}

			// KOKORO_ALLOW_LOAD=1 is set inside speak(): the reply always finds Kokoro --
			// a drain between the probe and this call loads it instead of switching voice.
			const result = await speak(text, signal);
			return {
				content: [
					{
						type: "text" as const,
						text: result.ok ? `Spoken: "${text}"` : `say failed: ${result.output}`,
					},
				],
				details: {},
			};
		},
	});

	// Manual entry point for testing: /say <text>. Kokoro when loaded, system TTS otherwise.
	pi.registerCommand("say", {
		description: "Speak text (Kokoro TTS when the model is loaded, system TTS otherwise)",
		handler: async (args, ctx) => {
			if (!args.trim()) {
				ctx.ui.notify("Usage: /say <text>", "warning");
				return;
			}
			const result = await speak(args.trim(), new AbortController().signal);
			if (!result.ok) ctx.ui.notify(`say failed: ${result.output}`, "error");
		},
	});

}
