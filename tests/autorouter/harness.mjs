// Test harness for the los daemon's request path (the old node autorouter's
// contract, now served by llamacpp/los -- see specs/los.md "The request path").
//
// The router under test is the REAL los binary, spawned as a child process on
// an ephemeral port (its daemon half: the request path on AUTOROUTER_PORT).
// Behind it sits a fake llama.cpp router ("fake upstream") that serves the
// handful of endpoints the request path consumes:
//
//   GET  /v1/models           the model cards (mutable per test via setModels)
//   GET  /health              always ok, so the router reports upstream_healthy
//   GET  /slots               the busy-slot array (default empty -> busy 0)
//   POST /models/load         recorded in state.loads, answered ok
//   POST /v1/chat/completions echoes the requested model back; state.sse makes
//                             it answer with an SSE stream instead
//
// The daemon's own state (socket, snapshot, measured cache, overrides) goes to
// a private temp dir, so nothing here touches the real box: no real :7070, no
// GPU, no herdr, no overrides file. Run:
//   cargo build   (in llamacpp/los, debug profile)
//   node --test tests/autorouter/

import http from "node:http";
import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
export const LOS_BIN =
  process.env.LOS_BIN || join(HERE, "..", "..", "llamacpp", "los", "target", "debug", "los");

// Model ids the tests give the fake upstream. MAIN is the only resident one in
// the default state, so the routing target never depends on free GTT memory.
export const MAIN = "TestMain-7B";
export const FAST = "TestFast-3B";
export const DEFAULT_MODEL = "TestDefault-1B";
export const SMALL = "TestSmall-1B";

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** A router-shaped model card: status.value + status.args + architecture. */
export function card(id, status = "loaded", { args = ["--port", "9123", "--parallel", "4", "--ctx-size", "65536"], contextLength = 65536 } = {}) {
	return {
		id,
		status: { value: status, args: status === "loaded" || status === "sleeping" ? args : [], preset: "test" },
		architecture: { input_modalities: ["text"], output_modalities: ["text"] },
		context_length: contextLength,
	};
}

function json(res, status, obj) {
	const body = JSON.stringify(obj);
	res.writeHead(status, { "content-type": "application/json", "content-length": Buffer.byteLength(body) });
	res.end(body);
}

/**
 * The pathological upstream answers the limit tests need: raw bytes on the
 * socket, because node's response writer would validate them.
 *   head   -- a status line plus a header line past the 16 KiB per-line cap
 *   length -- a JSON answer declaring usize::MAX as its content-length (an
 *            allocation of that size aborts the process on the reading side)
 *   chunk  -- a chunked answer whose first size line never ends
 * The socket is always ended: a dripping variant would need the test to hold
 * it open, and the caps are pinned by the daemon's log line either way.
 */
function badAnswer(res, mode) {
	const sock = res.socket;
	if (mode === "head") {
		sock.write(`HTTP/1.1 200 OK\r\nx-big: ${"x".repeat(32 * 1024)}\r\ncontent-length: 2\r\n\r\n{}`);
	} else if (mode === "length") {
		sock.write("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 18446744073709551615\r\n\r\n");
	} else if (mode === "chunk") {
		sock.write("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n");
		sock.write("x".repeat(64 * 1024));
	}
	sock.end();
}

function readBody(req) {
	return new Promise((resolve, reject) => {
		const chunks = [];
		req.on("data", (c) => chunks.push(c));
		req.on("end", () => resolve(Buffer.concat(chunks)));
		req.on("error", reject);
	});
}

/** The fake llama.cpp router. `state` is the mutable test surface. */
export async function startFakeUpstream() {
	const state = { models: [], busy: [], loads: [], sse: false, lastChat: null, bad: null };
	const server = http.createServer(async (req, res) => {
		const url = new URL(req.url, "http://fake-upstream");
		try {
			if (req.method === "GET" && url.pathname === "/v1/models") {
				return json(res, 200, { object: "list", data: state.models });
			}
			if (req.method === "GET" && url.pathname === "/health") {
				return json(res, 200, { status: "ok" });
			}
			if (req.method === "GET" && url.pathname === "/slots") {
				return json(res, 200, state.busy);
			}
			if (req.method === "POST" && url.pathname === "/models/load") {
				const raw = await readBody(req);
				state.loads.push(JSON.parse(raw.toString("utf8") || "{}"));
				return json(res, 200, { status: "ok" });
			}
			if (req.method === "POST" && (url.pathname === "/v1/chat/completions" || url.pathname === "/v1/completions")) {
				const raw = await readBody(req);
				let parsed = {};
				try {
					parsed = JSON.parse(raw.toString("utf8"));
				} catch { /* the router only forwards what it parsed */ }
				state.lastChat = parsed;
				if (state.bad) return badAnswer(res, state.bad);
				if (state.sse) {
					res.writeHead(200, { "content-type": "text/event-stream" });
					const chunk = (content) =>
						`data: ${JSON.stringify({ id: "chatcmpl-test", object: "chat.completion.chunk", model: parsed.model, choices: [{ index: 0, delta: { content } }] })}\n\n`;
					res.write(chunk("Hel"));
					res.write(chunk("lo"));
					res.write("data: [DONE]\n\n");
					return res.end();
				}
				return json(res, 200, {
					id: "chatcmpl-test",
					object: "chat.completion",
					model: parsed.model,
					choices: [{ index: 0, message: { role: "assistant", content: "hello" }, finish_reason: "stop" }],
				});
			}
			return json(res, 404, { error: `fake upstream: no route ${req.method} ${url.pathname}` });
		} catch (err) {
			return json(res, 500, { error: String(err) });
		}
	});
	await new Promise((r) => server.listen(0, "127.0.0.1", r));
	return {
		port: server.address().port,
		state,
		setModels(models) {
			state.models = models;
		},
		async stop() {
			server.closeAllConnections();
			await new Promise((r) => server.close(r));
		},
	};
}

