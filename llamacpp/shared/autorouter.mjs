#!/usr/bin/env node
/**
 * autorouter -- a dynamic model alias in front of the local llama.cpp router.
 *
 * The llama.cpp router (:7070, see ../archlinux/README.md) serves concrete model
 * ids and REFUSES a request for a model that is not resident (--no-models-autoload).
 * Every harness client (pi, opencode) must therefore track which model is loaded
 * and re-resolve after a swap or an evict. This proxy adds one virtual model,
 * `auto`, that resolves at request time to a model the box can actually serve right
 * now, so a client points at ONE endpoint and reads the routed model's live stats
 * (context window, modalities, reasoning) from GET /v1/models:
 *
 *   harness --(model: "auto")--> autorouter :7080 --(model: <target>)--> router :7070
 *
 * The `auto` card in GET /v1/models MIRRORS the router's own card shape for the
 * current target (status.value + status.args + architecture + context_length), so
 * bin/llamacpp-sync and pi's llamacpp-discover extension consume it unchanged:
 * they derive the per-slot context from status.args and the input modalities from
 * architecture, and the extension's self-heal (load-on-404) works through it too.
 *
 * Routing policy (observe() / route()):
 *   1. a candidate is a chat model the router reports `loaded` or `sleeping`
 *      (a sleeping child wakes on the next request; gemma-4 router models are
 *      excluded, they are not served to clients);
 *   2. both mains candidates -> FREE GTT MEMORY picks:
 *      free >= AUTOROUTER_SWITCH_GIB -> AUTOROUTER_MAIN, else AUTOROUTER_FAST;
 *   3. exactly one main resident -> that one;
 *   4. only other models resident -> the one with the largest context;
 *   5. nothing resident -> load AUTOROUTER_DEFAULT on the router and wait for it.
 *
 * Everything else is a transparent proxy: a concrete router model id in the
 * request's `model` field forwards unchanged, and any other path
 * (POST /models/load, /props, ...) passes through untouched. For `auto`
 * requests the response's `model` is rewritten back to `auto` (JSON and SSE
 * alike), and the routed target goes in the `x-autorouter-target` response
 * header, so a client attributes tokens, usage and errors to the alias.
 *
 * Endpoints:
 *   GET  /v1/models      the single `auto` card (router-shaped) + its routing block
 *   GET  /v1/routing     the live decision: candidates, free GTT, loadavg, reason
 *   GET  /v1/slots       who holds a slot lease right now, and how many are free
 *   POST /v1/slots/claim {client,kind,ttl?,token?,pane?} -> one lease, or 409 no_free_slot
 *   POST /v1/slots/renew   {token:[...],ttl?} -> heartbeat a batch of leases
 *   POST /v1/slots/release {token|[token,...]} -> give the lease(s) back now
 *   POST /v1/slots/wait  {client,kind,deadline_ms?} -> claim, waiting for capacity (the queue)
 *   GET  /health         liveness, plus whether the upstream router answers
 *   POST /models/load    {model: "auto"} -> ensure a candidate (loads the default
 *                        when none); any other id forwards to the router
 *   POST /v1/chat/completions, /v1/completions -> routed (see policy)
 *   *    anything else  -> raw pass-through
 *
 * Slot leases (see the `arbiter` section): one llama.cpp instance serves
 * --parallel N requests, so N agents is all this box can run at once, no
 * matter how many pi sessions or panes exist. A slot is busy only while an
 * HTTP request is in flight, so /slots alone cannot answer "can I start another
 * agent?" -- between calls every agent runs tools and all slots read idle. The
 * arbiter therefore hands out LEASES: one per agent, renewed by a heartbeat,
 * expiring by itself when that agent's process dies.
 *
 *   free = total_slots - active_leases - headroom
 *
 * `headroom` is capacity no agent may ever lease. It is subtracted here, so
 * every client honours it without knowing it exists: compaction and a manual
 * `los` chat still get a slot when every agent is busy.
 *
 * Config (env, all optional -- the unit file sets them):
 *   AUTOROUTER_HOST        127.0.0.1       # loopback only; the router stays LAN-facing
 *   AUTOROUTER_PORT        7080
 *   AUTOROUTER_UPSTREAM    http://127.0.0.1:7070
 *   AUTOROUTER_DEFAULT     Qwen4-35B-A3B-Q4_K_M   # loaded when nothing is resident
 *   AUTOROUTER_MAIN        Qwen4-35B-A3B-Q4_K_M   # preferred while memory is free
 *   AUTOROUTER_FAST        Qwen4-35B-A3B-Q4_K_M   # preferred under memory pressure
 *   AUTOROUTER_SWITCH_GIB  48                    # free GTT at which MAIN wins
 *   AUTOROUTER_SLOT_HEADROOM 1                   # slots no agent may lease
 *   AUTOROUTER_SLOT_TTL_MS   90000               # a lease nobody renews for this
 *                                                # long is dead and its slot is back
 *   AUTOROUTER_SLOT_ACCOUNT  lease              # `lease` (default) or `lease+busy`,
 *                                                # which also counts raw busy slots
 *
 * No dependencies: node:http + global fetch only. One log line per request on
 * stderr (the journal picks it up).
 */

