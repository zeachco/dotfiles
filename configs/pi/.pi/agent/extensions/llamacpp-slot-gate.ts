/**
 * llamacpp-slot-gate — stop subagents from over-subscribing the local llama.cpp.
 *
 * WHY. One llama.cpp instance answers `--parallel N` requests, so N agents is all
 * this box can run at once — no matter how many pi panes, opencode sessions or
 * nightly jobs are open. `pi-subagents` was written for cloud models: its own cap
 * defaults to 20 children (0.78.0, `globalConcurrencyLimit`), and a depth-0
 * `tasks: []` fan-out with `async: false` starts every child at once. On this box
 * (4 slots) that made every child crawl and the slow one timed out at 30 minutes
 * while the model was still answering. Measured 2026-11-28: 6 tiny requests
 * through the router all returned 200, at 1.5, 2.0, 2.5, 3.0, 3.5, 4.0 s —
 * llama.cpp queues rather than refusing, so over-spawning never errors. It just
 * makes everything useless, in every session on the box at once.
 *
 * WHY NOT ASK llama.cpp DIRECTLY. A slot is busy only while an HTTP request is in
 * flight. An agent hits the model every 20-60 s and runs tools in between, so
 * `/slots` reads all-idle while six agents are alive. The number to respect is
 * "agents alive", not "slots busy now". So this extension decides nothing on its
 * own: it asks the lease arbiter in the los daemon's request path (`llamacpp/los`),
 * one shared authority for every pane, every harness and every nightly run.
 * Read it by hand with `bin/subslots`.
 *
 * WHAT THIS DOES.
 *   - One lease for this session's own turn: claimed at `agent_start`, released at
 *     `agent_settled`. It never blocks a human. When the pool is FULL and the
 *     session runs on an arbiter-covered local model, the turn falls back to
 *     SLOT_GATE_CLOUD_FALLBACK (default `openrouter/auto`) instead of joining the
 *     llama.cpp queue; with the knob empty it runs anyway and llama.cpp queues.
 *     Subagents are still never sent to the cloud on their own (see decide).
 *   - One lease per LOCAL subagent, claimed before the `subagent` tool runs. The
 *     call waits silently while slots are taken; after ESCALATE_MS it is blocked
 *     with a message naming what to do instead. A blocked call starts nothing, so
 *     there is nothing to clean up.
 *   - `slot_status` and `slot_wait` tools, and a footer status with the budget.
 *
 * FAILS CLOSED (2026-12-02). A subagent starts only when a free slot is PROVEN.
 * Before that date the gate stayed out of the way when the arbiter did not answer.
 * The Mac has no arbiter, so a session on a 1-slot model started an async child on
 * the same model: parent and child shared one slot and the parent's stream went
 * silent for 10 minutes. Now, when the arbiter does not answer, and for every
 * llamacpp provider the arbiter does not cover (`llamacpp-remote`, ...), the
 * gate reads the llama.cpp router of the child's model itself (the DIRECT CHECK):
 *
 *   free = slots of the model - slots busy now - 1 if this session runs on the
 *          same model - children this session started there and that still run
 *
 * The sum counts a running child twice while its request is in flight. That is on
 * purpose: the error is always "one slot too few", never "one agent too many".
 * The direct check does not queue: with no free slot the call is blocked at once.
 * If the router cannot be read, the answer is 0 free. A blocked subagent never
 * stops work: the session does the task itself.
 * The direct check cannot see an agent of ANOTHER session that is between two
 * model calls. Only the arbiter sees those.
 *
 * WHICH MODEL A CHILD USES. The `model` of the call or of the task, else the
 * `model` in the frontmatter of the agent file (project, user, then pi-subagents
 * builtin), else the model of this session. A bare id counts as llamacpp.
 *
 * WHEN A CHILD IS DONE. `async` is ON by default in pi-subagents, so the result of
 * the tool call says nothing: an async call returns at once. The gate listens to
 * `subagent:async-started` and keeps the slots of that run until
 * `subagent:async-complete`, or until the runner process is gone. A call with no
 * async run is done when its result lands.
 *
 * WHAT IT DOES NOT DO.
 *   - Cloud children are not counted: any non-llamacpp provider model uses no
 *     local slot, so it is never gated.
 *   - A workflow is counted from the `agent` entries in its `args`. A script
 *     (`workflowScript`) picks its own fan-out: it counts as one child, plus one
 *     for each model of a llamacpp provider that its text names.
 *   - The parent holds its lease for the whole turn, including while a foreground
 *     child runs, even though it is not calling the model then. That is the price
 *     of a stable budget: with 4 slots and 1 headroom, a live session fans out to
 *     2 children (3 when its turn is not open).
 *
 * KNOBS (environment):
 *   SLOT_GATE_URL          arbiter base (default http://127.0.0.1:7080)
 *   SLOT_GATE_PROVIDERS    providers the arbiter covers (default llamacpp,llamacpp-auto)
 *   SLOT_GATE_ESCALATE_MS    silent wait before blocking the call (default 300000 = 5 min)
 *   SLOT_GATE_MAX_WAIT_MS    ceiling for slot_wait's seconds (default 900000)
 *   SLOT_GATE_CLOUD_FALLBACK model a full-pool session falls back to for the turn
 *                            (default openrouter/auto; "" disables the fallback)
 *   SLOT_GATE_OFF            1 disables the gate
 *
 * On the Arch box the arbiter must run, or every `llamacpp-auto` child is refused:
 *   systemctl --user restart los.service
 * Reaches a running pi only after a pi restart (extensions load at startup).
 */
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const BASE = (process.env.SLOT_GATE_URL ?? "http://127.0.0.1:7080").replace(/\/+$/, "");
const LOCAL = new Set(
	(process.env.SLOT_GATE_PROVIDERS ?? "llamacpp,llamacpp-auto")
		.split(",")
		.map((p) => p.trim().toLowerCase())
		.filter(Boolean),
);
const ESCALATE_MS = num(process.env.SLOT_GATE_ESCALATE_MS, 300_000);
const MAX_WAIT_MS = num(process.env.SLOT_GATE_MAX_WAIT_MS, 900_000);
/** Where a full-pool session goes instead of the llama.cpp queue. "" disables it. */
const CLOUD_FALLBACK = (process.env.SLOT_GATE_CLOUD_FALLBACK ?? "openrouter/auto").trim();
const LEASE_TTL_MS = 90_000; // keep in step with AUTOROUTER_SLOT_TTL_MS
const RENEW_MS = 30_000; // must stay well under the TTL
const PREGRANT_STALE_MS = 180_000; // a slot_wait grant nobody spends goes back after this

