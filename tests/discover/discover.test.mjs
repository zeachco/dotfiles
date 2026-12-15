// Tests for configs/pi/.pi/agent/extensions/llamacpp-discover.ts (readStaticModels
// sanitisation and provider registration).
//
// The extension imports `getAgentDir` from @earendil-works/pi-coding-agent, which is
// not resolvable outside pi. Each test builds a temp dir with a stub package of that
// name, copies the extension in as .mts (node 26 strips the types), points the stub
// at a fake agent dir holding a models.json, imports the module, and runs its default
// export with a fake pi that records registerProvider calls.
//
// Run: node --test tests/discover/

import test from "node:test";
import assert from "node:assert/strict";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const EXT_SRC = join(HERE, "..", "..", "configs", "pi", ".pi", "agent", "extensions", "llamacpp-discover.ts");
const SEED_SRC = join(HERE, "..", "..", "configs", "pi", ".pi", "agent", "models.seed.json");

/** Load the extension against a fake agent dir; returns the module and the models the
 *  fake pi had registered for `provider` after default(pi) ran. */
async function loadWithModels(agentModels) {
	const root = mkdtempSync(join(tmpdir(), "discover-test-"));
	const agentDir = join(root, "agent");
	mkdirSync(agentDir, { recursive: true });
	if (agentModels !== undefined) {
		writeFileSync(join(agentDir, "models.json"), typeof agentModels === "string" ? agentModels : JSON.stringify(agentModels));
	}
	const stub = join(root, "node_modules", "@earendil-works", "pi-coding-agent");
	mkdirSync(stub, { recursive: true });
	writeFileSync(
		join(stub, "package.json"),
		JSON.stringify({ name: "@earendil-works/pi-coding-agent", version: "0.0.0-test", type: "module", exports: "./index.mjs" }),
	);
	writeFileSync(join(stub, "index.mjs"), "export function getAgentDir() { return process.env.PI_TEST_AGENT_DIR; }\n");
	cpSync(EXT_SRC, join(root, "llamacpp-discover.mts"));
	process.env.PI_TEST_AGENT_DIR = agentDir;

	const mod = await import(pathToFileURL(join(root, "llamacpp-discover.mts")).href);
	const registered = new Map();
	const fakePi = {
		registerProvider(name, def) {
			registered.set(name, def);
		},
		on() {},
		registerCommand() {},
		setModel: async () => true,
	};
	mod.default(fakePi);
	return { models: registered.get("llamacpp")?.models ?? [], root };
}

test("a valid entry is registered unchanged", async (t) => {
	const good = {
		id: "good-model",
		name: "Good Model",
		contextWindow: 131072,
		maxTokens: 16384,
		input: ["text"],
		reasoning: true,
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
	};
	const { models, root } = await loadWithModels({ providers: { llamacpp: { models: [good] } } });
	t.after(() => rmSync(root, { recursive: true, force: true }));
	assert.deepEqual(models, [good]);
});

test("known fields with the wrong type are dropped, the entry survives", async (t) => {
	const dirty = {
		id: "dirty",
		name: 42,
		contextWindow: "131072",
		maxTokens: -1,
		reasoning: "yes",
		input: [],
		thinkingLevelMap: [],
		compat: "x",
		cost: [],
		samplingParams: null,
		inputLimits: 5,
	};
	const { models, root } = await loadWithModels({ providers: { llamacpp: { models: [dirty] } } });
	t.after(() => rmSync(root, { recursive: true, force: true }));
	assert.deepEqual(models, [{ id: "dirty" }]);
});

test("zero and fractional contextWindow/maxTokens are dropped", async (t) => {
	const models = {
		providers: {
			llamacpp: {
				models: [
					{ id: "zero", contextWindow: 0, maxTokens: 0 },
					{ id: "frac", contextWindow: 1.5, maxTokens: 2.5 },
				],
			},
		},
	};
	const { models: registered, root } = await loadWithModels(models);
	t.after(() => rmSync(root, { recursive: true, force: true }));
	assert.deepEqual(registered, [{ id: "zero" }, { id: "frac" }]);
});

test("entries without a usable id are skipped", async (t) => {
	const junk = [null, "str", 42, [], {}, { id: "" }, { id: 5 }, { id: null }];
	const good = { id: "kept", name: "K" };
	const { models, root } = await loadWithModels({ providers: { llamacpp: { models: [...junk, good] } } });
	t.after(() => rmSync(root, { recursive: true, force: true }));
	assert.deepEqual(models, [good]);
});

test("valid tuning objects and unknown fields pass through", async (t) => {
	const tuned = {
		id: "tuned",
		thinkingLevelMap: { off: "off", high: "xhigh" },
		compat: { sendSessionAffinityHeaders: true },
		input: ["text", "image"],
		futureField: { a: 1 },
	};
	const { models, root } = await loadWithModels({ providers: { llamacpp: { models: [tuned] } } });
	t.after(() => rmSync(root, { recursive: true, force: true }));
	assert.deepEqual(models, [tuned]);
});

test("a malformed models.json registers nothing", async (t) => {
	const { models, root } = await loadWithModels("{ not json");
	t.after(() => rmSync(root, { recursive: true, force: true }));
	assert.deepEqual(models, []);
});

test("a missing models.json registers nothing", async (t) => {
	const { models, root } = await loadWithModels(undefined);
	t.after(() => rmSync(root, { recursive: true, force: true }));
	assert.deepEqual(models, []);
});

test("the shipped seed file survives sanitisation byte-for-byte", async (t) => {
	const seed = JSON.parse(readFileSync(SEED_SRC, "utf-8"));
	const { models, root } = await loadWithModels(seed);
	t.after(() => rmSync(root, { recursive: true, force: true }));
	assert.deepEqual(models, seed.providers.llamacpp.models);
});