import http from "node:http";
import { randomUUID } from "node:crypto";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { Readable, Transform } from "node:stream";

const HOST = process.env.AUTOROUTER_HOST || "127.0.0.1";
const PORT = Number(process.env.AUTOROUTER_PORT || 7080);
const UPSTREAM = (process.env.AUTOROUTER_UPSTREAM || "http://127.0.0.1:7070").replace(/\/+$/, "");
const UPSTREAM_TIMEOUT_MS = 2000; // how long a probe of the real router may take before we call it down
const DEFAULT_MODEL = process.env.AUTOROUTER_DEFAULT || "Qwen4-35B-A3B-Q4_K_M";
const MAIN_MODEL = process.env.AUTOROUTER_MAIN || "Qwen4-35B-A3B-Q4_K_M";
const FAST_MODEL = process.env.AUTOROUTER_FAST || "Qwen4-35B-A3B-Q4_K_M";
const SWITCH_GIB = Number(process.env.AUTOROUTER_SWITCH_GIB || 48);

// Tier aliases: `auto-<tier>` resolves to the first model of the tier that is resident.
// A tier never loads anything: with no resident member the request fails and the
// message names the members to load. AUTOROUTER_TIER_<NAME>="a,b,c" (preference order)
// replaces the default list of that tier; an empty value removes the tier.
const TIERS = (() => {
  const tiers = {
    small: ["gemma-4-E2B-it-GGUF"],
    fast: ["GLM-4.7-Flash-UD-Q4_K_XL", "Qwen4-35B-A3B-Q4_K_M"],
    smart: ["Qwen4-35B-A3B-Q4_K_M", "Qwen4-35B-A3B-Q8_0", "DeepSeek-V4-Flash-chat-v2"],
  };
  for (const [key, value] of Object.entries(process.env)) {
    const m = /^AUTOROUTER_TIER_([A-Z0-9_]+)$/.exec(key);
    if (!m) continue;
    const name = m[1].toLowerCase().replace(/_/g, "-");
    const ids = (value || "").split(",").map((x) => x.trim()).filter(Boolean);
    if (ids.length > 0) tiers[name] = ids;
    else delete tiers[name];
  }
  return Object.fromEntries(Object.entries(tiers).map(([name, ids]) => [`auto-${name}`, ids]));
})();

const GIB = 1 << 30;
const MODELS_CACHE_MS = 3000; // router state changes slowly; do not hit it per request
const LOAD_WAIT_MS = 120_000;
const LOAD_POLL_MS = 2000;
const REQUEST_TIMEOUT_MS = 35 * 60_000; // the router's own -to is 3600

// ---------------------------------------------------------------------------
// upstream state

/** @type {{at: number, value: Array<object>}} */
let modelsCache = { at: 0, value: [] };

async function upstreamModels(force = false) {
  const now = Date.now();
  if (!force && modelsCache.value.length > 0 && now - modelsCache.at < MODELS_CACHE_MS) {
    return modelsCache.value;
  }
  const res = await fetch(`${UPSTREAM}/v1/models`, { signal: AbortSignal.timeout(5000) });
  if (!res.ok) throw new Error(`upstream /v1/models HTTP ${res.status}`);
  const payload = await res.json();
  const value = (payload.data || []).filter((m) => m && typeof m.id === "string");
  modelsCache = { at: Date.now(), value };
  return value;
}

/** Free GTT memory in GiB (amdgpu sysfs), or undefined when unreadable. */
function freeGib() {
  const drm = "/sys/class/drm";
  if (!existsSync(drm)) return undefined;
  for (const card of readdirSync(drm)) {
    const base = join(drm, card, "device");
    try {
      const total = Number(readFileSync(join(base, "mem_info_gtt_total"), "utf8").trim());
      const used = Number(readFileSync(join(base, "mem_info_gtt_used"), "utf8").trim());
      if (total > 0) return (total - used) / GIB;
    } catch {
      // not a card with GTT stats; try the next
    }
  }
  return undefined;
}

function loadAvg() {
  try {
    return readFileSync("/proc/loadavg", "utf8").trim().split(/\s+/).slice(0, 3).join(" ");
  } catch {
    return null;
  }
}

/**
 * The context one conversation actually gets, not the pool size -- the same
 * rule as per_slot_context in bin/llamacpp-sync and perSlotContext in pi's
 * llamacpp-discover extension, so all three consumers agree on a card:
 *   --ctx-size, capped by --kv-unified-per-slot, then (without --kv-unified)
 *   split across the --parallel children.
 */
/** The value of one flag in a router args array, `--flag value` or `--flag=value`. */
function argValue(args, flag) {
  if (!Array.isArray(args)) return undefined;
  const idx = args.findIndex((a) => typeof a === "string" && (a === flag || a.startsWith(flag + "=")));
  if (idx < 0) return undefined;
  const a = args[idx];
  return a.includes("=") ? a.slice(a.indexOf("=") + 1) : idx + 1 < args.length ? args[idx + 1] : undefined;
}

