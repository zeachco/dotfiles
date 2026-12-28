# Feature request: remote los — one model pool across machines

Queued 2026-12-27 by the user.

The user's words, first pass: "add remote los, which points to a domain:port
server (same stack) fetches availables models and exposes them through it's own
reverse proxy server (port 7080) so for example on this machine I could serve
deepseek but have gemma4:e2b served from a smaller device elsewhere and a harness
pointing to this local server could ask for both model at the same time and have
both machine work transparently as if it was a single server."

The user's words, second pass (these two answers shape the design below):

1. "opening the model menu, we should have an option 'serve from...' which shows
   the list of servers by hostnames that hosts that model already including the
   local one, add an entry to manually enter the model"
2. "auto should allow for whatever is selected in the point #1, we should have
   auto smart (slow ones) and auto fast (quick ones)"

## Why

One los serves one router today: `Proxy` in `src/proxy.rs` holds a single
`upstream` (the local router, `LOS_URL`, default `http://127.0.0.1:7070`). A
second box with a usable GPU sits idle from the harness's point of view: it has
no request path, no slot arbiter, no monitoring capture, no `auto` alias wired
to it.

Federating the pools costs one hop on remote-model requests only. Local-model
requests keep today's path unchanged. The point is one pool: `auto` and the
tiers pick from every box, and a harness never learns how many machines are
behind the one address.

## What exists today (anchors for the implementer)

- `src/proxy.rs` — the request path on :7080. `Proxy { upstream }` is the single
  upstream. `chat()` resolves `auto` and the tiers, passes concrete ids through
  untouched, and 404s an id the local router does not list.
- `GET /v1/models` on :7080 serves alias cards only (auto + tiers). The full
  concrete list lives on the router's :7070.
- The tiers (`config::tiers()`, `AUTOROUTER_TIER_<NAME>="a,b,c"`, preference
  order) are member lists: the first resident member wins, minus the `unlisted`
  overrides. A tier never loads; it names the members to load by hand.
  `auto-small` already defaults to `gemma-4-E2B-it-GGUF`.
- `src/overrides.rs` + `config::autorouter_overrides()` — the per-model routing
  config (default, excluded, unlisted, favorites), a JSON file under
  `$XDG_CONFIG_HOME`, re-read without a restart, atomic write. This is where a
  serve-from pin belongs.
- `src/http.rs` — plain HTTP only, no TLS. `parse_url` rejects `https://` by
  design; a test pins it.
- `src/daemon.rs` — the event loop and the `Snapshot` the TUI and the control API
  read. A remote poller and a `remotes[]` snapshot section belong here.
- `tests/autorouter/` — the pinned request-path contract, run against a fake
  upstream. New endpoints must not break it; the new behaviour gets fixtures here.
- `docs/network-serving.md` — how a port becomes reachable from another device
  (bind, firewall, mDNS). A remote box needs the same three settings.

## Design

### 1. The remote list

A JSON file, `$XDG_CONFIG_HOME/los/remotes.json`, following the overrides
pattern: re-read on every heartbeat, atomic write. `LOS_REMOTES` env: a quick
comma-separated URL list for tests and scripts.

```jsonc
{
  "remotes": [
    { "url": "http://smallbox:7080", "name": "smallbox", "enabled": true }
  ]
}
```

- `url` — the remote's los request path (port 7080 by default), `http://` only.
- `name` — optional short label, the hostname the TUI and the log show; defaults
  to the host part of the URL. Must be unique; two remotes may not share a name.
- `enabled` — a remote can be parked without deleting its entry.

The local box is always a server in its own right. Give it a name for the menus
(`local`, or this box's hostname); the code below treats it as the first server.

### 2. The remote side: `GET /v1/peers`

The remote's los serves one new endpoint on its :7080:

```jsonc
GET /v1/peers ->
{
  "name": "smallbox",
  "up": true,
  "models": [ { "id", "state", "architecture", "context_length" } ],
  "free_gtt": ...
}
```

It is the local router's concrete list (the cards `GET /v1/models` serves on
:7070), plus the remote's health and its free GTT. The free GTT is what lets the
hub's `auto` make a memory-aware choice across boxes. Do NOT change
`GET /v1/models` on :7080: its alias-card shape is pinned (llamacpp-sync and
llamacpp-discover consume it).

The hub polls every enabled remote's `/v1/peers` on the heartbeat
(`LOS_HEARTBEAT`, default 10 s). Rules:

- A remote that does not answer is marked down; its models leave the merged pool
  after one failed poll.
- A remote whose los has no `/v1/peers` (404) is marked `unsupported` and
  skipped. It never takes the daemon down.

