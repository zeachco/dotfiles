// autorouter config: every env knob in one place, read once at startup, plus
// the overrides file the los TUI writes at runtime (see below). The unit files
// (llama-autorouter.service, com.zeachco.llama-autorouter) set the env; see
// the header of ../autorouter.mjs for the full list.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";

export const HOST = process.env.AUTOROUTER_HOST || "127.0.0.1";
export const PORT = Number(process.env.AUTOROUTER_PORT || 7080);
export const UPSTREAM = (process.env.AUTOROUTER_UPSTREAM || "http://127.0.0.1:7070").replace(/\/+$/, "");
export const UPSTREAM_TIMEOUT_MS = 2000; // how long a probe of the real router may take before we call it down
export const DEFAULT_MODEL = process.env.AUTOROUTER_DEFAULT || "Qwen4-35B-A3B-Q4_K_M";
export const MAIN_MODEL = process.env.AUTOROUTER_MAIN || "Qwen4-35B-A3B-Q4_K_M";
export const FAST_MODEL = process.env.AUTOROUTER_FAST || "Qwen4-35B-A3B-Q4_K_M";
export const SWITCH_GIB = Number(process.env.AUTOROUTER_SWITCH_GIB || 48);

// Tier aliases: `auto-<tier>` resolves to the first model of the tier that is resident.
// A tier never loads anything: with no resident member the request fails and the
// message names the members to load. AUTOROUTER_TIER_<NAME>="a,b,c" (preference order)
// replaces the default list of that tier; an empty value removes the tier.
export const TIERS = (() => {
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

// --- overrides file (written by the los TUI) -------------------------------------
// $AUTOROUTER_OVERRIDES, else $XDG_CONFIG_HOME/autorouter/overrides.json -- the
// same path rule los uses (config::autorouter_overrides in llamacpp/los):
//
//   { "default":  "<model id>",    what `auto` loads when nothing is resident
//                                  AND prefers while it is resident: it wins
//                                  over AUTOROUTER_DEFAULT and AUTOROUTER_MAIN
//     "excluded": ["<id>", ...],   models `auto` never picks ("auto-load off")
//     "unlisted": ["<id>", ...]    models no auto-* tier serves ("removed from
//                                  auto-lama") }
//
// Read at most every OVERRIDES_CACHE_MS and only when the mtime moved, so a
// `los` menu edit lands within seconds without a restart. A missing or
// unreadable file means no overrides; a corrupt one keeps the last good value.

export const OVERRIDES_FILE =
  process.env.AUTOROUTER_OVERRIDES ||
  path.join(process.env.XDG_CONFIG_HOME || path.join(os.homedir(), ".config"), "autorouter", "overrides.json");

const OVERRIDES_CACHE_MS = 2000;

const EMPTY_OVERRIDES = { default: null, excluded: [], unlisted: [] };
let overridesCache = { at: 0, mtime: 0, value: EMPTY_OVERRIDES };

export function readOverrides() {
  const now = Date.now();
  if (now - overridesCache.at < OVERRIDES_CACHE_MS) return overridesCache.value;
  overridesCache.at = now;
  let st = null;
  try {
    st = fs.statSync(OVERRIDES_FILE);
  } catch {
    st = null;
  }
  if (!st) {
    // Gone: drop any overrides we were serving.
    if (overridesCache.value !== EMPTY_OVERRIDES) {
      overridesCache = { at: now, mtime: 0, value: EMPTY_OVERRIDES };
    }
    return overridesCache.value;
  }
  if (st.mtimeMs !== overridesCache.mtime) {
    overridesCache.mtime = st.mtimeMs;
    try {
      const raw = JSON.parse(fs.readFileSync(OVERRIDES_FILE, "utf8"));
      const ids = (v) => (Array.isArray(v) ? v.filter((x) => typeof x === "string" && x) : []);
      overridesCache.value = {
        default: typeof raw.default === "string" && raw.default ? raw.default : null,
        excluded: ids(raw.excluded),
        unlisted: ids(raw.unlisted),
      };
    } catch {
      // corrupt file: keep the last good value rather than flip-flop
    }
  }
  return overridesCache.value;
}

/** What `auto` loads when nothing is resident: the override wins over env. */
export const effectiveDefault = () => readOverrides().default || DEFAULT_MODEL;
/** What `auto` prefers while resident: the default override implies the main. */
export const effectiveMain = () => readOverrides().default || MAIN_MODEL;
/** Whether `auto` may pick this model at all ("auto-load" on). */
export const isExcluded = (id) => readOverrides().excluded.includes(id);
/** The tier's members that auto-lama still serves (unlisted ones filtered out). */
export function tierMembers(alias) {
  return (TIERS[alias] || []).filter((id) => !readOverrides().unlisted.includes(id));
}

export const GIB = 1 << 30;
export const MODELS_CACHE_MS = 3000; // router state changes slowly; do not hit it per request
export const LOAD_WAIT_MS = 120_000;
export const LOAD_POLL_MS = 2000;
export const REQUEST_TIMEOUT_MS = 35 * 60_000; // the router's own -to is 3600

// --- slot arbiter (slots.mjs) -------------------------------------------------

export const SLOT_HEADROOM = Math.max(0, Number(process.env.AUTOROUTER_SLOT_HEADROOM ?? 1));
export const LEASE_MIN_TTL_MS = 15_000; // floor for a client-asked TTL; below it we use the default
export const LEASE_TTL_MS = Math.max(LEASE_MIN_TTL_MS, Number(process.env.AUTOROUTER_SLOT_TTL_MS ?? 90_000));
export const LEASE_MAX_TTL_MS = 600_000;
export const SLOTS_ACCOUNT = process.env.AUTOROUTER_SLOT_ACCOUNT === "lease+busy" ? "lease+busy" : "lease";
export const SLOTS_STATE_CACHE_MS = 1_000;
export const SLOTS_POLL_MS = 500;
export const MAX_LEASES = 32;
export const TOKEN_DISPLAY_LEN = 8; // token prefix shown in /v1/slots output and gone lists