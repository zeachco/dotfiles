// Companion to the herdr-managed integration files (herdr-agent-state.ts,
// herdr-compaction-status.ts). This file is owned by the dotfiles repo;
// herdr updates do not touch it.
//
// pi shows "Package Updates Available" only inside its own TUI footer. This
// extension mirrors that state into herdr's agent sidebar: when installed
// npm packages have newer versions on the registry, the pi pane's sidebar row
// gets a token line ("◐ pi: N updates"); when everything is current the line
// is cleared. The sidebar rows are configured in ~/.config/herdr/config.toml
// ([ui.sidebar.agents] rows, $m1..$m10 tokens); m1 is unused on pi panes.
//
// pi keeps the check internal (packageManager.checkForAvailableUpdates), so
// this file repeats the cheap part of it: read the package list from
// ~/.pi/agent/settings.json, compare each installed npm version against the
// registry's latest. Results are cached in a shared file for 30 minutes so
// many panes do not query the registry together. PI_OFFLINE skips the check,
// like pi does. Project-local packages are not checked (user scope only).
//
// Reporting uses pane.report_metadata over herdr's socket, the same channel
// the los daemon uses for its sidebar tokens (source "los", ttl_ms expiry).
// The source here is "herdr:pi", the same logical reporter the managed files
// use for agent state.
// @ts-nocheck

import net from "node:net";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const HERDR_ENV = process.env.HERDR_ENV;
const socketPath = process.env.HERDR_SOCKET_PATH;
const socketEndpoint =
	process.platform === "win32" && socketPath ? `\\\\.\\pipe\\${socketPath}` : socketPath;
const paneId = process.env.HERDR_PANE_ID;
const source = "herdr:pi";

const AGENT_DIR = path.join(os.homedir(), ".pi", "agent");
const SETTINGS_PATH = path.join(AGENT_DIR, "settings.json");
const NPM_ROOT = path.join(AGENT_DIR, "npm", "node_modules");
const CACHE_PATH = path.join(AGENT_DIR, "package-updates-cache.json");

const CHECK_INTERVAL_MS = 30 * 60 * 1000; // re-check and re-report cadence
const CACHE_TTL_MS = CHECK_INTERVAL_MS; // shared cache freshness
const HERDR_TTL_MS = CHECK_INTERVAL_MS + 15 * 60 * 1000; // sidebar line lifetime
const TOKEN = "m1";
const GLYPH_PART = "\u25d0"; // sidebar rule colors ◐ yellow

function herdrEnabled(): boolean {
	return HERDR_ENV === "1" && !!socketPath && !!paneId;
}

function sendRequestAttempt(request: unknown, timeoutMs: number): Promise<boolean> {
	if (!herdrEnabled()) {
		return Promise.resolve(true);
	}

	return new Promise((resolve) => {
		let done = false;
		let timeout: ReturnType<typeof setTimeout> | undefined;
		const finish = (delivered: boolean) => {
			if (done) return;
			done = true;
			if (timeout) {
				clearTimeout(timeout);
			}
			socket.destroy();
			resolve(delivered);
		};

		const socket = net.createConnection(socketEndpoint!);
		socket.on("error", () => finish(false));
		socket.on("connect", () => socket.write(`${JSON.stringify(request)}\n`));
		socket.on("data", () => finish(true));
		socket.on("end", () => finish(false));
		timeout = setTimeout(() => finish(false), timeoutMs);
		timeout.unref?.();
	});
}

async function sendRequest(request: unknown): Promise<void> {
	if (await sendRequestAttempt(request, 500)) {
		return;
	}
	await sendRequestAttempt(request, 1500);
}

function readJson(file: string): any {
	try {
		return JSON.parse(fs.readFileSync(file, "utf-8"));
	} catch {
		return undefined;
	}
}

// "npm:@scope/name", "npm:name", "npm:name@^1.2.3" -> { name, range? }.
// Anything else (local paths, git sources) is skipped, like pi's own check.
function parseNpmSpec(spec: string): { name: string; range?: string } | undefined {
	if (!spec.startsWith("npm:")) return undefined;
	const body = spec.slice("npm:".length);
	if (!body) return undefined;
	if (body.startsWith("@")) {
		const at = body.indexOf("@", 1);
		if (at === -1) return { name: body };
		return { name: body.slice(0, at), range: body.slice(at + 1) };
	}
	const at = body.indexOf("@");
	if (at === -1) return { name: body };
	return { name: body.slice(0, at), range: body.slice(at + 1) };
}

