/**
 * say — text-to-speech tool: Kokoro when it is loaded, the system TTS otherwise.
 *
 * Lets the model speak a short, natural English summary of what it just did, through
 * ~/dotfiles/bin/ai-say (fully local).
 *
 * The gate: Kokoro-82M is ~1 GiB of RAM and a few seconds of every core to load, on a box
 * whose one budget is RAM shared with the llama.cpp router. A summary is not worth that,
 * so nothing in this path loads the model on its own:
 *
 *   - bin/ai-say runs with KOKORO_ALLOW_LOAD=1 where the Kokoro path can work at all:
 *     it speaks with the resident Kokoro model when the daemon (bin/kokoro-serve,
 *     kokoro-tts.service) reports it loaded, and LOADS it when it is not, so a reply is
 *     always Kokoro. The system-TTS fallback (macOS `say`, Linux `espeak-ng`) only
 *     remains for a box whose Kokoro runtime is missing entirely.
 *   - KOKORO_ALLOW_LOAD=1 also forces the Kokoro path even when no daemon is there, and
 *     Kokoro plays raw PCM through pw-play -- PipeWire on Linux. On a box with neither
 *     (macOS: no pw-play, no kokoro-tts.service) that turns every reply into
 *     "pw-play is required" and the summary is never heard. So the flag is only set
 *     when pw-play is on PATH; elsewhere ai-say's own gate runs and falls back to the
 *     system TTS. SAY_KOKORO_LOAD=0 forces the gate closed.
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
 * the private runtime dir (voice-common/common.ts: $XDG_RUNTIME_DIR, else a 0700
 * dir under $XDG_CACHE_HOME -- never bare /tmp). bin/micd lets speech that starts
 * within 5 s of it through without a wake word: if you answer at once, you answer
 * the agent.
 */

import { execFile } from "node:child_process";
import { existsSync } from "node:fs";
import { createConnection } from "node:net";
import { delimiter } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { markSpeechEnd, muteMic } from "./voice-common/common.ts";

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

/**
 * May ai-say take the Kokoro path? It plays raw PCM through pw-play, which is
 * PipeWire's player and exists on Linux only. A box with neither pw-play nor a
 * Kokoro daemon (macOS) must run ai-say's own gate and fall back to the system
 * TTS -- forcing KOKORO_ALLOW_LOAD=1 there makes every reply fail with
 * "pw-play is required" and nothing is ever heard.
 */
function kokoroPlayable(): boolean {
	if (process.env.SAY_KOKORO_LOAD === "0") return false;
	const path = process.env.PATH ?? "";
	for (const dir of path.split(delimiter)) {
		if (!dir) continue;
		if (existsSync(`${dir}/pw-play`)) return true;
	}
	return false;
}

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

async function speak(text: string, signal: AbortSignal): Promise<{ ok: boolean; output: string }> {
	const unmute = await muteMic();
	try {
		return await speakRaw(text, signal);
	} finally {
		await unmute();
		markSpeechEnd();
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
				// Where the Kokoro path can work, a reply is always spoken with
				// Kokoro: load the model when it is not resident instead of dropping
				// to the robotic system TTS. Where it cannot (no pw-play), leave the
				// gate closed and let ai-say fall back.
				env: kokoroPlayable()
					? { ...process.env, KOKORO_ALLOW_LOAD: "1" }
					: { ...process.env, KOKORO_ALLOW_LOAD: "0" },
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

			// KOKORO_ALLOW_LOAD is decided inside speak(): the reply finds Kokoro
			// when this box can play it, and the system TTS when it cannot.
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