function perSlotContext(args) {
  if (!Array.isArray(args)) return undefined;
  const find = (flag) => argValue(args, flag);
  const asInt = (v) => (typeof v === "string" && /^\d+$/.test(v) ? Number(v) : undefined);
  let ctx = asInt(find("--ctx-size"));
  if (ctx === undefined) return undefined;
  const cap = asInt(find("--kv-unified-per-slot"));
  if (cap) ctx = Math.min(ctx, cap);
  if (args.includes("--kv-unified") || args.includes("-kvu")) return ctx;
  const n = asInt(find("--parallel")) ?? asInt(find("-np"));
  return n ? Math.max(1, Math.floor(ctx / n)) : ctx;
}

function ctxOf(card) {
  return perSlotContext(card?.status?.args) ?? card?.context_length ?? 0;
}

function isChatCard(card) {
  const out = card?.architecture?.output_modalities;
  return Array.isArray(out) && !out.includes("decisions");
}

/** Ask the router to load a model. Non-2xx is NOT an error: an already-loading
 *  or already-resident model still ends up loaded; the caller polls. */
async function requestLoad(id) {
  try {
    const res = await fetch(`${UPSTREAM}/models/load`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ model: id }),
      signal: AbortSignal.timeout(10_000),
    });
    await res.text().catch(() => {});
  } catch (err) {
    log("load", id, `request failed: ${err.message}`);
  }
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

class HttpError extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

/**
 * The routing decision WITHOUT side effects: what is resident and which model
 * `auto` would use right now. Never loads anything.
 */
async function observe() {
  const models = await upstreamModels();
  const byId = new Map(models.map((m) => [m.id, m]));
  const candidates = models.filter((m) => {
    if (!isChatCard(m) || /^gemma-4-/i.test(m.id)) return false;
    const s = m.status?.value;
    return s === "loaded" || s === "sleeping";
  });
  const resident = (id) => {
    const s = byId.get(id)?.status?.value;
    return s === "loaded" || s === "sleeping";
  };
  const free = freeGib();
  const report = {
    upstream: UPSTREAM,
    candidates: candidates.map((c) => ({ id: c.id, status: c.status?.value, ctx: ctxOf(c) || null })),
    free_gib: free === undefined ? null : +free.toFixed(1),
    loadavg: loadAvg(),
  };

  if (resident(MAIN_MODEL) && resident(FAST_MODEL)) {
    const useMain = free === undefined || free >= SWITCH_GIB;
    const target = useMain ? MAIN_MODEL : FAST_MODEL;
    return { ...report, target, card: byId.get(target),
      reason: `both mains resident; free GTT ${free === undefined ? "?" : `${free.toFixed(0)} GiB`}` +
        ` ${useMain ? ">=" : "<"} ${SWITCH_GIB} GiB -> ${target}` };
  }
  if (resident(MAIN_MODEL)) return { ...report, target: MAIN_MODEL, card: byId.get(MAIN_MODEL), reason: `${MAIN_MODEL} resident` };
  if (resident(FAST_MODEL)) return { ...report, target: FAST_MODEL, card: byId.get(FAST_MODEL), reason: `${FAST_MODEL} resident` };
  if (candidates.length > 0) {
    const best = candidates.reduce((a, b) => (ctxOf(b) >= ctxOf(a) ? b : a));
    return { ...report, target: best.id, card: best, reason: `no main resident; largest context among ${candidates.length} resident` };
  }
  return { ...report, target: DEFAULT_MODEL, card: byId.get(DEFAULT_MODEL) ?? null, reason: `nothing resident; next request loads ${DEFAULT_MODEL}` };
}

/**
 * The routing decision WITH the last-resort side effect: when nothing is
 * resident, load AUTOROUTER_DEFAULT on the router and wait for it.
 * Throws HttpError(503) when the load does not come up in time.
 */
async function route() {
  const obs = await observe();
  if (obs.candidates.length > 0) return obs;
  await requestLoad(DEFAULT_MODEL);
  const deadline = Date.now() + LOAD_WAIT_MS;
  while (Date.now() < deadline) {
    await sleep(LOAD_POLL_MS);
    const models = await upstreamModels(true);
    const card = models.find((m) => m.id === DEFAULT_MODEL);
    const s = card?.status?.value;
    if (s === "loaded" || s === "sleeping") {
      return { ...obs, target: DEFAULT_MODEL, card, reason: `nothing resident; loaded ${DEFAULT_MODEL}` };
    }
    if (s === "failed") {
      throw new HttpError(503, `${DEFAULT_MODEL} failed to load on the router; check: los-load ${DEFAULT_MODEL}`);
    }
  }
  throw new HttpError(503, `timed out waiting for ${DEFAULT_MODEL} to load; check: los-load ${DEFAULT_MODEL}`);
}

/**
 * One tier's decision, without side effects: the first member (preference order)
 * the router reports resident. `target` is null when none is; `missing` then lists
 * the members the router knows but has not loaded, `unknown` the ones it lacks.
 */
async function observeTier(alias) {
  const ids = TIERS[alias];
  const models = await upstreamModels();
  const byId = new Map(models.map((m) => [m.id, m]));
  const state = (id) => byId.get(id)?.status?.value;
  const resident = ids.filter((id) => state(id) === "loaded" || state(id) === "sleeping");
  const target = resident[0] ?? null;
  return {
    alias,
    target,
    card: target ? byId.get(target) : null,
    resident,
    missing: ids.filter((id) => byId.has(id) && !resident.includes(id)),
    unknown: ids.filter((id) => !byId.has(id)),
    reason: target ? `${alias}: ${target} resident` : `${alias}: no member resident`,
  };
}

