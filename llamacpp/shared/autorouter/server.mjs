// The HTTP server: endpoint routing for the alias card, the live decision,
// liveness, the slot arbiter, model load, generation, and raw pass-through.

import http from "node:http";
import {
  HOST, PORT, UPSTREAM, UPSTREAM_TIMEOUT_MS,
  FAST_MODEL, SWITCH_GIB, TIERS,
  effectiveDefault, effectiveMain, readOverrides, tierMembers, OVERRIDES_FILE,
} from "./config.mjs";
import { HttpError, log } from "./core.mjs";
import { upstreamModels, requestLoad } from "./upstream.mjs";
import { observe, route, observeTier, tierEmptyError, autoCard } from "./routing.mjs";
import { slotsView, claimLease, renewLeases, releaseLeases, waitForLease } from "./slots.mjs";
import { readBody, json, fail, jsonSlotsError, parseJsonBody, forward } from "./http.mjs";

export function start() {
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
          tierCards.push({ ...autoCard(t, alias), routing: { target: t.target, reason: t.reason, members: tierMembers(alias), resident: t.resident, missing: t.missing } });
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
        json(res, 200, { ...decision, tiers, config: { default: effectiveDefault(), main: effectiveMain(), fast: FAST_MODEL, switch_gib: SWITCH_GIB, tiers: TIERS, overrides: readOverrides(), overrides_file: OVERRIDES_FILE } });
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
        const out = await releaseLeases(body);
        if (!out.first) {
          json(res, 404, { error: { message: "unknown or already expired lease token", type: "auto_router_error", code: "no_lease" }, gone: out.gone });
          return done("release unknown token");
        }
        const view = await slotsView();
        json(res, 200, { released: out.released, gone: out.gone, view });
        return done(`released client=${out.first.client} gone=${out.gone.length} free=${view.free}`);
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
        const def = effectiveDefault();
        await requestLoad(def);
        log("load", "auto", `loading ${def} 202`);
        return json(res, 202, { model: def, status: "loading", action: "load-requested" });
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
      `default=${effectiveDefault()} main=${effectiveMain()} fast=${FAST_MODEL} switch=${SWITCH_GIB} GiB; ` +
      `overrides: ${OVERRIDES_FILE})`
    );
    try {
      const up = await fetch(`${UPSTREAM}/health`, { signal: AbortSignal.timeout(UPSTREAM_TIMEOUT_MS) }).then((r) => r.ok).catch(() => false);
      console.error(`auto-router upstream ${UPSTREAM} ${up ? "healthy" : "NOT reachable (it may still be starting)"}`);
    } catch {
      console.error("auto-router upstream health check failed");
    }
  });
}