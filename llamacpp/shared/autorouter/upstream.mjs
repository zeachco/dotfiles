// Upstream state: the llama.cpp router's model cards (cached), the box's free
// GTT memory, loadavg, and the card-shape helpers the routing policy needs.

import { existsSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { UPSTREAM, GIB, MODELS_CACHE_MS } from "./config.mjs";
import { log } from "./core.mjs";

/** @type {{at: number, value: Array<object>}} */
let modelsCache = { at: 0, value: [] };

export async function upstreamModels(force = false) {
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
export function freeGib() {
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

export function loadAvg() {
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
export function argValue(args, flag) {
  if (!Array.isArray(args)) return undefined;
  const idx = args.findIndex((a) => typeof a === "string" && (a === flag || a.startsWith(flag + "=")));
  if (idx < 0) return undefined;
  const a = args[idx];
  return a.includes("=") ? a.slice(a.indexOf("=") + 1) : idx + 1 < args.length ? args[idx + 1] : undefined;
}

export function perSlotContext(args) {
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

export function ctxOf(card) {
  return perSlotContext(card?.status?.args) ?? card?.context_length ?? 0;
}

export function isChatCard(card) {
  const out = card?.architecture?.output_modalities;
  return Array.isArray(out) && !out.includes("decisions");
}

/** Ask the router to load a model. Non-2xx is NOT an error: an already-loading
 *  or already-resident model still ends up loaded; the caller polls. */
export async function requestLoad(id) {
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