function num(value: string | undefined, dflt: number): number {
	const n = Number(value);
	return Number.isFinite(n) && n > 0 ? n : dflt;
}

const AGENT_DIR = process.env.PI_CODING_AGENT_DIR ?? join(homedir(), ".pi", "agent");
const GATED_PREFIX = "llamacpp"; // a provider with this prefix is a llama.cpp router with a fixed number of slots
const THINKING = /:(off|minimal|low|medium|high|xhigh|max)$/;
const MAX_COUNT = 64; // the spawn budget of pi-subagents; a larger `count` is a typo

/** A lease this session holds. */
type Lease = { token: string; kind: string; label: string; since: number };
/** One child of a `subagent` call. `token`: its arbiter lease. `key`: its router and model, from the direct check. */
type Child = { ref: string; token?: string; key?: string };
/** One `subagent` call that passed the gate. `runId`/`pid`: its async run, if it started one. */
type Call = { children: Child[]; runId?: string; pid?: number; done?: boolean };

const held = new Map<string, Lease>(); // everything this session holds, renewed on heartbeat
const pregrants: Lease[] = []; // granted by slot_wait, not yet spent on a child
const calls = new Map<string, Call>(); // subagent toolCallId -> the call, until its result lands
const runs = new Map<string, Call>(); // async run id -> the call, until the run completes

let renewTimer: ReturnType<typeof setInterval> | null = null;
let agentActive = false;
let parentToken: string | null = null;
let ui: any = null;
let hasUi = false;
let session: ExtensionContext | undefined; // the newest context, for the footer
let gate: Promise<unknown> = Promise.resolve(); // one `subagent` call passes the gate at a time

function clientTag(): string {
	return `pi:${process.pid}`;
}

function paneTag(): string | undefined {
	return process.env.HERDR_PANE_ID || undefined;
}

/** "llamacpp-auto/auto:high" -> "llamacpp-auto". A bare id is treated as llamacpp, which is the safe side. */
function providerOf(ref: string): string {
	return ref.includes("/") ? ref.split("/")[0].toLowerCase() : "llamacpp";
}

/** "llamacpp/Qwen3.8-27B:high" -> "Qwen3.8-27B". */
function idOf(ref: string): string {
	return ref.slice(ref.indexOf("/") + 1).replace(THINKING, "");
}

/** The child takes a slot of a llama.cpp router. */
function isGated(ref: string): boolean {
	const p = providerOf(ref);
	return p.startsWith(GATED_PREFIX) || LOCAL.has(p);
}

/** The arbiter hands out the slots of this provider. */
function isLocalRef(ref: string): boolean {
	return ref !== "" && LOCAL.has(providerOf(ref));
}