/** The 503 for a tier with nothing resident: names what to load by hand. */
function tierEmptyError(d) {
  const load = d.missing.map((id) => `los-load ${id}`).join("  |  ");
  const parts = [`${d.alias}: no model of this tier is loaded.`];
  if (d.missing.length > 0) parts.push(`Available but not loaded: ${d.missing.join(", ")}. Load one: ${load}`);
  else parts.push("None of its models exist on the router.");
  if (d.unknown.length > 0) parts.push(`Not on the router: ${d.unknown.join(", ")}.`);
  const err = new HttpError(503, parts.join(" "));
  err.code = "tier_empty";
  return err;
}

/** The router-shaped card GET /v1/models serves, mirroring the current target. */
function autoCard(decision, id = "auto") {
  const card = decision.card;
  const status = card?.status?.value ?? "unloaded";
  return {
    id,
    name: id === "auto" ? `Auto Router (${UPSTREAM})` : `Auto Router ${id.slice(5)} tier (${decision.resident?.length ?? 0}/${TIERS[id]?.length ?? 0} loaded)`,
    aliases: [],
    tags: ["autorouter"],
    object: "model",
    owned_by: "autorouter",
    created: Math.floor(Date.now() / 1000),
    status: { value: status, args: card?.status?.args ?? [], preset: card?.status?.preset ?? "" },
    architecture: card?.architecture ?? { input_modalities: ["text"], output_modalities: ["text"] },
    context_length: perSlotContext(card?.status?.args) ?? card?.context_length ?? null,
    routing: {
      target: decision.target,
      reason: decision.reason,
      free_gib: decision.free_gib,
      loadavg: decision.loadavg,
      candidates: decision.candidates,
      config: { default: DEFAULT_MODEL, main: MAIN_MODEL, fast: FAST_MODEL, switch_gib: SWITCH_GIB },
    },
  };
}

// ---------------------------------------------------------------------------
// arbiter: slot leases on the model `auto` serves right now
//
// A lease is NOT a llama.cpp slot reservation -- llama.cpp keeps its own queue
// and never rejects. A lease is the arbiter's promise that at most
// (total - headroom) AGENTS are alive against this instance at once, so no
// client has to guess how many panes, sessions or nightly jobs are running.
// The client renews it on a heartbeat; a dead process stops renewing, and its
// slot is back within one TTL.

const SLOT_HEADROOM = Math.max(0, Number(process.env.AUTOROUTER_SLOT_HEADROOM ?? 1));
const LEASE_MIN_TTL_MS = 15_000; // floor for a client-asked TTL; below it we use the default
const LEASE_TTL_MS = Math.max(LEASE_MIN_TTL_MS, Number(process.env.AUTOROUTER_SLOT_TTL_MS ?? 90_000));
const LEASE_MAX_TTL_MS = 600_000;
const SLOTS_ACCOUNT = process.env.AUTOROUTER_SLOT_ACCOUNT === "lease+busy" ? "lease+busy" : "lease";
const SLOTS_STATE_CACHE_MS = 1_000;
const SLOTS_POLL_MS = 500;
const MAX_LEASES = 32;
const TOKEN_DISPLAY_LEN = 8; // token prefix shown in /v1/slots output and gone lists

/** token -> {token, client, pane, kind, model, at, expires} */
const leases = new Map();
let waiters = 0;

/** The llama.cpp child's own port, read out of the router's args for `card`. */
function childPort(args) {
  const v = argValue(args, "--port") ?? argValue(args, "-p");
  return /^\d+$/.test(String(v ?? "")) ? Number(v) : undefined;
}

/** How many requests one instance serves side by side (`--parallel`). */
function totalSlots(args) {
  const v = Number(argValue(args, "--parallel") ?? argValue(args, "-np"));
  return Number.isInteger(v) && v > 0 ? v : 1;
}

let slotsStateCache = { at: 0, key: "", busy: undefined };

/**
 * How many of the instance's slots are mid-request right now.
 *
 * Ask the ROUTER (`GET /slots?model=`), never the child port: since llama.cpp
 * e182fdad4 a router child answers 403 to any request carrying Origin /
 * Sec-Fetch-*, and Node's fetch always sends `sec-fetch-mode: cors`. Only a
 * `loaded` card is worth asking -- reading a sleeping model's slots would wake
 * it and take GPU memory for nothing.
 */
async function busySlots(modelId, loaded) {
  if (!modelId || !loaded) return undefined;
  const now = Date.now();
  if (slotsStateCache.key === modelId && now - slotsStateCache.at < SLOTS_STATE_CACHE_MS) return slotsStateCache.busy;
  let busy;
  try {
    const res = await fetch(`${UPSTREAM}/slots?model=${encodeURIComponent(modelId)}`, { signal: AbortSignal.timeout(UPSTREAM_TIMEOUT_MS) });
    if (res.ok) {
      const arr = await res.json();
      if (Array.isArray(arr)) {
        // llama.cpp renamed the field: older builds say state:"idle", this one
        // says is_processing:false. Accept either.
        busy = arr.filter((s) => (typeof s?.state === "string" ? s.state !== "idle" : Boolean(s?.is_processing))).length;
      }
    }
  } catch {
    // router busy or the instance is going away; a null busy is display-only
  }
  slotsStateCache = { at: Date.now(), key: modelId, busy };
  return busy;
}