function installedVersion(name: string): string | undefined {
	return readJson(path.join(NPM_ROOT, name, "package.json"))?.version;
}

// Numeric major.minor.patch compare; prerelease and build tags ignored.
function isNewer(candidate: string, installed: string): boolean {
	const a = candidate.split(".").map((n) => parseInt(n, 10) || 0);
	const b = installed.split(".").map((n) => parseInt(n, 10) || 0);
	for (let i = 0; i < 3; i++) {
		const x = a[i] ?? 0;
		const y = b[i] ?? 0;
		if (x !== y) return x > y;
	}
	return false;
}

async function latestVersion(name: string): Promise<string | undefined> {
	try {
		const response = await fetch(`https://registry.npmjs.org/${name}/latest`, {
			signal: AbortSignal.timeout(5000),
		});
		if (!response.ok) return undefined;
		return (await response.json())?.version;
	} catch {
		return undefined;
	}
}

// Names of user-scope npm packages with a newer registry version. Cached so
// sibling panes share one registry round trip per interval.
async function checkForUpdates(): Promise<string[]> {
	const cache = readJson(CACHE_PATH);
	if (
		cache &&
		typeof cache.checkedAt === "number" &&
		Date.now() - cache.checkedAt < CACHE_TTL_MS &&
		Array.isArray(cache.updates)
	) {
		return cache.updates;
	}
	if (process.env.PI_OFFLINE) {
		return Array.isArray(cache?.updates) ? cache.updates : [];
	}

	const settings = readJson(SETTINGS_PATH);
	const packages: string[] = Array.isArray(settings?.packages) ? settings.packages : [];
	const seen = new Set<string>();
	const updates: string[] = [];
	for (const spec of packages) {
		if (typeof spec !== "string") continue;
		const parsed = parseNpmSpec(spec);
		if (!parsed || seen.has(parsed.name)) continue;
		seen.add(parsed.name);
		const installed = installedVersion(parsed.name);
		if (!installed) continue;
		const latest = await latestVersion(parsed.name);
		if (latest && isNewer(latest, installed)) {
			updates.push(parsed.name);
		}
	}

	try {
		fs.writeFileSync(CACHE_PATH, JSON.stringify({ checkedAt: Date.now(), updates }));
	} catch {
		// cache is an optimization; a failed write only means more checks
	}
	return updates;
}

export default function (pi) {
	if (!herdrEnabled()) {
		return;
	}

	let lineShown = false; // whether this pane currently shows the updates line
	let timer: ReturnType<typeof setInterval> | undefined;

	function report(updates: string[], initial: boolean): void {
		if (updates.length > 0) {
			lineShown = true;
			void sendRequest({
				id: `${source}:meta:${Date.now()}:${Math.random().toString(36).slice(2)}`,
				method: "pane.report_metadata",
				params: {
					pane_id: paneId,
					source,
					tokens: { [TOKEN]: `${GLYPH_PART} pi: ${updates.length} update${updates.length === 1 ? "" : "s"}` },
					ttl_ms: HERDR_TTL_MS,
				},
			});
			return;
		}
		// Clear on the session's first check even when this instance never
		// showed a line: a previous session may have left one on this pane,
		// and its ttl would otherwise keep a stale badge up to 45 minutes.
		if (!lineShown && !initial) return;
		lineShown = false;
		void sendRequest({
			id: `${source}:meta:${Date.now()}:${Math.random().toString(36).slice(2)}`,
			method: "pane.report_metadata",
			params: {
				pane_id: paneId,
				source,
				tokens: { [TOKEN]: null }, // clear the line
				ttl_ms: HERDR_TTL_MS,
			},
		});
	}

	async function checkAndReport(initial: boolean): Promise<void> {
		try {
			report(await checkForUpdates(), initial);
		} catch {
			// a failed check leaves the last reported line to expire on its ttl
		}
	}

	pi.on("session_start", async (_event, ctx) => {
		// TUI only, same gate as the herdr-managed files: headless modes have
		// no pane for herdr to display.
		if (ctx?.mode !== "tui") {
			return;
		}
		void checkAndReport(true);
		if (!timer) {
			timer = setInterval(() => void checkAndReport(false), CHECK_INTERVAL_MS);
			timer.unref?.();
		}
	});

	// /reload replaces this instance; stop the old timer so a dead instance
	// does not keep reporting beside the new one.
	pi.on("session_shutdown", () => {
		if (timer) {
			clearInterval(timer);
			timer = undefined;
		}
	});
}
