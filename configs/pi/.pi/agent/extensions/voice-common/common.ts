/**
 * voice-common — the shared half of pi's voice extensions (voice.ts, say.ts).
 *
 * One home for the pieces both extensions use, so a behavior fix lands once:
 * the private runtime directory, the runtime file paths (the same names
 * bin/micd and bin/ai-say use), the mic mute around playback, and the
 * speech-end stamp that opens micd's reply window.
 *
 * This directory is NOT a pi extension: pi discovers extensions one level
 * deep and only loads a subdirectory that holds an index.ts or a package.json
 * manifest. A plain helper module here stays invisible to discovery and is
 * importable from the two extensions above.
 *
 * The runtime-dir rule is bin/micd's _runtime_dir(): $XDG_RUNTIME_DIR when
 * the session sets it, otherwise a 0700 directory under $XDG_CACHE_HOME
 * (default ~/.cache). Never bare /tmp: the wake file carries verbatim speech,
 * and /tmp files are world-readable by default. micd, ai-say and both
 * extensions must agree on this directory, or they stop seeing each other's
 * files (a wake file written in one place and tailed in another is silence).
 */

import { execFile } from "node:child_process";
import {
	chmodSync,
	existsSync,
	mkdirSync,
	readFileSync,
	writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { delimiter, join } from "node:path";

/** The private runtime directory; see the header for the rule. */
export function runtimeDir(): string {
	const xdg = process.env.XDG_RUNTIME_DIR;
	if (xdg) return xdg;
	const cache = process.env.XDG_CACHE_HOME || join(homedir(), ".cache");
	const dir = join(cache, "voice");
	mkdirSync(dir, { recursive: true, mode: 0o700 });
	// mkdirSync's mode is masked by umask, and a pre-existing directory may
	// carry looser permissions: force 0700, like micd does.
	chmodSync(dir, 0o700);
	return dir;
}

export const RUN_DIR = runtimeDir();

/** micd's state file: its presence means a listener is running. */
export const MICD_STATE = join(RUN_DIR, "micd.state");

/**
 * The old bin/audio-mode state file, still honored so an older box that never
 * updated keeps its echo guard working. No writer exists in this repo.
 */
const AUDIO_MODE_STATE = join(RUN_DIR, "audio-mode.state");

/**
 * The wake file: bin/micd writes the gated lines, voice.ts tails them. Same
 * default and same env override as micd's WAKE_FILE.
 */
export const WAKE_FILE =
	process.env.AUDIO_MODE_WAKE || join(RUN_DIR, "audio-mode.wake.txt");

/**
 * The speech-end stamp: say.ts and ai-say write it, micd opens a reply window
 * around it (speech within REPLY_S needs no wake phrase). Same default and
 * same env override as micd's SPOKE_FILE.
 */
export const SPOKE_FILE =
	process.env.AUDIO_MODE_SPOKE || join(RUN_DIR, "audio-mode.spoke");

/** A listener is running: micd now, the old audio-mode on a box stuck on it. */
export function listenerRunning(): boolean {
	return existsSync(MICD_STATE) || existsSync(AUDIO_MODE_STATE);
}

/**
 * The mute-while-speaking setting, toggled by hand (no tray exists for it).
 * The ~/.config/audio-mode name is a settings namespace inherited from the
 * old binary; the files themselves live in the private runtime dir above.
 */
const MUTE_SETTING =
	`${process.env.XDG_CONFIG_HOME || `${process.env.HOME}/.config`}` +
	"/audio-mode/mute-while-speaking";

function muteWhileSpeaking(): boolean {
	try {
		return readFileSync(MUTE_SETTING, "utf8").trim().toLowerCase() !== "off";
	} catch {
		return true; // no file: the default is on
	}
}

/** Keep the microphone muted this long after playback: speaker latency and room echo. */
export const UNMUTE_TAIL_MS = 400;

/** Run pactl; null when it is missing, errored, or timed out. */
export function pactl(args: string[]): Promise<string | null> {
	return new Promise((resolve) => {
		execFile("pactl", args, { timeout: 3000 }, (error, stdout) =>
			resolve(error ? null : stdout.trim()),
		);
	});
}

/**
 * Mute the default microphone for a playback; returns the undo. The undo is
 * a no-op when this call did not mute: no listener running (nothing to echo
 * back through), the mute-while-speaking setting is off, no pactl (macOS), or
 * the user had already muted the mic themselves.
 */
export async function muteMic(): Promise<() => Promise<void>> {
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

/** Open the reply window: tell the listener (bin/micd) the speech just ended. */
export function markSpeechEnd(): void {
	if (!listenerRunning()) return;
	try {
		writeFileSync(SPOKE_FILE, `${Math.floor(Date.now() / 1000)}\n`);
	} catch {
		// No reply window this time; the wake words still work.
	}
}

/**
 * May bin/ai-say take the Kokoro path? It plays raw PCM through pw-play, which is
 * PipeWire's player and exists on Linux only. A box with neither pw-play nor a
 * Kokoro daemon (macOS) must run ai-say's own gate and fall back to the system
 * TTS -- forcing KOKORO_ALLOW_LOAD=1 there makes every utterance fail with
 * "pw-play is required" and nothing is ever heard. SAY_KOKORO_LOAD=0 forces the
 * gate closed even where pw-play is present.
 */
export function kokoroPlayable(): boolean {
	if (process.env.SAY_KOKORO_LOAD === "0") return false;
	for (const dir of (process.env.PATH ?? "").split(delimiter)) {
		if (dir && existsSync(join(dir, "pw-play"))) return true;
	}
	return false;
}

/**
 * The environment for a bin/ai-say call: KOKORO_ALLOW_LOAD only where the Kokoro
 * path can actually play, so ai-say's own gate decides and the system TTS stays
 * reachable. Shared by say.ts (the reply) and voice.ts (the spoken ack).
 */
export function aiSayEnv(): NodeJS.ProcessEnv {
	return { ...process.env, KOKORO_ALLOW_LOAD: kokoroPlayable() ? "1" : "0" };
}