/** Drop leases that expired, and leases taken against a model that no longer serves. */
function liveLeases(model) {
  const now = Date.now();
  for (const [token, lease] of leases) {
    if (lease.expires <= now || (model && lease.model !== model)) leases.delete(token);
  }
  return [...leases.values()];
}

function publicLease(lease) {
  return {
    token: lease.token,
    model: lease.model,
    client: lease.client,
    kind: lease.kind,
    pane: lease.pane,
    acquired_at: new Date(lease.at).toISOString(),
    expires_at: new Date(lease.expires).toISOString(),
    ttl_left_s: Math.max(0, Math.round((lease.expires - Date.now()) / 1000)),
  };
}

/** The whole picture: capacity, holders, and what is still free. */
async function slotsView() {
  const decision = await observe();
  const card = decision.card;
  const port = childPort(card?.status?.args);
  const total = totalSlots(card?.status?.args);
  const busy = await busySlots(card?.id, card?.status?.value === "loaded");
  const held = liveLeases(card?.id);
  const leased = held.length;
  // `busy` overlaps the leases -- a leased agent's in-flight request IS one of
  // those busy slots, so counting both bills the parent twice. The default
  // counts leases only; `lease+busy` takes the larger of the two, which is
  // conservative (it notices unleased clients) without ever double-counting.
  const used = SLOTS_ACCOUNT === "lease+busy" ? Math.max(leased, busy ?? 0) : leased;
  const now = Date.now();
  return {
    model: card?.id ?? null,
    serving: Boolean(card),
    port: port ?? null,
    total_slots: total,
    busy: busy ?? null,
    leased,
    headroom: SLOT_HEADROOM,
    account: SLOTS_ACCOUNT,
    state: card?.status?.value ?? null,
    free: card ? Math.max(0, total - used - SLOT_HEADROOM) : 0,
    waiters,
    holders: held.map((l) => ({
      token: l.token.slice(0, TOKEN_DISPLAY_LEN),
      client: l.client,
      pane: l.pane,
      kind: l.kind,
      held_s: Math.round((now - l.at) / 1000),
      ttl_left_s: Math.round((l.expires - now) / 1000),
    })),
  };
}

function noFreeSlot(view) {
  const err = new HttpError(
    409,
    `no free slot: ${view.model} has ${view.total_slots} slots, ${view.leased} leased, ` +
      `${view.headroom} held back as headroom`,
  );
  err.code = "no_free_slot";
  err.view = view;
  return err;
}

/**
 * Take (or renew) one lease. Node is single-threaded, so nothing can claim the
 * same slot between the read above and the leases.set() below.
 */
async function claimLease(body) {
  const client = typeof body?.client === "string" && body.client.trim() ? body.client.trim().slice(0, 64) : "unknown";
  const kind = typeof body?.kind === "string" && body.kind.trim() ? body.kind.trim().slice(0, 32) : "agent";
  const pane = typeof body?.pane === "string" && body.pane.trim() ? body.pane.trim().slice(0, 32) : null;
  const asked = Number(body?.ttl);
  const ttl = Number.isFinite(asked) && asked >= LEASE_MIN_TTL_MS && asked <= LEASE_MAX_TTL_MS ? asked : LEASE_TTL_MS;
  const now = Date.now();

  const token = typeof body?.token === "string" ? body.token : null;
  if (token && leases.has(token)) {
    const lease = leases.get(token);
    lease.expires = now + ttl;
    lease.client = client;
    lease.kind = kind;
    lease.pane = pane;
    return { granted: true, renewed: true, lease: publicLease(lease), view: await slotsView() };
  }

  const view = await slotsView();
  if (!view.serving) {
    const err = new HttpError(503, `no resident chat model to lease from; the next request loads ${view.model ?? "the default"}`);
    err.code = "not_serving";
    err.view = view;
    throw err;
  }
  if (view.free < 1) throw noFreeSlot(view);
  if (leases.size >= MAX_LEASES) throw new HttpError(503, `too many leases outstanding (${leases.size})`);

  const lease = { token: randomUUID(), client, pane, kind, model: view.model, at: now, expires: now + ttl };
  leases.set(lease.token, lease);
  log("lease", "claim", `${client}${pane ? `@${pane}` : ""} ${kind} ${view.model} free=${view.free - 1}`);
  return { granted: true, renewed: false, lease: publicLease(lease), view: await slotsView() };
}

/**
 * Renew a batch of leases in one request, so a client holding four of them does
 * not send four heartbeats every 30s. An EXPIRED token is not revived: its slot
 * may have been handed to someone else in the meantime. It comes back in `gone`
 * and the client has to claim again.
 */
