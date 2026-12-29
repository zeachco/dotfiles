# Session affinity for the federated auto router — handoff

Queued 2026-12-29 by the user, after the interview that scoped the original
plan (`20261228-234420-01-session-affinity.md`, still on this branch, uncommitted).

Read both files. The original is the spec; this file is the state of play and
the decisions the user approved.

## Why no one is editing right now

The user's words: "let's ust drop a plan for another AI to pick it up, there's
too much work happenin gon this branch." So this feature is paused. Do not
start it until the branch is quiet, and ask the user first.

Another AI already started this work and left it **uncommitted in the working
tree**. That work is good and green. Pick it up rather than rewriting it.

## What is already in the working tree (uncommitted)

`llamacpp/los/src/proxy.rs`:

- `AffinityMap` — a `VecDeque` LRU of `session key -> box base URL`. `get()`
  moves an entry to the back, `put()` appends and evicts from the front past
  `AFFINITY_CAP` (1024).
- `session_key(req)` — reads `x-session-affinity` first, else `x-session-id`.
  `None` means no affinity, and the request routes exactly as before.
- `Proxy.affinity: Mutex<AffinityMap>`, created in `Proxy::new`.
- `decide_tier()` takes a new `session_box: Option<&str>` argument. It prefers
  the resident member that box serves; otherwise preference order. The reason
  string names the affinity pick. Display-only callers pass `None`.
- `chat()`'s tier branch looks the session up before deciding, and records the
  landing after it picks `base`.
- `forward_to()` now also passes `x-session-affinity` and `x-session-id`.
- Six unit tests in a new `mod tests`: `session_key_*` (3) and
  `affinity_map_*` (3).

`llamacpp/los/tests/autorouter/federation.rs` and `harness.rs` carry integration
work for this feature. Check it is complete before committing.

State at handoff: `cargo test --features "monitoring voice huggingface"` gives
242 passed, 3 passed, 43 passed, 0 failed. The six affinity unit tests pass.

## Decisions the user approved

These answer the six open questions in the original plan. Do not re-litigate
them.

1. **Session key**: `x-session-affinity` first, then `x-session-id`. Two
   conversations that share a system prompt share a box. That is fine, and for
   a KV cache it is a feature: the shared prefix is the same prompt.
2. **Granularity**: per-session only. Per-model affinity is out of scope for
   this pass.
3. **Bound**: LRU cap 1024 **plus a 30-minute idle TTL**. The LRU cap alone
   keeps dead sessions; the TTL alone grows inside the window.
   **The TTL is not implemented yet.** See "Left to do".
4. **Per-model default-on**: moot this pass. If per-model lands later, it is a
   preference, and serve-from pins still win.
5. **Land with the tiers**: yes. Tiers already span the pool. Base `auto` is
   local-only, so it has nothing to fix yet. Do not touch the base `auto` path.
6. **Slot leases**: no code change needed. The los map is internal routing
   state, and los holds no leases. Forwarded requests use the remote box's own
   slots as usual.

## Left to do

1. **Add the idle TTL to `AffinityMap`.** The user asked about this directly:
   "TTL is for inactive sessiosn right?" — yes. The TTL drops a session that
   has not sent a request for 30 minutes. It is not a cap on how long a session
   may live. An active session must never lose its box because of the clock;
   only inactivity evicts. Store the last-touch `Instant` with each entry,
   evict on `get()` and `put()`, and add a unit test that a stale entry drops
   while a fresh one stays.
2. **Review the uncommitted integration tests** in `tests/autorouter/`. Confirm
   they cover: a session landing on one box and its next turn going back to
   that box; re-routing when the mapped box goes down or stops serving the
   target; and a request with no session key routing exactly as before.
3. **Check the constraint list in the original plan still holds.** In
   particular: affinity must not override a serve-from pin, and must not keep a
   session on a box that is down.
4. **Commit.** Follow the house rules: one commit for the feature, the model
   commit-author skill for the author, and a message in the repo's plain style.
   Keep the unrelated dirty files on the branch out of it.
5. **Update `specs/monitoring.md`? No.** This is proxy routing, not monitoring.
   Instead, delete the queued plan file
   `specs/todo/20261228-234420-01-session-affinity.md` in the same commit, per
   the specs/todo rule in `AGENTS.md`.

## Out of scope

- Per-model affinity.
- Base `auto` spanning the pool.
- An optional `GET /v1/affinity` inspection endpoint. The original plan allows
  it later; the user did not ask for it.
- Any endpoint on `:7080`. The map stays internal.

## Constraints that still bind

- A request with no session key behaves exactly as today.
- The map is bounded and is never a correctness dependency across a restart.
  Losing it costs one recompute.
- Affinity never overrides a serve-from pin.
- Affinity never keeps a session on a box that is down or that no longer
  serves the target.

## How to verify

```sh
cd ~/dotfiles/llamacpp/los
cargo test --features "monitoring voice huggingface"
```

Expect the suite green, plus the affinity unit tests and the integration tests
in `tests/autorouter/federation.rs`.