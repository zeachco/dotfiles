// Routing-contract tests for the los daemon's request path (llamacpp/los,
// the old node autorouter's contract).
//
// The alias contract every harness client relies on: GET /v1/models serves one
// `auto` card that MIRRORS the routed model's card shape (status, args,
// architecture, per-slot context), chat completions for `auto` are forwarded to
// the target with the `model` field rewritten back to the alias (JSON and SSE
// alike), concrete ids pass through untouched, and unknown ids or empty tiers
// are refused with a named error. Spawned router + fake upstream (harness.mjs).
//
// Run: node --test tests/autorouter/

import test, { before, after } from "node:test";
import assert from "node:assert/strict";
import {
	card, getJson, postJson, startFakeUpstream, startRouter,
	DEFAULT_MODEL, FAST, MAIN, SMALL,
} from "./harness.mjs";

let fake;
let router;

before(async () => {
	fake = await startFakeUpstream();
	// Only MAIN is resident, so the target never depends on free GPU memory.
	fake.setModels([card(MAIN, "loaded"), card(FAST, "unloaded"), card(SMALL, "unloaded")]);
	router = await startRouter({ upstreamPort: fake.port, env: { AUTOROUTER_TIER_SMALL: SMALL } });
});

after(async () => {
	await router?.stop();
	await fake?.stop();
});

test("GET /v1/models serves the auto card mirroring the target, plus tier cards", async () => {
	const out = await getJson(router.url, "/v1/models");
	assert.equal(out.status, 200);
	const [auto, ...tiers] = out.body.data;
	assert.equal(auto.id, "auto");
	assert.equal(auto.status.value, "loaded");
	// The card mirrors the target's own shape, so llamacpp-sync and
	// llamacpp-discover consume it unchanged.
	assert.deepEqual(auto.status.args, ["--port", "9123", "--parallel", "4", "--ctx-size", "65536"]);
	assert.deepEqual(auto.architecture, { input_modalities: ["text"], output_modalities: ["text"] });
	// --ctx-size 65536 split across --parallel 4 -> 16384 per conversation.
	assert.equal(auto.context_length, 16384);
	assert.equal(auto.routing.target, MAIN);
	assert.match(auto.routing.reason, /TestMain-7B resident/);
	assert.deepEqual(auto.routing.config, { default: DEFAULT_MODEL, main: MAIN, fast: FAST, switch_gib: 48 });
	// The three default tiers ride along; auto-small was overridden to SMALL.
	assert.deepEqual(tiers.map((t) => t.id).sort(), ["auto-fast", "auto-small", "auto-smart"]);
	const small = tiers.find((t) => t.id === "auto-small");
	assert.equal(small.routing.target, null);
	assert.deepEqual(small.routing.members, [SMALL]);
});

test("GET /v1/routing reports the live decision and config", async () => {
	const out = await getJson(router.url, "/v1/routing");
	assert.equal(out.status, 200);
	assert.equal(out.body.target, MAIN);
	assert.ok(out.body.candidates.some((c) => c.id === MAIN && c.status === "loaded" && c.ctx === 16384));
	assert.equal(out.body.config.default, DEFAULT_MODEL);
	assert.ok(out.body.tiers["auto-small"], "tier decisions are included");
});

test("chat completions for auto are routed to the target and the model is rewritten back", async () => {
	const out = await postJson(router.url, "/v1/chat/completions", { model: "auto", messages: [{ role: "user", content: "hi" }] });
	assert.equal(out.status, 200);
	assert.equal(out.body.model, "auto");
	assert.equal(out.headers.get("x-autorouter-target"), MAIN);
	// The fake upstream saw the concrete target, not the alias.
	assert.equal(fake.state.lastChat.model, MAIN);
});

test("an SSE stream keeps its shape with the model rewritten to the alias", async () => {
	fake.state.sse = true;
	try {
		const res = await fetch(`${router.url}/v1/chat/completions`, {
			method: "POST",
			headers: { "content-type": "application/json" },
			body: JSON.stringify({ model: "auto", stream: true }),
		});
		assert.equal(res.status, 200);
		assert.match(res.headers.get("content-type"), /text\/event-stream/);
		assert.equal(res.headers.get("x-autorouter-target"), MAIN);
		const text = await res.text();
		assert.equal(text.match(/"model":"auto"/g)?.length, 2, `both chunks rewritten:\n${text}`);
		assert.ok(text.includes("data: [DONE]"), "[DONE] passes through untouched");
		assert.ok(!text.includes(MAIN), "the target id never leaks into the stream");
	} finally {
		fake.state.sse = false;
	}
});

test("a concrete model id passes through with its own name intact", async () => {
	const out = await postJson(router.url, "/v1/chat/completions", { model: FAST, messages: [] });
	assert.equal(out.status, 200);
	assert.equal(out.body.model, FAST);
	assert.equal(out.headers.get("x-autorouter-target"), FAST);
});

test("an unknown model is refused with 404", async () => {
	const out = await postJson(router.url, "/v1/chat/completions", { model: "no-such-model" });
	assert.equal(out.status, 404);
	assert.equal(out.body.error.type, "invalid_request_error");
	assert.match(out.body.error.message, /unknown model 'no-such-model'/);
});

test("a tier with nothing resident refuses with 503 tier_empty naming what to load", async () => {
	const out = await postJson(router.url, "/v1/chat/completions", { model: "auto-small" });
	assert.equal(out.status, 503);
	assert.equal(out.body.error.code, "tier_empty");
	assert.match(out.body.error.message, /no model of this tier is loaded/);
	assert.match(out.body.error.message, /Available but not loaded: TestSmall-1B/);
	assert.match(out.body.error.message, /los load TestSmall-1B/);
});

test("GET /health reports the upstream as healthy", async () => {
	const out = await getJson(router.url, "/health");
	assert.equal(out.status, 200);
	assert.equal(out.body.status, "ok");
	assert.equal(out.body.upstream_healthy, true);
	assert.equal(out.body.upstream, `http://127.0.0.1:${fake.port}`);
});