async function renewLeases(body) {
  const tokens = Array.isArray(body?.token) ? body.token : [body?.token];
  const asked = Number(body?.ttl);
  const ttl = Number.isFinite(asked) && asked >= LEASE_MIN_TTL_MS && asked <= LEASE_MAX_TTL_MS ? asked : LEASE_TTL_MS;
  const now = Date.now();
  const renewed = [];
  const gone = [];
  for (const raw of tokens) {
    const token = String(raw ?? "");
    const lease = leases.get(token);
    if (!lease) {
      gone.push(token.slice(0, TOKEN_DISPLAY_LEN));
      continue;
    }
    if (lease.expires <= now) {
      leases.delete(token);
      gone.push(token.slice(0, TOKEN_DISPLAY_LEN));
      continue;
    }
    lease.expires = now + ttl;
    renewed.push(publicLease(lease));
  }
  return { renewed: renewed.length, gone, view: await slotsView() };
}

/** The queue: hold the connection open, then hand out the lease that frees up. */
async function waitForLease(req, body) {
  const asked = Number(body?.deadline_ms);
  const deadline = Number.isFinite(asked) ? Math.min(Math.max(asked, 1_000), 15 * 60_000) : 300_000;
  const started = Date.now();
  let closed = false;
  req.on("close", () => { closed = true; });
  waiters += 1;
  try {
    for (;;) {
      if (closed) return null;
      try {
        return await claimLease(body);
      } catch (err) {
        if (!(err instanceof HttpError) || err.code !== "no_free_slot") throw err;
      }
      if (Date.now() - started >= deadline) {
        const view = await slotsView();
        const err = new HttpError(
          408,
          `no free slot after ${Math.round((Date.now() - started) / 1000)}s: ${view.model} has ` +
            `${view.total_slots} slots, ${view.leased} leased, ${view.headroom} headroom`,
        );
        err.code = "wait_timeout";
        err.view = view;
        throw err;
      }
      await sleep(SLOTS_POLL_MS);
    }
  } finally {
    waiters -= 1;
  }
}

// ---------------------------------------------------------------------------
// http plumbing

function readBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let size = 0;
    req.on("data", (c) => {
      size += c.length;
      if (size > 256 * 1024 * 1024) {
        reject(new HttpError(413, "request body too large"));
        req.destroy();
        return;
      }
      chunks.push(c);
    });
    req.on("end", () => resolve(Buffer.concat(chunks)));
    req.on("error", reject);
  });
}

function json(res, status, obj) {
  const body = JSON.stringify(obj);
  res.writeHead(status, { "content-type": "application/json", "content-length": Buffer.byteLength(body) });
  res.end(body);
}

function fail(res, err) {
  if (res.headersSent) { res.end(); return; }
  json(res, err.status || 502, { error: { message: err.message, type: "auto_router_error", ...(err.code ? { code: err.code } : {}) } });
}

/** The error shape above, plus the live slot view a client needs to explain itself. */
function jsonSlotsError(res, err) {
  json(res, err.status || 502, {
    error: { message: err.message, type: "auto_router_error", code: err.code ?? "error" },
    slots: err.view ?? null,
  });
}

async function parseJsonBody(req) {
  const raw = (await readBody(req)).toString("utf8");
  if (!raw.trim()) return {};
  try {
    return JSON.parse(raw);
  } catch {
    throw new HttpError(400, "request body is not JSON");
  }
}

function log(method, path, extra) {
  console.error(`auto-router ${method} ${path} ${extra}`.trimEnd());
}

/** Rewrite the `model` field of one SSE line (non-data lines pass through). */
function rewriteSseLine(line, alias) {
  if (!line.startsWith("data:")) return line;
  const payload = line.slice(5).trimStart();
  if (payload === "[DONE]") return line;
  try {
    const obj = JSON.parse(payload);
    if (obj && typeof obj === "object") {
      obj.model = alias;
      return "data: " + JSON.stringify(obj);
    }
  } catch {
    // not JSON (should not happen); pass the line through untouched
  }
  return line;
}

/** Pipe an upstream body into `res`, rewriting `model` in SSE data lines when `alias` is set. */
function pipeUpstream(res, upstream, alias) {
  if (alias) {
    const t = new Transform({
      transform(chunk, _enc, cb) {
        try {
          this.buf += chunk.toString("utf8");
          let idx;
          while ((idx = this.buf.indexOf("\n")) >= 0) {
            const line = this.buf.slice(0, idx);
            this.buf = this.buf.slice(idx + 1);
            this.push(rewriteSseLine(line, alias) + "\n");
          }
        } catch (err) {
          cb(err);
          return;
        }
        cb();
      },
      flush(cb) {
        try {
          if (this.buf.length > 0) {
            this.push(rewriteSseLine(this.buf, alias));
            this.buf = "";
          }
        } catch (err) {
          cb(err);
          return;
        }
        cb();
      },
    });
    t.buf = "";
    Readable.fromWeb(upstream.body).pipe(t).pipe(res);
    res.on("close", () => upstream.body?.cancel().catch(() => {}));
    return;
  }
  Readable.fromWeb(upstream.body).pipe(res);
}

/**
 * @param {null | {alias: string, target: string}} rewrite
 *   alias  -- value written into the response's `model` field ("auto")
 *   target -- the model that actually answered (response header, logs)
 */
