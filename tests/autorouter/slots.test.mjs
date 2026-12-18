// Slot-lease arbiter contract tests for the los daemon's request path
// (llamacpp/los, the old node autorouter's contract).
//
// The arbiter is what every agent gate on this box trusts (pi's
// llamacpp-slot-gate, opencode, the nightly jobs): free = total_slots -
// leases - headroom, leases expire when their client dies, and the queue
// hands out the slot that frees up. These tests spawn the real router
// against the fake upstream (harness.mjs) and pin that contract over HTTP.
//
// Run: node --test tests/autorouter/
//
// The fake upstream's default state is one resident chat model (MAIN, 4
// slots) plus one unloaded model, so the routing target is deterministic
// whatever the box's free GPU memory is.

import test, { before, after, beforeEach } from "node:test";
import assert from "node:assert/strict";
import {
	card, getJson, postJson, sleep, startFakeUpstream, startRouter, waitForView,
	FAST, MAIN, SMALL,
} from "./harness.mjs";

let fake;
let router;
/** Every lease token claimed in this file, so beforeEach can release them. */
const claimed = new Set();

async function claim(body) {
	const out = await postJson(router.url, "/v1/slots/claim", body);
	assert.equal(out.status, 200, `claim failed: ${JSON.stringify(out.body)}`);
	claimed.add(out.body.lease.token);
	return out.body;
}

before(async () => {
	fake = await startFakeUpstream();
	fake.setModels([card(MAIN, "loaded"), card(SMALL, "unloaded")]);
	router = await startRouter({ upstreamPort: fake.port });
});

after(async () => {
	await router?.stop();
	await fake?.stop();
});

beforeEach(async () => {
	// A previous test may have died midway with leases held; give them all
	// back so the next test starts from leased=0. Unknown (expired) tokens
	// answer 404, which is fine here.
	for (const token of [...claimed]) {
		await postJson(router.url, "/v1/slots/release", { token }).catch(() => {});
	}
	claimed.clear();
});

test("the view reports capacity, headroom and free slots", async () => {
	const out = await getJson(router.url, "/v1/slots");
	assert.equal(out.status, 200);
	assert.deepEqual(out.body, {
		model: MAIN,
		serving: true,
		port: 9123,
		total_slots: 4,
		busy: 0,
		leased: 0,
		headroom: 1,
		account: "lease",
		state: "loaded",
		free: 3,
		waiters: 0,
		holders: [],
	});
});

test("a claim grants a lease and shows the holder", async () => {
	const out = await claim({ client: "pane-1", kind: "worker", pane: "w1", ttl: 30_000 });
	assert.equal(out.renewed, false);
	assert.match(out.lease.token, /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/);
	assert.equal(out.lease.model, MAIN);
	assert.equal(out.lease.client, "pane-1");
	assert.equal(out.lease.kind, "worker");
	assert.equal(out.lease.pane, "w1");
	assert.ok(out.lease.ttl_left_s >= 25 && out.lease.ttl_left_s <= 30, `ttl_left_s=${out.lease.ttl_left_s}`);
	assert.equal(out.view.leased, 1);
	assert.equal(out.view.free, 2);
	assert.equal(out.view.holders.length, 1);
	// The holder table only ever shows the first 8 characters of the token.
	assert.equal(out.view.holders[0].token, out.lease.token.slice(0, 8));
	assert.equal(out.view.holders[0].client, "pane-1");
	assert.equal(out.view.holders[0].pane, "w1");
	assert.equal(out.view.holders[0].held_s, 0);
});

test("a claim without a body defaults client and kind", async () => {
	const out = await claim({});
	assert.equal(out.lease.client, "unknown");
	assert.equal(out.lease.kind, "agent");
	assert.equal(out.lease.pane, null);
});

test("headroom caps the leases: the fourth claim is refused with 409", async () => {
	for (let i = 0; i < 3; i += 1) await claim({ client: `pane-${i + 1}` });
	const out = await postJson(router.url, "/v1/slots/claim", { client: "pane-4" });
	assert.equal(out.status, 409);
	assert.equal(out.body.error.code, "no_free_slot");
	assert.match(out.body.error.message, /no free slot/);
	// The refusal carries the live view so the client can explain itself.
	assert.equal(out.body.slots.leased, 3);
	assert.equal(out.body.slots.free, 0);
	const view = await getJson(router.url, "/v1/slots");
	assert.equal(view.body.leased, 3);
	assert.equal(view.body.free, 0);
});

test("claiming with a held token renews that lease", async () => {
	const first = await claim({ client: "pane-1", kind: "worker" });
	const again = await postJson(router.url, "/v1/slots/claim", { token: first.lease.token, client: "pane-9", kind: "main" });
	assert.equal(again.status, 200);
	assert.equal(again.body.renewed, true);
	assert.equal(again.body.lease.token, first.lease.token);
	assert.equal(again.body.lease.client, "pane-9");
	assert.equal(again.body.lease.kind, "main");
	assert.equal(again.body.view.leased, 1);
});

