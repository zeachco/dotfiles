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
 *   5. nothing resident -> load the default (the overrides file wins over
 *      AUTOROUTER_DEFAULT) on the router and wait for it.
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
 * Overrides (runtime, written by the los TUI's model menu -- no restart):
 *   $AUTOROUTER_OVERRIDES, else $XDG_CONFIG_HOME/autorouter/overrides.json
 *   { "default": "<id>", "excluded": ["<id>", ...], "unlisted": ["<id>", ...] }
 *     "default"  wins over AUTOROUTER_DEFAULT and AUTOROUTER_MAIN: `auto`
 *                loads this when nothing is resident and prefers it while
 *                it is ("set as the auto default" in the los menu).
 *     "excluded" models `auto` never picks: auto-load off.
 *     "unlisted" models no auto-* tier serves: removed from auto-lama.
 *   The file is re-read within ~2 s of a change (see config.mjs).
 *
 * No dependencies: node:http + global fetch only. One log line per request on
 * stderr (the journal picks it up).
 */

// The implementation lives in ./autorouter/ (config, core, upstream, routing,
// slots, http, server); this file is the entry point the service, the launchd
// agent and the tests spawn. No dependencies: node built-ins + global fetch.

import { start } from "./autorouter/server.mjs";

start();