async function forward(req, res, path, body, rewrite) {
  const upstream = await fetch(`${UPSTREAM}${path}`, {
    method: req.method,
    headers: {
      "content-type": req.headers["content-type"] || "application/json",
      accept: req.headers["accept"] || "application/json",
      ...(req.headers["authorization"] ? { authorization: req.headers["authorization"] } : {}),
    },
    body: body === undefined ? undefined : body,
    signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
  });
  res.writeHead(upstream.status, {
    "content-type": upstream.headers.get("content-type") || "application/octet-stream",
    ...(rewrite ? { "x-autorouter-target": rewrite.target } : {}),
  });
  // alias: null means "header only, leave the body alone" (concrete passthrough)
  if (rewrite?.alias && /text\/event-stream/i.test(upstream.headers.get("content-type") || "")) {
    pipeUpstream(res, upstream, rewrite.alias);
    return;
  }
  if (rewrite?.alias && upstream.status === 200) {
    // non-stream JSON: rewrite the model field once
    const text = await upstream.text();
    try {
      const obj = JSON.parse(text);
      if (obj && typeof obj === "object" && !Array.isArray(obj)) obj.model = rewrite.alias;
      res.end(JSON.stringify(obj));
      return;
    } catch {
      res.end(text);
      return;
    }
  }
  if (upstream.body) {
    Readable.fromWeb(upstream.body).pipe(res);
  } else {
    res.end();
  }
}

// ---------------------------------------------------------------------------
// endpoints

