// Test harness for llamacpp/shared/autorouter.mjs.
//
// The router under test is the REAL script, spawned as a child process on an
// ephemeral port. Behind it sits a fake llama.cpp router ("fake upstream") that
// serves the handful of endpoints the autorouter consumes:
//
//   GET  /v1/models           the model cards (mutable per test via setModels)
//   GET  /health              always ok, so the router reports upstream_healthy
//   GET  /slots               the busy-slot array (default empty -> busy 0)
//   POST /models/load         recorded in state.loads, answered ok
//   POST /v1/chat/completions echoes the requested model back; state.sse makes
//                             it answer with an SSE stream instead
//
// Nothing here touches the real :7070 router or the GPU. Run:
//   node --test tests/autorouter/

import http from "node:http";
import { spawn } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
export const ROUTER_SRC = join(HERE, "..", "..", "llamacpp", "shared", "autorouter.mjs");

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
	const state = { models: [], busy: [], loads: [], sse: false, lastChat: null };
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
 * Spawn the real autorouter against the fake upstream and wait until its
 * /health answers. Returns the url plus stop(); stderr is kept for error
 * reports (the router logs one line per request there).
 */
export async function startRouter({ upstreamPort, env = {}, src = ROUTER_SRC }) {
	const port = await freePort();
	const child = spawn(process.execPath, [src], {
		env: {
			...process.env,
			AUTOROUTER_HOST: "127.0.0.1",
			AUTOROUTER_PORT: String(port),
			AUTOROUTER_UPSTREAM: `http://127.0.0.1:${upstreamPort}`,
			AUTOROUTER_DEFAULT: DEFAULT_MODEL,
			AUTOROUTER_MAIN: MAIN,
			AUTOROUTER_FAST: FAST,
			...env,
		},
		stdio: ["ignore", "pipe", "pipe"],
	});
	const stderr = [];
	child.stderr.on("data", (c) => {
		stderr.push(...c.toString("utf8").split("\n").filter(Boolean));
		if (stderr.length > 400) stderr.splice(0, 200);
	});
	child.stdout.resume();
	const url = `http://127.0.0.1:${port}`;
	const deadline = Date.now() + 8000;
	for (;;) {
		if (child.exitCode !== null) {
			throw new Error(`autorouter exited early (code ${child.exitCode}):\n${stderr.join("\n")}`);
		}
		try {
			const res = await fetch(`${url}/health`, { signal: AbortSignal.timeout(1000) });
			if (res.status === 200) break;
		} catch { /* not listening yet */ }
		if (Date.now() > deadline) {
			child.kill("SIGKILL");
			throw new Error(`autorouter did not become healthy:\n${stderr.join("\n")}`);
		}
		await sleep(100);
	}
	return {
		url,
		port,
		child,
		stderr: () => stderr.join("\n"),
		async stop() {
			if (child.exitCode !== null) return;
			child.kill("SIGTERM");
			const exited = new Promise((r) => child.once("exit", r));
			await Promise.race([exited, sleep(2000).then(() => child.kill("SIGKILL"))]);
			await exited;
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