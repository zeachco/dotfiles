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
 * own: it asks the lease arbiter in the auto router (`llamacpp/shared/autorouter.mjs`),
 * one shared authority for every pane, every harness and every nightly run.
 * Read it by hand with `bin/subslots`.
 *
 * WHAT THIS DOES.
 *   - One lease for this session's own turn: claimed at `agent_start`, released at
 *     `agent_settled`. It never blocks a human: if the pool is full the session
 *     runs anyway and llama.cpp queues the request.
 *   - One lease per LOCAL subagent, claimed before the `subagent` tool runs. The
 *     call waits silently while slots are taken; after ESCALATE_MS it is blocked
 *     with a message naming what to do instead. A blocked call starts nothing, so
 *     there is nothing to clean up.
 *   - `slot_status` and `slot_wait` tools, and a footer status with the budget.
 *
 * WHAT IT DOES NOT DO.
 *   - Cloud children are not counted: `model: "openai-codex/gpt-5.6-luna"` uses no
 *     local slot, so it is never gated.
 *   - A scripted workflow (`workflow: true`, a path, or a name) is counted as one
 *     child, because the script picks its own fan-out. `{ workflow: "parallel",
 *     args: { tasks: [...] } }` is counted per task.
 *   - A child started with `async: true` has no result boundary to release on. Its
 *     lease is renewed while this turn is open, then dropped without release at
 *     settle, so it lapses within one TTL. Errors land on the safe side: a slot
 *     may stay reserved a minute too long, never two agents too many.
 *   - The parent holds its lease for the whole turn, including while a foreground
 *     child runs, even though it is not calling the model then. That is the price
 *     of a stable budget: with 4 slots and 1 headroom, a live session fans out to
 *     2 children (3 when its turn is not open).
 *
 * FAILS OPEN. If the router does not answer the lease API, this extension stays
 * out of the way (one notify). A broken helper must never stop work.
 *
 * KNOBS (environment):
 *   SLOT_GATE_URL          arbiter base (default http://127.0.0.1:7080)
 *   SLOT_GATE_PROVIDERS    providers treated as local (default llamacpp,llamacpp-auto)
 *   SLOT_GATE_ESCALATE_MS  silent wait before blocking the call (default 300000 = 5 min)
 *   SLOT_GATE_MAX_WAIT_MS  ceiling for slot_wait's seconds (default 900000)
 *   SLOT_GATE_OFF          1 disables the gate
 *
 * Needs the arbiter side, so restart the router first:
 *   systemctl --user restart llama-autorouter.service
 * Reaches a running pi only after a pi restart (extensions load at startup).
 */
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

const BASE = (process.env.SLOT_GATE_URL ?? "http://127.0.0.1:7080").replace(/\/+$/, "");
const LOCAL = new Set(
	(process.env.SLOT_GATE_PROVIDERS ?? "llamacpp,llamacpp-auto")
		.split(",")
		.map((p) => p.trim().toLowerCase())
		.filter(Boolean),
);
const ESCALATE_MS = num(process.env.SLOT_GATE_ESCALATE_MS, 300_000);
const MAX_WAIT_MS = num(process.env.SLOT_GATE_MAX_WAIT_MS, 900_000);
const LEASE_TTL_MS = 90_000; // keep in step with AUTOROUTER_SLOT_TTL_MS
const RENEW_MS = 30_000; // must stay well under the TTL
const PREGRANT_STALE_MS = 180_000; // a slot_wait grant nobody spends goes back after this

function num(value: string | undefined, dflt: number): number {
	const n = Number(value);
	return Number.isFinite(n) && n > 0 ? n : dflt;
}

/** A lease this session holds. */
type Lease = { token: string; kind: string; label: string; since: number };

const held = new Map<string, Lease>(); // everything this session holds, renewed on heartbeat
const pregrants: Lease[] = []; // granted by slot_wait, not yet spent on a child
const pendingByCall = new Map<string, string[]>(); // subagent toolCallId -> its child leases
const asyncLeases: string[] = []; // children with no result boundary

let renewTimer: ReturnType<typeof setInterval> | null = null;
let warned = false;
let agentActive = false;
let parentToken: string | null = null;
let ui: any = null;
let hasUi = false;

function clientTag(): string {
	return `pi:${process.pid}`;
}

function paneTag(): string | undefined {
	return process.env.HERDR_PANE_ID || undefined;
}

/** "llamacpp-auto/auto" -> "llamacpp-auto". A bare id is treated as local, which is the safe side. */
function providerOf(ref: unknown): string {
	if (typeof ref !== "string" || !ref) return "";
	return ref.includes("/") ? ref.split("/")[0].toLowerCase() : "llamacpp";
}

function isLocalRef(ref: unknown): boolean {
	const p = providerOf(ref);
	return p !== "" && LOCAL.has(p);
}

function modelRef(ctx: ExtensionContext | undefined): string {
	const m: any = (ctx as any)?.model;
	if (!m) return "";
	return m.provider && m.id ? `${m.provider}/${m.id}` : (m.id ?? "");
}

/** The models this `subagent` call wants to run, local ones only. */
function localChildren(input: any, ctx: ExtensionContext): string[] {
	if (!input || typeof input.action === "string") return []; // management: status, steer, guide, ...
	const fallback = modelRef(ctx); // no model on the child means it inherits this session
	const refs: string[] = [];
	if (input.workflow && input.workflow !== "parallel") refs.push(input.model ?? fallback); // scripted: fan-out unknown, count 1
	else {
		const raw = input.args?.tasks ?? input.tasks;
		if (Array.isArray(raw)) for (const t of raw) refs.push(t?.model ?? input.model ?? fallback);
		else if (input.agent || input.task) refs.push(input.model ?? fallback);
	}
	return refs.filter(isLocalRef);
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
	for (let i = asyncLeases.length - 1; i >= 0; i--) {
		if (tokens.includes(asyncLeases[i])) asyncLeases.splice(i, 1);
	}
}

async function release(tokens: string[]): Promise<void> {
	if (!tokens.length) return;
	forget(tokens);
	await api("/v1/slots/release", { token: tokens }, 5_000);
}

/** Give up leases without handing the slots back: the arbiter expires them by TTL. */
function abandon(tokens: string[]): void {
	forget(tokens);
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
		'3. Pass model "openai-codex/gpt-5.6-luna" (or any provider that is not llamacpp) to subagent: a cloud child uses no local slot.',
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

function notify(text: string): void {
	try {
		ui?.notify?.(text, "warning");
	} catch {
		/* no UI */
	}
}

function warnOnce(): void {
	if (warned) return;
	warned = true;
	notify(
		`llamacpp-slot-gate: no lease API at ${BASE}, so subagents are not capped. Fix: systemctl --user restart llama-autorouter.service`,
	);
}

function refreshStatus(): void {
	void (async () => {
		const j = await readView();
		if (!j || j.model === undefined) return;
		const note = j.free > 0 ? "" : j.waiters > 0 ? ` (queue: ${j.waiters})` : " (full)";
		const mine = held.size ? ` | this session ${held.size}` : "";
		setStatus(`${j.free}/${j.total_slots} slots free${note}${mine}`);
	})().catch(() => {});
}

export default function llamacppSlotGate(pi: ExtensionAPI) {
	if (process.env.SLOT_GATE_OFF === "1") return;

	pi.on("session_start", async (_event, ctx) => {
		ui = (ctx as any)?.ui ?? null;
		hasUi = (ctx as any)?.hasUI !== false;
		forget([...held.keys()]);
		pregrants.length = 0;
		pendingByCall.clear();
		asyncLeases.length = 0;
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
		if (!isLocalRef(modelRef(ctx)) || parentToken) return;
		const res = await api("/v1/slots/claim", ask("session", "chat turn"), 8_000);
		if (!res) return; // never block a human on a helper
		if (res.status === 200 && res.json?.lease?.token) {
			parentToken = remember({ token: res.json.lease.token, kind: "session", label: "chat turn", since: Date.now() }).token;
		} else if (res.status !== 409 && res.status !== 503) {
			// 409 = pool full, 503 = nothing loaded: run anyway, llama.cpp queues us.
			warnOnce();
		}
		refreshStatus();
	});

	// Settle, not agent_end: pi can auto-retry and auto-compact after agent_end, and
	// those calls need the slot as much as the turn did.
	pi.on("agent_settled", async () => {
		agentActive = false;
		const mine = parentToken ? [parentToken] : [];
		parentToken = null;
		// Async children have no result boundary: stop renewing them and let the TTL
		// expire them, instead of freeing a slot a child may still be using.
		const orphaned = [...asyncLeases];
		asyncLeases.length = 0;
		abandon(orphaned);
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

	pi.on("tool_call", async (event: any, ctx: ExtensionContext) => {
		if (event.toolName !== "subagent") return undefined;
		const input = event.input ?? {};
		const children = localChildren(input, ctx);
		if (!children.length) return undefined; // management call, or every child runs in the cloud

		const isAsync = input.async === true;
		const started = Date.now();
		const taken: string[] = [];

		for (let i = 0; i < children.length; i++) {
			const spare = pregrants.shift(); // a slot_wait grant pays for this child
			if (spare) {
				taken.push(spare.token);
				continue;
			}
			const left = started + ESCALATE_MS - Date.now();
			if (left <= 2_000) break;
			const res = await api(
				"/v1/slots/wait",
				{ ...ask(isAsync ? "worker-async" : "worker", `subagent ${i + 1}/${children.length}`), deadline_ms: left },
				left + 15_000,
				(ctx as any)?.signal,
			);
			if (!res) {
				// Router down, or the user pressed Esc. Fail open: never lose work here.
				await release(taken);
				if (!(ctx as any)?.signal?.aborted) warnOnce();
				return undefined;
			}
			if (res.status === 200 && res.json?.lease?.token) {
				const lease = remember({ token: res.json.lease.token, kind: isAsync ? "worker-async" : "worker", label: `subagent ${i + 1}/${children.length}`, since: Date.now() });
				taken.push(lease.token);
				if (isAsync) asyncLeases.push(lease.token);
				continue;
			}
			if (res.status === 408) break; // out of patience for the rest of this call
			// No lease API (400/403/404) or router trouble: fail open.
			await release(taken);
			warnOnce();
			return undefined;
		}

		if (taken.length === children.length) {
			if (!isAsync) pendingByCall.set(event.toolCallId, taken);
			refreshStatus();
			return undefined;
		}

		// Not every child fit. Read the picture BEFORE giving our own leases back.
		const json = await readView();
		await release(taken);
		refreshStatus();
		if ((ctx as any)?.signal?.aborted) {
			return { block: true, reason: "Slot wait cancelled. No subagent started." };
		}
		return { block: true, reason: escalate(children.length - taken.length, Date.now() - started, json) };
	});

	// A foreground child is done when its result lands.
	pi.on("tool_result", async (event: any) => {
		if (event.toolName !== "subagent") return;
		const tokens = pendingByCall.get(event.toolCallId);
		if (!tokens) return;
		pendingByCall.delete(event.toolCallId);
		await release(tokens);
		refreshStatus();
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
		async execute(_toolCallId, _params, signal, _onUpdate, _ctx) {
			const res = await api("/v1/slots", undefined, 5_000, signal);
			if (!res?.json) {
				warnOnce();
				return { content: [{ type: "text", text: `No answer from the arbiter at ${BASE}.` }] };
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
				warnOnce();
				return { content: [{ type: "text", text: `No answer from the arbiter at ${BASE}; nothing to wait for.` }] };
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
