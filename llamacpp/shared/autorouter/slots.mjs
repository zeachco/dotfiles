// arbiter: slot leases on the model `auto` serves right now
//
// A lease is NOT a llama.cpp slot reservation -- llama.cpp keeps its own queue
// and never rejects. A lease is the arbiter's promise that at most
// (total - headroom) AGENTS are alive against this instance at once, so no
// client has to guess how many panes, sessions or nightly jobs are running.
// The client renews it on a heartbeat; a dead process stops renewing, and its
// slot is back within one TTL.

import { randomUUID } from "node:crypto";
import {
  UPSTREAM, UPSTREAM_TIMEOUT_MS,
  SLOT_HEADROOM, LEASE_MIN_TTL_MS, LEASE_TTL_MS, LEASE_MAX_TTL_MS,
  SLOTS_ACCOUNT, SLOTS_STATE_CACHE_MS, SLOTS_POLL_MS, MAX_LEASES, TOKEN_DISPLAY_LEN,
} from "./config.mjs";
import { HttpError, sleep, log } from "./core.mjs";
import { argValue } from "./upstream.mjs";
import { observe } from "./routing.mjs";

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
export async function slotsView() {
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

/** A client-asked TTL inside [MIN, MAX], else the default. */
function resolveTtl(asked) {
  const v = Number(asked);
  return Number.isFinite(v) && v >= LEASE_MIN_TTL_MS && v <= LEASE_MAX_TTL_MS ? v : LEASE_TTL_MS;
}

/**
 * Take (or renew) one lease. Node is single-threaded, so nothing can claim the
 * same slot between the read above and the leases.set() below.
 */
export async function claimLease(body) {
  const client = typeof body?.client === "string" && body.client.trim() ? body.client.trim().slice(0, 64) : "unknown";
  const kind = typeof body?.kind === "string" && body.kind.trim() ? body.kind.trim().slice(0, 32) : "agent";
  const pane = typeof body?.pane === "string" && body.pane.trim() ? body.pane.trim().slice(0, 32) : null;
  const ttl = resolveTtl(body?.ttl);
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
export async function renewLeases(body) {
  const tokens = Array.isArray(body?.token) ? body.token : [body?.token];
  const ttl = resolveTtl(body?.ttl);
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

/**
 * Release one token or a batch: a client finishing a fan-out releases all of
 * them in one request. An unknown token is reported in `gone`, not fatal to
 * the rest. Returns null when NO token was known (the caller answers 404).
 */
export async function releaseLeases(body) {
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
  if (!first) return { released: 0, gone, first: null };
  return { released: tokens.length - gone.length, gone, first };
}

/** The queue: hold the connection open, then hand out the lease that frees up. */
export async function waitForLease(req, body) {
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