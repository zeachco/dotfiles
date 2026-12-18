// The routing policy: which model `auto` and the tier aliases resolve to,
// right now, and the card GET /v1/models serves for them.

import {
  UPSTREAM, FAST_MODEL, SWITCH_GIB, TIERS,
  LOAD_WAIT_MS, LOAD_POLL_MS,
  effectiveDefault, effectiveMain, isExcluded, tierMembers,
} from "./config.mjs";
import { HttpError, sleep } from "./core.mjs";
import { upstreamModels, freeGib, loadAvg, ctxOf, isChatCard, perSlotContext, requestLoad } from "./upstream.mjs";

/**
 * The routing decision WITHOUT side effects: what is resident and which model
 * `auto` would use right now. Never loads anything. The overrides file (los
 * menu) can set the default, exclude models from `auto`, and pull models out
 * of the tiers.
 */
export async function observe() {
  const models = await upstreamModels();
  const byId = new Map(models.map((m) => [m.id, m]));
  const candidates = models.filter((m) => {
    if (!isChatCard(m) || /^gemma-4-/i.test(m.id) || isExcluded(m.id)) return false;
    const s = m.status?.value;
    return s === "loaded" || s === "sleeping";
  });
  const main = effectiveMain();
  // Resident AND not auto-load-off: an excluded model is never picked, even
  // when it is the resident main.
  const resident = (id) => {
    const s = byId.get(id)?.status?.value;
    return (s === "loaded" || s === "sleeping") && !isExcluded(id);
  };
  const free = freeGib();
  const report = {
    upstream: UPSTREAM,
    candidates: candidates.map((c) => ({ id: c.id, status: c.status?.value, ctx: ctxOf(c) || null })),
    free_gib: free === undefined ? null : +free.toFixed(1),
    loadavg: loadAvg(),
  };

  if (resident(main) && resident(FAST_MODEL)) {
    const useMain = free === undefined || free >= SWITCH_GIB;
    const target = useMain ? main : FAST_MODEL;
    return { ...report, target, card: byId.get(target),
      reason: `both mains resident; free GTT ${free === undefined ? "?" : `${free.toFixed(0)} GiB`}` +
        ` ${useMain ? ">=" : "<"} ${SWITCH_GIB} GiB -> ${target}` };
  }
  if (resident(main)) return { ...report, target: main, card: byId.get(main), reason: `${main} resident` };
  if (resident(FAST_MODEL)) return { ...report, target: FAST_MODEL, card: byId.get(FAST_MODEL), reason: `${FAST_MODEL} resident` };
  if (candidates.length > 0) {
    const best = candidates.reduce((a, b) => (ctxOf(b) >= ctxOf(a) ? b : a));
    return { ...report, target: best.id, card: best, reason: `no main resident; largest context among ${candidates.length} resident` };
  }
  const def = effectiveDefault();
  return { ...report, target: def, card: byId.get(def) ?? null, reason: `nothing resident; next request loads ${def}` };
}

/**
 * The routing decision WITH the last-resort side effect: when nothing is
 * resident, load the effective default (the overrides file wins over env) on
 * the router and wait for it.
 * Throws HttpError(503) when the load does not come up in time.
 */
export async function route() {
  const def = effectiveDefault();
  const obs = await observe();
  if (obs.candidates.length > 0) return obs;
  await requestLoad(def);
  const deadline = Date.now() + LOAD_WAIT_MS;
  while (Date.now() < deadline) {
    await sleep(LOAD_POLL_MS);
    const models = await upstreamModels(true);
    const card = models.find((m) => m.id === def);
    const s = card?.status?.value;
    if (s === "loaded" || s === "sleeping") {
      return { ...obs, target: def, card, reason: `nothing resident; loaded ${def}` };
    }
    if (s === "failed") {
      throw new HttpError(503, `${def} failed to load on the router; check: los load ${def}`);
    }
  }
  throw new HttpError(503, `timed out waiting for ${def} to load; check: los load ${def}`);
}

/**
 * One tier's decision, without side effects: the first member (preference order)
 * the router reports resident. `target` is null when none is; `missing` then lists
 * the members the router knows but has not loaded, `unknown` the ones it lacks.
 * Models removed from auto-lama (the overrides' `unlisted`) are not members.
 */
export async function observeTier(alias) {
  const ids = tierMembers(alias);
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
export function tierEmptyError(d) {
  const load = d.missing.map((id) => `los load ${id}`).join("  |  ");
  const parts = [`${d.alias}: no model of this tier is loaded.`];
  if (d.missing.length > 0) parts.push(`Available but not loaded: ${d.missing.join(", ")}. Load one: ${load}`);
  else parts.push("None of its models exist on the router.");
  if (d.unknown.length > 0) parts.push(`Not on the router: ${d.unknown.join(", ")}.`);
  const err = new HttpError(503, parts.join(" "));
  err.code = "tier_empty";
  return err;
}

/** The router-shaped card GET /v1/models serves, mirroring the current target. */
export function autoCard(decision, id = "auto") {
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
      config: { default: effectiveDefault(), main: effectiveMain(), fast: FAST_MODEL, switch_gib: SWITCH_GIB },
    },
  };
}