### 3. The hub side: one pool, one list

The merged pool = the local router's list + every up remote's list. Each model id
appears once. When two boxes list the same id, the **serve-from pin** (section 4)
names the box that serves it; with no pin, local wins (the safe default, and the
old behaviour).

- **Known ids.** `chat()`'s 404 check consults the merged pool.
- **The model list.** `GET /v1/models` on :7080 keeps serving the alias cards
  first, then appends the concrete cards: every pooled id, each carrying a `peer`
  field naming the box that serves it (`null` for local). A harness pointing its
  base URL at the hub sees one list, local and remote together.
- **Requests.** A request resolves to a serving box. Local: today's path, byte
  for byte. Remote: forward the body UNCHANGED to that box's
  `POST /v1/chat/completions` (the concrete id passes through there untouched),
  and stream the answer back chunk by chunk — the proxy already streams, never
  buffers whole. No rewriting: the id is the same on both ends.
  `x-autorouter-target` carries `<peer>/<model>`.
- **Loading.** A request for a model that is not loaded on its serving box:
  forward `POST /models/load` to that box's :7080 (its los applies its own load
  gate and GTT rules), wait for the load, retry the chat. Same shape as the local
  `auto` default load (120 s wait). `los load` / `los unload` forward the same
  way; the serving box decides, the hub never loads for it.

### 4. Serve-from: who serves a model

When two boxes list the same id, the user chooses the server. This replaces a
fixed collision rule.

- **The pin.** A per-model choice: model id → server name. It lives in the
  overrides file (`serve_from: { "<id>": "<server>" }`), so it is re-read on every
  decision and the TUI already writes that file.
- **Default.** No pin → local wins. The pin only ever moves an id off local onto
  a remote, or back.
- **The TUI menu.** The enter menu on a model row gains **"serve from..."**. It
  lists every server that hosts that id, by hostname — the local box included,
  marked as local. Pick one; the pin is written. The preview shows the current
  server for the row.
- **The manual entry.** The menu's last entry is a manual one: type a model id,
  pick a server, and the id joins the pool with that pin. This covers ids the
  discovery lists do not show — a model on a remote whose list is stale, or a
  model you want in the pool by id. *(Reading to confirm: the manual entry binds
  an arbitrary id + server, not just the row's own id.)*
- **CLI.** `los serve-from <model> <server>` sets the pin; `los serve-from
  <model>` shows it; `--clear` removes it.

### 5. auto and the tiers span the pool

`auto` and the tiers may pick any model in the merged pool, subject to its
serve-from pin. The user's ask: "auto smart (slow ones) and auto fast (quick
ones)" — the tiers split the pool by speed, across both boxes.

- **`auto`** resolves among the pooled candidates as today (main and fast while
  both are resident, else the largest context, else load the default). "Resident"
  now means resident on the candidate's serving box, and the memory-aware part of
  the decision can read the remote's reported `free_gtt`. A request to a remote
  candidate forwards as in section 3.
- **`auto-smart` / `auto-fast`** (the existing tiers) draw their members from the
  whole pool, not just the local router. A member is available when it is
  resident on its serving box. The speed split — which ids are the slow ones,
  which the quick ones — is membership: the same `AUTOROUTER_TIER_<NAME>` lists
  and `unlisted` overrides, now accepting remote ids. How the user classifies ids
  as smart vs fast (hand-listed, or a per-model speed tag) is an open question
  below; the mechanism that must exist either way is a speed class per pooled id.
- **Loading.** Today a tier never loads; it names the members to load by hand.
  Whether a federated tier should load a non-resident member on its serving box
  (as `auto` does locally) is an open question below.

### 6. Failure and health

- A serving box down: the models it serves leave the merged pool, so discovery
  stops offering them. The TUI keeps the rows, greyed, badged with the box name
  and `down`, until it answers again.
- A request that resolves to a box that just went down: 503 `remote_unreachable`,
  naming the box.