function modelRef(ctx: ExtensionContext | undefined): string {
	const m: any = (ctx as any)?.model;
	if (!m) return "";
	return m.provider && m.id ? `${m.provider}/${m.id}` : (m.id ?? "");
}

/** The `model` in the frontmatter of an agent file. The first file that exists decides, as in pi-subagents. */
function agentModel(name: unknown, cwd: string): string | undefined {
	if (typeof name !== "string" || !/^[\w.-]+$/.test(name)) return undefined;
	const dirs = [
		join(cwd, ".pi", "agents"),
		join(cwd, ".agents"),
		join(AGENT_DIR, "agents"),
		join(AGENT_DIR, "npm", "node_modules", "pi-subagents", "agents"),
	];
	for (const dir of dirs) {
		let text: string;
		try {
			text = readFileSync(join(dir, `${name}.md`), "utf8");
		} catch {
			continue;
		}
		const front = text.match(/^---\r?\n([\s\S]*?)\r?\n---/)?.[1] ?? "";
		return front.match(/^model:[ \t]*["']?([^"'\s#]+)/m)?.[1];
	}
	return undefined;
}

/** The model of each child this `subagent` call wants to run, llama.cpp ones only. */
function gatedChildren(input: any, ctx: ExtensionContext): string[] {
	if (!input || typeof input.action === "string") return []; // management: status, steer, guide, ...
	const cwd = typeof input.cwd === "string" ? input.cwd : ((ctx as any)?.cwd ?? process.cwd());
	const fallback = modelRef(ctx); // no model on the child and on its agent means it inherits this session
	const refs: string[] = [];
	const add = (node: any) => {
		if (node.machine) return; // runs on another computer
		const ref = node.model ?? input.model ?? agentModel(node.agent, cwd) ?? fallback;
		const count = Number.isInteger(node.count) && node.count > 0 ? Math.min(node.count, MAX_COUNT) : 1;
		for (let i = 0; i < count; i++) refs.push(String(ref));
	};
	// Every object with an `agent` is one child: parallel tasks, chain steps, nested groups.
	const walk = (node: any, depth: number) => {
		if (!node || typeof node !== "object" || depth > 8) return;
		if (!Array.isArray(node) && typeof node.agent === "string") add(node);
		for (const value of Object.values(node)) walk(value, depth + 1);
	};
	walk([input.args, input.tasks, input.chain], 0);
	const scripted = input.workflow || input.workflowScript || input.workflowScriptPath;
	if (typeof input.agent === "string") add(input);
	else if (scripted && !refs.length) add({}); // fan-out unknown: count 1
	if (typeof input.workflowScript === "string") {
		refs.push(...(input.workflowScript.match(/\bllamacpp[\w-]*\/[\w.:-]+/g) ?? []));
	}
	return refs.filter(isGated);
}

/** GET a JSON document. null: no answer, an error status, or not JSON. */
async function getJson(url: string, timeoutMs = 4_000): Promise<any | null> {
	try {
		const res = await fetch(url, { signal: AbortSignal.timeout(timeoutMs) });
		return res.ok ? await res.json() : null;
	} catch {
		return null;
	}
}

/** What the llama.cpp router says about one model. `key` names the router and the model. */
type RouterView = { key: string; model: string; total: number; busy: number };

/** Read the slots of a model from its router. A string is the reason why the slots are unknown. */
async function routerView(ref: string, ctx: ExtensionContext | undefined): Promise<RouterView | string> {
	const provider = providerOf(ref);
	const id = idOf(ref);
	const registry: any = (ctx as any)?.modelRegistry;
	let known: any;
	try {
		known = registry?.find(provider, id) ?? registry?.getAll().find((m: any) => String(m.provider).toLowerCase() === provider);
	} catch {
		known = undefined;
	}
	if (!known?.baseUrl) return `pi has no provider "${provider}", so its router is unknown`;
	const root = String(known.baseUrl).replace(/\/+$/, "").replace(/\/v1$/, "");
	const list = await getJson(`${root}/v1/models`);
	if (!Array.isArray(list?.data)) return `no answer from the llama.cpp router ${root}`;
	const card = list.data.find((m: any) => m?.id === id || (Array.isArray(m?.aliases) && m.aliases.includes(id)));
	if (!card) return `the llama.cpp router ${root} has no model ${id}`;
	const key = `${root}|${card.id}`;
	const state = card.status?.value; // a llama-server that is not a router has no status
	if (state === "unloaded") {
		const args: unknown[] = Array.isArray(card.status?.args) ? card.status.args : [];
		const at = args.indexOf("--parallel");
		const total = at >= 0 ? Number(args[at + 1]) : 1;
		return { key, model: card.id, total: Number.isInteger(total) && total > 0 ? total : 1, busy: 0 };
	}
	if (state !== undefined && state !== "loaded") return `the model ${card.id} is not ready: ${state}`;
	// `autoload=false`: without it the router can load a model only to answer this question.
	const slots = await getJson(`${root}/slots?model=${encodeURIComponent(card.id)}&autoload=false`);
	if (!Array.isArray(slots) || !slots.length) return `cannot read the slots of ${card.id} at ${root}`;
	return { key, model: card.id, total: slots.length, busy: slots.filter((slot: any) => slot?.is_processing).length };
}

/** Children this session started on this router and model, and that still run. */
function running(key: string): number {
	let n = 0;
	for (const call of [...calls.values(), ...runs.values()]) n += call.children.filter((c) => c.key === key).length;
	return n;
}

/** The direct count for one model: see FAILS CLOSED in the header. */
async function directView(ref: string, ctx: ExtensionContext | undefined) {
	const view = await routerView(ref, ctx);
	if (typeof view === "string") return view;
	const sessionRef = modelRef(ctx);
	const own = sessionRef && providerOf(sessionRef) === providerOf(ref) && idOf(sessionRef) === idOf(ref) ? 1 : 0;
	const children = running(view.key);
	return { ...view, own, children, free: Math.max(0, view.total - view.busy - own - children) };
}

function describeDirect(view: Exclude<Awaited<ReturnType<typeof directView>>, string>): string {
	return (
		`${view.model}: ${view.total} slots, ${view.busy} busy now, ${view.own} kept for this session, ` +
		`${view.children} used by subagents of this session, ${view.free} free`
	);
}

/**
 * The direct check. Returns null when every child has a proven free slot, and
 * then each child carries the key of its router and model. Otherwise returns the
 * text the model reads: it has to name a next action.
 */
async function directRefusal(children: Child[], ctx: ExtensionContext): Promise<string | null> {
	const keys = new Map<Child, string>();
	for (const ref of new Set(children.map((c) => c.ref))) {
		const mine = children.filter((c) => c.ref === ref);
		const view = await directView(ref, ctx);
		if (typeof view !== "string" && mine.length <= view.free) {
			for (const child of mine) keys.set(child, view.key);
			continue;
		}
		const never = typeof view !== "string" && view.total - view.own < mine.length;
		return [
			`No free llama.cpp slot for ${mine.length} subagent(s) on ${ref}. Nothing started.`,
			typeof view === "string" ? `A free slot cannot be confirmed: ${view}.` : `Status: ${describeDirect(view)}.`,
			never
				? "This model does not have that many slots, so the same call can never start."
				: "The slots can become free later: slot_status shows the count.",
			"Pick one of these. Do not repeat the same subagent call unchanged:",
			"1. Do the work in this session instead. This model is already loaded and answering you.",
			'2. Ask the user, then pass a non-llamacpp model (any cloud provider) to subagent: a cloud child uses no local slot.',
			"3. Ask for fewer subagents at a time.",
		].join("\n");
	}
	for (const [child, key] of keys) child.key = key;
	return null;
}

async function api(
	path: string,
	body?: Record<string, unknown>,
	timeoutMs = 8_000,
	signal?: AbortSignal,
): Promise<{ status: number; json: any } | null> {
	const ctl = new AbortController();
	const timer = setTimeout(() => ctl.abort(), timeoutMs);
	const abort = () => ctl.abort();
	signal?.addEventListener("abort", abort, { once: true });
	try {
		const res = await fetch(`${BASE}${path}`, {
			method: body ? "POST" : "GET",
			headers: body ? { "content-type": "application/json" } : undefined,
			body: body ? JSON.stringify(body) : undefined,
			signal: ctl.signal,
		});
		const text = await res.text();
		let json: any = null;
		try {
			json = text ? JSON.parse(text) : null;
		} catch {
			json = { raw: text };
		}
		return { status: res.status, json };
	} catch {
		return null; // router down, timeout, or Esc
	} finally {
		clearTimeout(timer);
		signal?.removeEventListener("abort", abort);
	}
}

function ask(kind: string, label: string) {
	return { client: clientTag(), pane: paneTag(), kind, label, ttl: LEASE_TTL_MS };
}

function remember(lease: Lease): Lease {
	held.set(lease.token, lease);
	return lease;
}

function forget(tokens: string[]): void {
	for (const t of tokens) held.delete(t);
	for (let i = pregrants.length - 1; i >= 0; i--) {
		if (tokens.includes(pregrants[i].token)) pregrants.splice(i, 1);
	}
}

async function release(tokens: string[]): Promise<void> {
	if (!tokens.length) return;
	forget(tokens);
	await api("/v1/slots/release", { token: tokens }, 5_000);
}

/** The children of this call are done: give their slots back. */
async function finish(call: Call): Promise<void> {
	const tokens = call.children.flatMap((c) => (c.token ? [c.token] : []));
	call.children = [];
	await release(tokens);
	refreshStatus();
}

async function readView(): Promise<any | null> {
	const res = await api("/v1/slots", undefined, 5_000);
	return res?.json ?? null;
}

/** One line the model can act on. `busy` is left out on purpose: an agent that holds
 *  a lease is also mid-request half the time, so counting both would read as if the
 *  pool were half as big as it is. The arbiter only adds busy when asked to. */
function describe(json: any): string {
	if (!json) return `no answer from the arbiter at ${BASE}`;
	if (!json.model) return "no chat model is loaded in the router, so there is nothing to lease";
	return (
		`${json.model}: ${json.total_slots} slots, ${json.leased} leased, ` +
		`${json.headroom} held back as headroom, ${json.free} free`
	);
}

function holderList(json: any): string {
	const h = Array.isArray(json?.holders) ? json.holders : [];
	if (!h.length) return "nobody";
	return h
		.slice(0, 8)
		.map((x: any) => `${x.client}${x.pane ? ` pane ${x.pane}` : ""} (${x.kind}, ${x.ttl_left_s}s left)`)
		.join("; ");
}

/** What the model reads when the wait ran out. It has to name a next action. */
function escalate(wanted: number, waitedMs: number, json: any): string {
	const waited = waitedMs >= 60_000 ? `${Math.max(1, Math.round(waitedMs / 60_000))} min` : `${Math.round(waitedMs / 1000)}s`;
	return [
		`No local llama.cpp slot for ${wanted} subagent(s) after ${waited}. Nothing started.`,
		`Status: ${describe(json)}. Slots held by: ${holderList(json)}.`,
		(json?.free ?? 0) > 0
			? "A slot is free now, so the pool changed while waiting: retry the call once."
			: "The pool is still full.",
		"Pick one of these. Do not repeat the same subagent call unchanged:",
		"1. slot_wait(seconds=600), then the same subagent call. slot_wait keeps the slot for you, so that call starts.",
		"2. Do the work in this session instead. This model is already loaded and answering you.",
		'3. Ask the user, then pass a non-llamacpp model (any cloud provider) to subagent: a cloud child uses no local slot.',
		"If several subagents were requested and only some fit, send them one at a time with slot_wait between them.",
	].join("\n");
}

function setStatus(text: string): void {
	if (!hasUi || !ui?.setStatus) return;
	try {
		ui.setStatus("llamacpp", text);
	} catch {
		/* print mode has no footer */
	}
}

/**
 * One arbiter lease per child. Waits while slots are taken, up to ESCALATE_MS.
 * `tokens`: every child has a lease. `refusal`: the wait ran out, nothing is held.
 * "absent": the arbiter gave no usable answer, nothing is held, the direct check decides.
 */
async function leaseAll(
	count: number,
	kind: string,
	ctx: ExtensionContext,
): Promise<{ tokens: string[] } | { refusal: string } | "absent"> {
	const signal: AbortSignal | undefined = (ctx as any)?.signal;
	const started = Date.now();
	const taken: string[] = [];
	for (let i = 0; i < count; i++) {
		const spare = pregrants.shift(); // a slot_wait grant pays for this child
		if (spare) {
			taken.push(spare.token);
			continue;
		}
		const left = started + ESCALATE_MS - Date.now();
		if (left <= 2_000) break;
		const label = `subagent ${i + 1}/${count}`;
		const res = await api("/v1/slots/wait", { ...ask(kind, label), deadline_ms: left }, left + 15_000, signal);
		if (res?.status === 200 && res.json?.lease?.token) {
			taken.push(remember({ token: res.json.lease.token, kind, label, since: Date.now() }).token);
			continue;
		}
		if (res?.status === 408) break; // out of patience for the rest of this call
		// Router down, Esc, no lease API (400/403/404), or no model loaded (503).
		await release(taken);
		return signal?.aborted ? { refusal: "Slot wait cancelled. No subagent started." } : "absent";
	}
	if (taken.length === count) return { tokens: taken };
	// Not every child fit. Read the picture BEFORE giving our own leases back.
	const json = await readView();
	await release(taken);
	if (signal?.aborted) return { refusal: "Slot wait cancelled. No subagent started." };
	return { refusal: escalate(count - taken.length, Date.now() - started, json) };
}

/** Decide one `subagent` call: undefined lets it start, a block starts nothing. */
async function decide(event: any, ctx: ExtensionContext) {
	const input = event.input ?? {};
	const children: Child[] = gatedChildren(input, ctx).map((ref) => ({ ref }));
	if (!children.length) return undefined; // management call, or every child runs in the cloud
	const block = (reason: string) => {
		refreshStatus();
		return { block: true, reason };
	};

	let direct = children.filter((c) => !isLocalRef(c.ref));
	const leased = children.filter((c) => isLocalRef(c.ref));
	if (leased.length) {
		const answer = await leaseAll(leased.length, input.async === false ? "worker" : "worker-async", ctx);
		if (answer === "absent") direct = children;
		else if ("refusal" in answer) return block(answer.refusal);
		else leased.forEach((child, i) => (child.token = answer.tokens[i]));
	}
	const refusal = direct.length ? await directRefusal(direct, ctx) : null;
	if (refusal) {
		await release(children.flatMap((c) => (c.token ? [c.token] : [])));
		return block(refusal);
	}
	calls.set(event.toolCallId, { children });
	refreshStatus();
	return undefined;
}

function alive(pid: number): boolean {
	try {
		process.kill(pid, 0);
		return true;
	} catch (error: any) {
		return error?.code === "EPERM";
	}
}

function refreshStatus(): void {
	void (async () => {
		const j = await readView();
		if (j && j.model !== undefined) {
			const note = j.free > 0 ? "" : j.waiters > 0 ? ` (queue: ${j.waiters})` : " (full)";
			const mine = held.size ? ` | this session ${held.size}` : "";
			setStatus(`${j.free}/${j.total_slots} slots free${note}${mine}`);
			return;
		}
		// No arbiter: show the direct count for the model of this session.
		const ref = modelRef(session);
		if (!ref || !isGated(ref)) return;
		const view = await directView(ref, session);
		setStatus(typeof view === "string" ? "slots unknown: no subagent" : `${view.free}/${view.total} slots free for subagents`);
	})().catch(() => {});
}

export default function llamacppSlotGate(pi: ExtensionAPI) {
	if (process.env.SLOT_GATE_OFF === "1") return;

	pi.on("session_start", async (_event, ctx) => {
		ui = (ctx as any)?.ui ?? null;
		hasUi = (ctx as any)?.hasUI !== false;
		session = ctx;
		forget([...held.keys()]);
		pregrants.length = 0;
		calls.clear();
		runs.clear();
		parentToken = null;
		agentActive = false;
		if (renewTimer) clearInterval(renewTimer);
		renewTimer = setInterval(() => void heartbeat(ctx).catch(() => {}), RENEW_MS);
		refreshStatus();
	});

	pi.on("session_shutdown", async () => {
		if (renewTimer) clearInterval(renewTimer);
		renewTimer = null;
		await release([...held.keys()]); // hand the slots back now, not in 90 s
	});

	// This session's turn needs a slot too: every model call it makes takes one.
	pi.on("agent_start", async (_event, ctx) => {
		agentActive = true;
		session = ctx;
		if (!isLocalRef(modelRef(ctx)) || parentToken) return;
		const res = await api("/v1/slots/claim", ask("session", "chat turn"), 8_000);
		if (!res) return; // never block a human on a helper
		if (res.status === 200 && res.json?.lease?.token) {
			parentToken = remember({ token: res.json.lease.token, kind: "session", label: "chat turn", since: Date.now() }).token;
		}
		// 409 = pool full, 503 = nothing loaded, other = no lease API: run anyway, llama.cpp queues us.
		refreshStatus();
	});

	// Full pool: run the turn on a cloud model instead of joining the llama.cpp queue.
	// before_agent_start fires before the run's first model request (the same hook
	// llamacpp-discover.ts swaps models in), so agent_start then sees a non-local
	// model and claims no lease. A switch is once per run: after it the session is
	// not on a local model, so the check below never fires again until the user
	// switches back with /model.
	pi.on("before_agent_start", async (_event, ctx) => {
		if (!CLOUD_FALLBACK) return;
		// A subagent child never picks a cloud model on its own: it keeps the local
		// queue (or was never started without a proven slot). Only top-level sessions fall back.
		if (process.env.PI_SUBAGENT_EXTENSION_BINDINGS) return;
		const ref = modelRef(ctx);
		if (!isLocalRef(ref)) return; // only arbiter-covered providers have a reliable free count
		const j = await readView();
		// No arbiter answer, nothing resident, or a free slot: run locally as before.
		if (!j || j.serving !== true || typeof j.free !== "number" || j.free > 0) return;
		const slash = CLOUD_FALLBACK.indexOf("/");
		const provider = slash > 0 ? CLOUD_FALLBACK.slice(0, slash) : "";
		const id = slash > 0 ? CLOUD_FALLBACK.slice(slash + 1) : CLOUD_FALLBACK;
		const target = provider ? (ctx as any)?.modelRegistry?.find(provider, id) : undefined;
		if (!target) {
			setStatus(`cloud fallback ${CLOUD_FALLBACK} is not in the catalog; staying on ${ref}, llama.cpp will queue`);
			return;
		}
		if (!(await pi.setModel(target))) {
			setStatus(`cloud fallback ${CLOUD_FALLBACK} has no auth; staying on ${ref}, llama.cpp will queue`);
			return;
		}
		(ctx as any)?.ui?.notify?.(
			`No free llama.cpp slot for ${ref}. ${describe(j)}. Running this turn on ${CLOUD_FALLBACK} instead; /model to switch back.`,
			"warning",
		);
		refreshStatus();
	});

	// Settle, not agent_end: pi can auto-retry and auto-compact after agent_end, and
	// those calls need the slot as much as the turn did.
	pi.on("agent_settled", async () => {
		agentActive = false;
		const mine = parentToken ? [parentToken] : [];
		parentToken = null;
		// The leases of async children stay: their run outlives the turn. See `runs`.
		// A call whose result never landed (the tool threw, Esc) is over now too.
		for (const [id, call] of calls) {
			calls.delete(id);
			if (call.runId && !call.done) runs.set(call.runId, call);
			else await finish(call);
		}
		if (mine.length) await release(mine);
		refreshStatus();
	});

	// Leaving the local model means this session should not hold local capacity.
	pi.on("model_select", async (_event, ctx) => {
		if (!parentToken || isLocalRef(modelRef(ctx))) return;
		const t = parentToken;
		parentToken = null;
		await release([t]);
		refreshStatus();
	});

	// One call at a time: two `subagent` calls of one message must not both read the same free slot.
	pi.on("tool_call", (event: any, ctx: ExtensionContext) => {
		if (event.toolName !== "subagent") return undefined;
		session = ctx;
		const answer = gate.then(() => decide(event, ctx));
		gate = answer.catch(() => {});
		// A bug in the gate must not start a child: the rule is "no proof, no subagent".
		return answer.catch((error) => ({ block: true, reason: `The slot gate failed (${error}). No subagent started. Do the work in this session.` }));
	});

	// An async run started inside a call that is still open: the run owns the slots of that call.
	pi.events.on("subagent:async-started", (data: any) => {
		const call = [...calls.values()].find((c) => !c.runId);
		if (!call || typeof data?.id !== "string") return;
		call.runId = data.id;
		call.pid = Number.isInteger(data.pid) ? data.pid : undefined;
	});

	pi.events.on("subagent:async-complete", (data: any) => {
		const id = typeof data?.runId === "string" ? data.runId : data?.id;
		const open = [...calls.values()].find((c) => c.runId === id);
		if (open) open.done = true; // faster than its own launch result
		const run = runs.get(id);
		if (!run) return;
		runs.delete(id);
		void finish(run).catch(() => {});
	});

	// A call with no async run is done when its result lands. An async run goes on.
	pi.on("tool_result", async (event: any) => {
		if (event.toolName !== "subagent") return;
		const call = calls.get(event.toolCallId);
		if (!call) return;
		calls.delete(event.toolCallId);
		if (call.runId && !call.done) runs.set(call.runId, call);
		else await finish(call);
	});

	pi.registerTool({
		name: "slot_status",
		label: "Slot status",
		description: [
			"Show the local llama.cpp slot budget: total slots, leased, headroom, free, and who holds them.",
			"Call it before a fan-out to decide how many subagents to start, or after one was blocked.",
		].join(" "),
		promptSnippet: "Check how many local llama.cpp slots are free before spawning subagents",
		promptGuidelines: [
			"Start no more local subagents at once than the number slot_status reports free; a child on a cloud model needs no local slot.",
			"If slot_status reports 0 free, do not retry in a loop: call slot_wait to queue, do the work in this session, or send the child to a cloud model.",
		],
		parameters: Type.Object({}),
		async execute(_toolCallId, _params, signal, _onUpdate, ctx) {
			const res = await api("/v1/slots", undefined, 5_000, signal);
			if (!res?.json) {
				const ref = modelRef(ctx);
				const view = isGated(ref) ? await directView(ref, ctx) : "this session does not run on a llama.cpp model";
				const text =
					typeof view === "string"
						? `A free slot cannot be confirmed: ${view}. Start no local subagent.`
						: `${describeDirect(view)}.\nRead from the llama.cpp router (no arbiter at ${BASE}). A subagent on another llamacpp model is counted when it is called.`;
				refreshStatus();
				return { content: [{ type: "text", text }] };
			}
			const j = res.json;
			const lines = [
				describe(j),
				`in flight right now: ${j.busy ?? 0} (informational, not part of the budget)`,
				`queue: ${j.waiters ?? 0} waiting`,
				`holders: ${holderList(j)}`,
				`this session holds ${held.size}${parentToken ? " (one is this turn)" : ""}${pregrants.length ? `, ${pregrants.length} reserved by slot_wait` : ""}`,
			];
			refreshStatus();
			return { content: [{ type: "text", text: lines.join("\n") }], details: { slots: j } };
		},
	});

	pi.registerTool({
		name: "slot_wait",
		label: "Wait for a slot",
		description: [
			"Wait for one local llama.cpp slot and keep it for the next subagent.",
			"Use it after a subagent was blocked because the pool was full: call slot_wait, then call subagent again — that call spends the grant.",
			"It starts nothing. It only reserves capacity so the next call can run.",
		].join(" "),
		promptSnippet: "Queue for the next free llama.cpp slot instead of retrying a blocked subagent",
		promptGuidelines: [
			"After slot_wait holds a slot, immediately make the subagent call you wanted: that call spends the grant. An unspent grant is released after 3 minutes.",
		],
		parameters: Type.Object({
			seconds: Type.Optional(
				Type.Number({ description: `How long to wait, 5..${Math.floor(MAX_WAIT_MS / 1000)} s (default 300)` }),
			),
		}),
		async execute(_toolCallId, params: any, signal, _onUpdate, _ctx) {
			const ms = Math.min(MAX_WAIT_MS, Math.max(5_000, (Number(params?.seconds) || 300) * 1000));
			const started = Date.now();
			const res = await api("/v1/slots/wait", { ...ask("worker-wait", "reserved for the next subagent"), deadline_ms: ms }, ms + 15_000, signal);
			if (!res) {
				const text = `No arbiter at ${BASE}, so there is no queue to wait in. slot_status shows the free slots. With 0 free, do the work in this session.`;
				return { content: [{ type: "text", text }], isError: true };
			}
			if (res.status === 200 && res.json?.lease?.token) {
				const lease = remember({ token: res.json.lease.token, kind: "worker-wait", label: "reserved for the next subagent", since: Date.now() });
				pregrants.push(lease);
				refreshStatus();
				return {
					content: [
						{
							type: "text",
							text:
								`Held a slot after ${Math.round((Date.now() - started) / 1000)}s. Call subagent now: the next local child spends this grant. ` +
								`It is given back unused after ${Math.floor(PREGRANT_STALE_MS / 1000)}s.`,
						},
					],
					details: { held: true },
				};
			}
			const j = res.json?.slots ?? null;
			refreshStatus();
			return {
				content: [
					{
						type: "text",
						text: [
							`Still no free slot after ${Math.round((Date.now() - started) / 1000)}s. ${describe(j)}.`,
							`Slots held by: ${holderList(j)}.`,
							"Do the work in this session, or send the child to a cloud model.",
						].join("\n"),
					},
				],
				isError: true,
			};
		},
	});
}

/** Keep this session's leases alive; drop what nobody spent or no longer needs. */
async function heartbeat(ctx: ExtensionContext): Promise<void> {
	session = ctx;
	for (let i = pregrants.length - 1; i >= 0; i--) {
		if (Date.now() - pregrants[i].since > PREGRANT_STALE_MS) {
			const [stale] = pregrants.splice(i, 1);
			await release([stale.token]);
		}
	}
	// A parent lease outliving the turn means agent_settled never fired (crashed
	// handler, print mode): give it back rather than hold capacity forever.
	if (parentToken && !agentActive && (ctx as any)?.isIdle?.() !== false) {
		const t = parentToken;
		parentToken = null;
		await release([t]);
	}
	// The backstop for a lost `subagent:async-complete`: no runner process, no child.
	for (const [id, run] of runs) {
		if (run.pid === undefined || alive(run.pid)) continue;
		runs.delete(id);
		await finish(run);
	}
	const tokens = [...held.keys()];
	if (!tokens.length) {
		refreshStatus();
		return;
	}
	const res = await api("/v1/slots/renew", { token: tokens, ttl: LEASE_TTL_MS }, 5_000);
	if (res?.status === 200) {
		// Leases the arbiter dropped (its restart, or a model swap) are gone for us.
		// It reports them by 8-char prefix, to keep tokens out of logs.
		for (const gone of res.json?.gone ?? []) {
			for (const token of [...held.keys()]) {
				if (!token.startsWith(gone)) continue;
				forget([token]);
				if (token === parentToken) parentToken = null;
			}
		}
	}
	refreshStatus();
}