const server = http.createServer(async (req, res) => {
  const started = Date.now();
  const url = new URL(req.url, `http://${HOST}:${PORT}`);
  const path = url.pathname;
  const done = (extra) => log(req.method, path, `${extra} ${res.statusCode} ${Date.now() - started}ms`);

  try {
    // ---- the alias card -----------------------------------------------------
    if (req.method === "GET" && (path === "/v1/models" || path === "/models")) {
      let decision;
      try {
        decision = await observe();
      } catch (err) {
        log(req.method, path, `upstream down: ${err.message} 502`);
        return json(res, 502, { error: { message: `auto router: upstream ${UPSTREAM} unreachable (${err.message})`, type: "auto_router_error" } });
      }
      const tierCards = [];
      for (const alias of Object.keys(TIERS)) {
        const t = await observeTier(alias);
        tierCards.push({ ...autoCard(t, alias), routing: { target: t.target, reason: t.reason, members: TIERS[alias], resident: t.resident, missing: t.missing } });
      }
      json(res, 200, { object: "list", data: [autoCard(decision), ...tierCards] });
      return done(`target=${decision.target}`);
    }

    // ---- the live decision ----------------------------------------------------
    if (req.method === "GET" && (path === "/v1/routing" || path === "/routing")) {
      const decision = await observe();
      const tiers = {};
      for (const alias of Object.keys(TIERS)) {
        const { card, ...t } = await observeTier(alias);
        tiers[alias] = t;
      }
      json(res, 200, { ...decision, tiers, config: { default: DEFAULT_MODEL, main: MAIN_MODEL, fast: FAST_MODEL, switch_gib: SWITCH_GIB, tiers: TIERS } });
      return done(`target=${decision.target}`);
    }

    // ---- liveness ---------------------------------------------------------------
    if (req.method === "GET" && path === "/health") {
      const up = await fetch(`${UPSTREAM}/health`, { signal: AbortSignal.timeout(UPSTREAM_TIMEOUT_MS) }).then((r) => r.ok).catch(() => false);
      return json(res, up ? 200 : 503, { status: up ? "ok" : "degraded", upstream: UPSTREAM, upstream_healthy: up });
    }

    // ---- the slot arbiter --------------------------------------------------------
    // Read-only first: `GET /v1/slots` is what bin/subslots and the status bar show.
    if (req.method === "GET" && (path === "/v1/slots" || path === "/slots")) {
      const view = await slotsView();
      json(res, 200, view);
      return done(`model=${view.model} free=${view.free} leased=${view.leased} busy=${view.busy ?? "?"}/${view.total_slots}`);
    }

    if (req.method === "POST" && (path === "/v1/slots/claim" || path === "/slots/claim")) {
      const body = await parseJsonBody(req);
      try {
        const out = await claimLease(body);
        json(res, 200, out);
        return done(`granted client=${out.lease.client} kind=${out.lease.kind} renewed=${out.renewed} free=${out.view.free}`);
      } catch (err) {
        if (err instanceof HttpError && err.view) {
          jsonSlotsError(res, err);
          return done(`${err.code} client=${body?.client ?? "?"}`);
        }
        throw err;
      }
    }

    if (req.method === "POST" && (path === "/v1/slots/renew" || path === "/slots/renew")) {
      const body = await parseJsonBody(req);
      const out = await renewLeases(body);
      json(res, 200, out);
      return done(`renew=${out.renewed} gone=${out.gone.length} free=${out.view.free}`);
    }

    if (req.method === "POST" && (path === "/v1/slots/release" || path === "/slots/release")) {
      const body = await parseJsonBody(req);
      // One token or a batch: a client finishing a fan-out releases all of them
      // in one request. An unknown token is reported, not fatal to the rest.
      const tokens = Array.isArray(body?.token) ? body.token.map(String) : [String(body?.token ?? "")];
      const gone = [];
      let first = null;
      for (const token of tokens) {
        const lease = leases.get(token);
        if (!lease) {
          gone.push(token.slice(0, TOKEN_DISPLAY_LEN));
          continue;
        }
        first ??= lease;
        leases.delete(token);
        log("lease", "release", `${lease.client}${lease.pane ? `@${lease.pane}` : ""} ${lease.kind} ${lease.model}`);
      }
      if (!first) {
        json(res, 404, { error: { message: "unknown or already expired lease token", type: "auto_router_error", code: "no_lease" }, gone });
        return done("release unknown token");
      }
      const view = await slotsView();
      json(res, 200, { released: tokens.length - gone.length, gone, view });
      return done(`released client=${first.client} gone=${gone.length} free=${view.free}`);
    }

    if (req.method === "POST" && (path === "/v1/slots/wait" || path === "/slots/wait")) {
      const body = await parseJsonBody(req);
      try {
        const out = await waitForLease(req, body);
        if (!out) return done(`waiter left client=${body?.client ?? "?"} after ${Date.now() - started}ms`);
        json(res, 200, out);
        return done(`granted after ${Date.now() - started}ms client=${out.lease.client} kind=${out.lease.kind}`);
      } catch (err) {
        if (err instanceof HttpError && err.view) {
          jsonSlotsError(res, err);
          return done(`${err.code} after ${Date.now() - started}ms client=${body?.client ?? "?"}`);
        }
        throw err;
      }
    }

    // ---- model load (the harness self-heal calls this) --------------------------
    if (req.method === "POST" && path === "/models/load") {
      const raw = await readBody(req);
      let parsed = {};
      try { parsed = JSON.parse(raw.toString("utf8") || "{}"); } catch { /* keep {} */ }
      const id = typeof parsed.model === "string" ? parsed.model : "auto";
      if (id !== "auto" && !TIERS[id]) {
        // concrete model: pure pass-through to the router
        await forward(req, res, "/models/load", raw.toString("utf8"), { alias: null, target: id });
        return done(`model=${id}`);
      }
      if (TIERS[id]) {
        // a tier never loads: resident -> ok, else name the members to load by hand
        const t = await observeTier(id);
        if (!t.target) throw tierEmptyError(t);
        return json(res, 200, { model: t.target, status: t.card?.status?.value ?? "loaded", action: "already-resident", reason: t.reason });
      }
      const decision = await observe();
      if (decision.candidates.length > 0) {
        return json(res, 200, { model: decision.target, status: decision.card?.status?.value ?? "loaded", action: "already-resident", reason: decision.reason });
      }
      await requestLoad(DEFAULT_MODEL);
      log("load", "auto", `loading ${DEFAULT_MODEL} 202`);
      return json(res, 202, { model: DEFAULT_MODEL, status: "loading", action: "load-requested" });
    }

    // ---- generation: route `auto`, pass concrete ids through --------------------
    if (req.method === "POST" && (path === "/v1/chat/completions" || path === "/v1/completions")) {
      const raw = await readBody(req);
      let parsed;
      try {
        parsed = JSON.parse(raw.toString("utf8"));
      } catch {
        return json(res, 400, { error: { message: "request body is not JSON", type: "invalid_request_error" } });
      }
      const alias = typeof parsed.model === "string" ? parsed.model : null;
      if (alias === "auto") {
        const decision = await route();
        parsed.model = decision.target;
        await forward(req, res, path, JSON.stringify(parsed), { alias: "auto", target: decision.target });
        return done(`model=auto->${decision.target}`);
      }
      if (alias && TIERS[alias]) {
        const t = await observeTier(alias);
        if (!t.target) throw tierEmptyError(t);
        parsed.model = t.target;
        await forward(req, res, path, JSON.stringify(parsed), { alias, target: t.target });
        return done(`model=${alias}->${t.target}`);
      }
      const models = await upstreamModels();
      if (!models.some((m) => m.id === alias)) {
        return json(res, 404, {
          error: {
            message: `unknown model '${alias}'; the auto router serves 'auto' plus every model of ${UPSTREAM}`,
            type: "invalid_request_error",
          },
        });
      }
      await forward(req, res, path, raw.toString("utf8"), { alias: null, target: alias });
      return done(`model=${alias} passthrough`);
    }

    // ---- everything else: raw pass-through ---------------------------------------
    const raw = await readBody(req);
    await forward(req, res, path, raw.length > 0 ? raw.toString("utf8") : undefined, null);
    return done("passthrough");
  } catch (err) {
    log(req.method, path, `error: ${err.message}`);
    return fail(res, err);
  }
});

server.listen(PORT, HOST, async () => {
  console.error(
    `auto-router listening on http://${HOST}:${PORT} (upstream ${UPSTREAM}; ` +
    `default=${DEFAULT_MODEL} main=${MAIN_MODEL} fast=${FAST_MODEL} switch=${SWITCH_GIB} GiB)`
  );
  try {
    const up = await fetch(`${UPSTREAM}/health`, { signal: AbortSignal.timeout(UPSTREAM_TIMEOUT_MS) }).then((r) => r.ok).catch(() => false);
    console.error(`auto-router upstream ${UPSTREAM} ${up ? "healthy" : "NOT reachable (it may still be starting)"}`);
  } catch {
    console.error("auto-router upstream health check failed");
  }
});