- Poll timeouts stay small (5 s, like `router::models`). The chat forward uses
  the existing upstream ceiling (the router's 3600 s -to parity).
- The hub holds no model files for remote models and downloads nothing.

### 7. TUI and CLI

- TUI: one row per pooled model. The badge shows the serving box (`local` is
  unmarked, or marked; a remote shows its hostname). State comes from the serving
  box's list; no local GTT numbers for a remote row. The header's slot bar stays
  local.
- The enter menu gains **"serve from..."** (section 4) and the manual entry.
- Snapshot: a `remotes[]` section (name, url, up/unsupported/down, models[], last
  poll time); the control API's `status` carries it; the TUI reads it like the
  rest.
- CLI: `los remotes` (the list with health), `los remote add <url> [name]`,
  `los remote remove <name>`, `los remote test <name>` (probe, show the list),
  and `los serve-from` (section 4).
- The enter menu on a remote row: load / unload, forwarded. No delete — the files
  are not on this box.

### 8. Slot leases — unchanged, with one note

`/v1/slots` and the leases stay local-only. A remote model takes no lease on the
hub. Note the interaction: when `auto` routes to a remote, the local slot gate
does not see that load. Acceptable for v1 — the serving box has its own gate —
but worth stating so nobody assumes the hub's leases cover the pool.

### 9. Monitoring

Pooled traffic flows through the hub's `chat()` handler, so the capture tee, the
request log and the usage dashboard include it with no new code. The log label:
`gemma4:e2b@smallbox 200 ...`. The serving box's own monitoring logs the same
request on its side — two boxes, two journals, no duplication problem.

## Constraints

- **No TLS, decided.** `src/http.rs` rejects `https://` by design (a test pins
  it). The user confirmed 2026-12-27: the servers are on the local network.
  Servers are plain HTTP on a LAN address, an mDNS name, or a Tailscale address.
  No TLS client work is planned for this feature.
- **No auth, decided.** :7080 has no authentication today (specs/los.md says so;
  the firewall rule stays narrow per docs/network-serving.md). Do not expose a
  server's :7080 to the internet for this. A per-remote token would need the
  remote to check it — future work on both sides.
- **Version skew.** A server without `/v1/peers` is marked unsupported and
  skipped. The hub never fails because one box is old.

## Tests

- `tests/autorouter/`: fake server fixtures alongside the fake upstream — the hub
  with a `remotes.json` pointing at them. Assert: the merged `/v1/models` with
  `peer` fields, forwarding of a remote id (body unchanged, response streamed),
  404 for an id no server serves, 503 `remote_unreachable` when a serving box
  stops answering, the serve-from pin moving an id between boxes, `auto` and the
  tiers resolving a remote candidate.
- Unit: `remotes.json` parse and validation; the serve-from pin read/write and the
  local-wins default; the merged pool ordering (aliases, then pooled ids).

## Docs

- `specs/los.md`: a "Remote los" section; the env-knob table (`LOS_REMOTES`); the
  state-file table (`remotes.json` is config, not state); the snapshot shape; the
  overrides file's new `serve_from` field.
- `docs/network-serving.md`: a section on federating two boxes — which ports to
  open on the remote, the firewall rule, the mDNS name.

## Phases

1. **Pool.** remotes.json, `/v1/peers` on both sides, the poller, the merged pool
   and the 404 check, request forwarding with streaming, health marking, the
   serve-from pin (default local-wins), the TUI "serve from..." menu, `los
   remotes` + add/remove/test.
2. **Routing and control.** `auto` and the tiers resolving across the pool, load
   forwarding with the load-and-retry, `los serve-from`, the snapshot's
   `remotes[]` in the TUI, the docs.

The split is landing order, not scope: phase 1 makes a remote model reachable by
concrete id, phase 2 lets `auto` and the tiers reach it.

## Out of scope

- HTTPS servers (decided out 2026-12-27: the servers are on the local network).
- Auth tokens.
- Slot leases for remote models.
- Prefixed namespacing for collisions (the serve-from pin replaces it).
- Load balancing between two boxes serving the same model.
- Deleting or fetching models on a remote from the hub (the huggingface addon
  stays local per box).
- Auto-detecting model speed from benchmarks (the speed class is user-declared;
  see the open questions).

## Open questions

1. RESOLVED 2026-12-27: the user confirmed the servers are on the local network.
   Plain HTTP; no TLS client work.
2. RESOLVED 2026-12-27: collisions are not a fixed rule. The user chose a
   per-model "serve from" pin (section 4); local wins with no pin.
3. RESOLVED 2026-12-27: `auto` and the tiers span the pool; `auto-smart` is the
   slow ones, `auto-fast` the quick ones (section 5).
4. **How is a model classed as smart (slow) vs fast (quick)?** Hand-listed tier
   members (today's `AUTOROUTER_TIER_*`), or a per-model speed tag in the
   overrides? The first needs no new data; the second lets one tag feed both the
   tier and any future speed-aware `auto`. Decide in review.
5. **Should a federated tier load a non-resident member** on its serving box, the
   way `auto` loads the local default? Today a tier never loads. Loading across a
   hop adds latency and a failure mode; not loading keeps tiers fast but can 503.
6. **Confirm the manual entry's meaning.** Reading above: it binds an arbitrary
   typed model id + server into the pool, not just the row's own id. Correct?