test("renew heartbeats a batch and reports unknown tokens as gone", async () => {
	const a = await claim({ client: "pane-a" });
	const b = await claim({ client: "pane-b" });
	const out = await postJson(router.url, "/v1/slots/renew", {
		token: [a.lease.token, b.lease.token, "deadbeefdeadbeef"],
		ttl: 20_000,
	});
	assert.equal(out.status, 200);
	assert.equal(out.body.renewed, 2);
	assert.deepEqual(out.body.gone, ["deadbeef"]);
	assert.equal(out.body.view.leased, 2);
	// A single token (not an array) renews too.
	const single = await postJson(router.url, "/v1/slots/renew", { token: a.lease.token });
	assert.equal(single.body.renewed, 1);
	assert.deepEqual(single.body.gone, []);
});

test("release gives the slot back; unknown tokens are reported", async () => {
	const a = await claim({ client: "pane-a" });
	const out = await postJson(router.url, "/v1/slots/release", { token: [a.lease.token, "bogusbogusbogus"] });
	assert.equal(out.status, 200);
	assert.equal(out.body.released, 1);
	assert.deepEqual(out.body.gone, ["bogusbog"]);
	assert.equal(out.body.view.leased, 0);
	assert.equal(out.body.view.free, 3);
	const unknown = await postJson(router.url, "/v1/slots/release", { token: "nosuchtoken" });
	assert.equal(unknown.status, 404);
	assert.equal(unknown.body.error.code, "no_lease");
	assert.deepEqual(unknown.body.gone, ["nosuchto"]);
});

test("wait queues a client until a slot frees", async () => {
	const tokens = [];
	for (let i = 0; i < 3; i += 1) tokens.push((await claim({ client: `pane-${i + 1}` })).lease.token);
	// The queue holds the connection open; it must not block the other tests'
	// ability to see waiters, so fire it and check the view while it waits.
	const waiting = postJson(router.url, "/v1/slots/wait", { client: "queued", deadline_ms: 20_000 });
	await sleep(600);
	const mid = await getJson(router.url, "/v1/slots");
	assert.equal(mid.body.waiters, 1);
	await postJson(router.url, "/v1/slots/release", { token: tokens[0] });
	const out = await waiting;
	assert.equal(out.status, 200);
	assert.equal(out.body.granted, true);
	assert.equal(out.body.lease.client, "queued");
	claimed.add(out.body.lease.token);
	// The freed slot went straight to the queued client: 3 leased + 1 headroom
	// fills the 4 slots, so nothing is free any more.
	assert.equal(out.body.view.leased, 3);
	assert.equal(out.body.view.free, 0);
});

test("wait times out with 408 when nothing frees", async () => {
	for (let i = 0; i < 3; i += 1) await claim({ client: `pane-${i + 1}` });
	const out = await postJson(router.url, "/v1/slots/wait", { client: "impatient", deadline_ms: 1000 });
	assert.equal(out.status, 408);
	assert.equal(out.body.error.code, "wait_timeout");
	assert.match(out.body.error.message, /no free slot after/);
	assert.ok(out.body.slots, "the timeout carries the live view");
});

test("an expired lease frees its slot and renew does not revive it", async () => {
	// 15s is the floor a client may ask for; the lease must be gone one TTL later.
	const { lease } = await claim({ client: "dying", ttl: 15_000 });
	await sleep(16_500);
	const view = await getJson(router.url, "/v1/slots");
	assert.equal(view.body.leased, 0);
	assert.equal(view.body.free, 3);
	// The slot may have been handed to someone else in the meantime: an expired
	// token comes back in `gone`, it is never revived.
	const renewed = await postJson(router.url, "/v1/slots/renew", { token: [lease.token] });
	assert.equal(renewed.body.renewed, 0);
	assert.deepEqual(renewed.body.gone, [lease.token.slice(0, 8)]);
	// And the slot is claimable again.
	const next = await claim({ client: "next" });
	assert.equal(next.view.leased, 1);
});

test("leases do not survive a model switch", async () => {
	const { lease } = await claim({ client: "pane-1" });
	assert.equal(lease.model, MAIN);
	// MAIN goes away, FAST takes over: the leases were taken against MAIN, so
	// they must not bill the new model's capacity.
	fake.setModels([card(MAIN, "unloaded"), card(FAST, "loaded")]);
	const view = await waitForView(router.url, (v) => v.model === FAST);
	assert.equal(view.leased, 0);
	assert.equal(view.free, 3);
	const renewed = await postJson(router.url, "/v1/slots/renew", { token: [lease.token] });
	assert.deepEqual(renewed.body.gone, [lease.token.slice(0, 8)]);
	const next = await claim({ client: "pane-2" });
	assert.equal(next.lease.model, FAST);
});

test("a claim against no resident model is refused 503 not_serving", async () => {
	fake.setModels([card(MAIN, "unloaded")]);
	const view = await waitForView(router.url, (v) => v.serving === false);
	assert.equal(view.model, null);
	const out = await postJson(router.url, "/v1/slots/claim", { client: "pane-1" });
	assert.equal(out.status, 503);
	assert.equal(out.body.error.code, "not_serving");
	assert.match(out.body.error.message, /no resident chat model/);
});