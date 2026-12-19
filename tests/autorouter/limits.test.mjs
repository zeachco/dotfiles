// Request-path limit tests for the los daemon (llamacpp/los).
//
// The request path answers the limits it enforces instead of dropping the
// connection: a head past its cap gets 431, a body over the ceiling gets 413,
// a chunk size that is not hex gets 400. A reset reads to a client as a dead
// router; these tests pin that the answer is an HTTP status.
//
// Run: node --test tests/autorouter/
//
// The malformed requests cannot go through fetch (it would never build them),
// so they go over a raw socket.

import test, { before, after } from "node:test";
import assert from "node:assert/strict";
import net from "node:net";
import { card, startFakeUpstream, startRouter, MAIN, SMALL } from "./harness.mjs";

let fake;
let router;

before(async () => {
	fake = await startFakeUpstream();
	fake.setModels([card(MAIN, "loaded"), card(SMALL, "unloaded")]);
	router = await startRouter({ upstreamPort: fake.port });
});

after(async () => {
	await router?.stop();
	await fake?.stop();
});

/**
 * One raw request over a socket; resolves with the whole response text once
 * the router closes the connection (it forces Connection: close on every
 * answer). `build` returns the bytes to send, all at once.
 */
function rawRequest(build) {
	return new Promise((resolve, reject) => {
		const sock = net.connect(router.port, "127.0.0.1");
		let buf = "";
		const timer = setTimeout(() => {
			sock.destroy();
			reject(new Error("no answer within 5 s"));
		}, 5000);
		sock.on("connect", () => sock.write(build()));
		sock.on("data", (c) => {
			buf += c.toString("latin1");
		});
		sock.on("close", () => {
			clearTimeout(timer);
			resolve(buf);
		});
		sock.on("error", (e) => {
			clearTimeout(timer);
			reject(e);
		});
	});
}

const head = (extra) =>
	`POST /v1/chat/completions HTTP/1.1\r\nHost: los-test\r\ncontent-type: application/json\r\n${extra}\r\n`;

test("a header line past the cap is refused with 431", async () => {
	// 32 KiB in one header line: past the 16 KiB per-line cap.
	const big = "x".repeat(32 * 1024);
	const out = await rawRequest(() => head(`x-big: ${big}\r\ncontent-length: 2\r\n`) + "{}");
	assert.match(out, /^HTTP\/1\.1 431 /, out.slice(0, 120));
	assert.match(out, /head_too_large/);
});

test("a content-length over the ceiling is refused with 413 without reading the body", async () => {
	// The ceiling is checked before the body is read: the declared length
	// alone is enough, so no 256 MiB ever travels.
	const out = await rawRequest(() => head("content-length: 999999999\r\n"));
	assert.match(out, /^HTTP\/1\.1 413 /, out.slice(0, 120));
	assert.match(out, /request body too large/);
});

test("a chunk size that is not hex is refused with 400", async () => {
	const out = await rawRequest(() => head("transfer-encoding: chunked\r\n") + "ZZ\r\n");
	assert.match(out, /^HTTP\/1\.1 400 /, out.slice(0, 120));
	assert.match(out, /bad chunk size/);
});

test("a chunk size near usize::MAX is refused with 413, not a reset", async () => {
	// The ceiling check must not wrap: out.len() + size used to overflow
	// (debug: panic, release: the check passed and the allocation died),
	// which dropped the connection instead of answering.
	const out = await rawRequest(() =>
		head("transfer-encoding: chunked\r\n") + "5\r\nhello\r\n" + "FFFFFFFFFFFFFFFF\r\n");
	assert.match(out, /^HTTP\/1\.1 413 /, out.slice(0, 120));
	assert.match(out, /request body too large/);
});

test("a newline-free head flood is refused with 431 instead of hanging", async () => {
	// read_line alone would grow the buffer without bound for a line that
	// never ends; the cap must bind DURING the read. The refusal drains the
	// bytes still in flight and closes cleanly, so the answer arrives.
	const out = await rawRequest(() => "x".repeat(64 * 1024));
	assert.match(out, /^HTTP\/1\.1 431 /, out.slice(0, 120));
});

test("a newline-free chunk size flood is refused with 400, not a grown buffer", async () => {
	// The chunk size line is a line the parser reads too: the per-line cap
	// binds during the read, the same rule as the request head (the 431
	// test above). A flood with no newline used to grow the buffer without
	// bound; the refusal answers and drains like every other refusal.
	const out = await rawRequest(() =>
		head("transfer-encoding: chunked\r\n") + "x".repeat(64 * 1024));
	assert.match(out, /^HTTP\/1\.1 400 /, out.slice(0, 120));
	assert.match(out, /chunk size line too large/);
});

test("a normal request still works after the refusals", async () => {
	// The refusals above must not have taken the listener down: any HTTP
	// answer proves it is still there.
	const out = await rawRequest(() => head("content-length: 2\r\n") + "{}");
	assert.match(out, /^HTTP\/1\.1 \d{3} /, out.slice(0, 120));
});