async function freePort() {
	const srv = http.createServer();
	await new Promise((r) => srv.listen(0, "127.0.0.1", r));
	const { port } = srv.address();
	await new Promise((r) => srv.close(r));
	return port;
}

/**
 * Spawn the real los daemon (request path) against the fake upstream and wait
 * until its /health answers. Returns the url plus stop(); the daemon's output
 * is kept for error reports (it logs one line per request there).
 */
export async function startRouter({ upstreamPort, env = {} }) {
	if (!fs.existsSync(LOS_BIN)) {
		throw new Error(`los binary not found at ${LOS_BIN} -- build it first: cargo build (in llamacpp/los)`);
	}
	const port = await freePort();
	// A private dir for everything the daemon writes: its control socket, the
	// resident snapshot, the measured cache and the overrides file (a missing
	// file means no overrides). DOT_DIR points at an empty dir too, so the
	// startup profile does not exist and the replay stays a no-op.
	const tmp = fs.mkdtempSync(join(os.tmpdir(), "los-test-"));
	const child = spawn(LOS_BIN, ["daemon"], {
		env: {
			...Object.fromEntries(Object.entries(process.env).filter(([k]) => !k.startsWith("HERDR_") && !k.startsWith("LOS_"))),
			LOS_URL: `http://127.0.0.1:${upstreamPort}`,
			LOS_SOCKET: join(tmp, "los.sock"),
			LOS_STATE_FILE: join(tmp, "resident"),
			LOS_CACHE_FILE: join(tmp, "resident.tsv"),
			LOS_RESTORE: "0",
			DOT_DIR: tmp,
			AUTOROUTER_OVERRIDES: join(tmp, "overrides.json"),
			AUTOROUTER_HOST: "127.0.0.1",
			AUTOROUTER_PORT: String(port),
			AUTOROUTER_DEFAULT: DEFAULT_MODEL,
			AUTOROUTER_MAIN: MAIN,
			AUTOROUTER_FAST: FAST,
			...env,
		},
		stdio: ["ignore", "pipe", "pipe"],
	});
	const output = [];
	const keep = (c) => {
		output.push(...c.toString("utf8").split("\n").filter(Boolean));
		if (output.length > 400) output.splice(0, 200);
	};
	child.stderr.on("data", keep);
	child.stdout.on("data", keep);
	const url = `http://127.0.0.1:${port}`;
	const deadline = Date.now() + 8000;
	for (;;) {
		if (child.exitCode !== null) {
			throw new Error(`los daemon exited early (code ${child.exitCode}):\n${output.join("\n")}`);
		}
		try {
			const res = await fetch(`${url}/health`, { signal: AbortSignal.timeout(1000) });
			if (res.status === 200) break;
		} catch { /* not listening yet */ }
		if (Date.now() > deadline) {
			child.kill("SIGKILL");
			throw new Error(`los daemon did not become healthy:\n${output.join("\n")}`);
		}
		await sleep(100);
	}
	return {
		url,
		port,
		child,
		output: () => output.join("\n"),
		async stop() {
			if (child.exitCode !== null) return;
			child.kill("SIGTERM");
			const exited = new Promise((r) => child.once("exit", r));
			await Promise.race([exited, sleep(2000).then(() => child.kill("SIGKILL"))]);
			await exited;
			fs.rmSync(tmp, { recursive: true, force: true });
		},
	};
}

/** Poll GET /v1/slots until pred(view); the router caches upstream state 3s. */
export async function waitForView(url, pred, { timeoutMs = 8000 } = {}) {
	const deadline = Date.now() + timeoutMs;
	let view = null;
	for (;;) {
		const res = await fetch(`${url}/v1/slots`);
		view = await res.json();
		if (pred(view)) return view;
		if (Date.now() > deadline) throw new Error(`slot view did not settle: ${JSON.stringify(view)}`);
		await sleep(200);
	}
}

export async function getJson(url, path) {
	const res = await fetch(url + path);
	return { status: res.status, body: await res.json(), headers: res.headers };
}

export async function postJson(url, path, body) {
	const res = await fetch(url + path, {
		method: "POST",
		headers: { "content-type": "application/json" },
		body: JSON.stringify(body ?? {}),
	});
	const text = await res.text();
	let parsed;
	try {
		parsed = JSON.parse(text);
	} catch {
		parsed = text;
	}
	return { status: res.status, body: parsed, headers: res.headers };
}