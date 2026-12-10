# Benchmarking models and picking a configuration

How to measure what a model and a `models.ini` configuration actually cost on this box,
and how to turn those numbers into a config choice. Every knob (`c`, `np`,
`kv-unified-per-slot`, quant, `cache-type-*`) has a price. The prices are measurable.
This doc is the measurement procedure, not theory.

Repo convention: every measured number that justifies a config value goes into the
`models.ini` comment above that model's section, dated. This doc explains how to
produce those numbers.

## The five numbers that matter

| # | Number | What it answers |
|---|--------|-----------------|
| 1 | Load time | What a cold start costs (weights + KV pool) |
| 2 | Prefill tok/s at depth D | How slow it is to ingest a long prompt |
| 3 | Decode tok/s at depth D | How slow generation gets as the context fills |
| 4 | KV memory per 1k tokens at depth D | Whether a bigger pool fits in free GTT |
| 5 | Concurrency curve | Per-stream and aggregate tok/s at 1, 2, 4, 8 active streams |

Numbers 2 and 3 are curves, not points. "The model does X tok/s" is meaningless
without the depth. A 400k-context session and a fresh session are different products
on the same model.

## Traps that corrupt measurements

These have burned real measurements before. Check each one before trusting a number.

- **Prefix cache.** The router runs `--cache-reuse` and KV caching. A repeated
  identical prompt hits the cache and prefill looks ~free. Use fresh, varied filler
  for every measurement, or read `cache_n` in the response: if it is not 0, the
  prefill number is fake.
- **Speculative decoding.** `--spec-type ngram-mod` inflates decode tok/s on
  repetitive text. Measure decode on varied prose or code, not on "the quick brown
  fox" loops.
- **Idle sleep.** `sleep-idle-seconds` unloads an idle model. The first request after
  idle pays the reload. Send a warm-up request and throw it away before measuring.
- **Other traffic.** This box shares one llama.cpp across every pi pane, opencode
  session and nightly job. Check `GET localhost:7080/v1/slots` (free vs leased) and
  the router's busy slots before measuring. A number taken while four agents decode
  is a concurrency number, not a solo number.
- **Short generations.** A 128-token generation is dominated by per-request overhead.
  Use at least 512 predicted tokens for decode measurements.
- **Thermals and power.** Sustained load drops clocks. Report the steady-state rate
  (last 75% of the generation), not the first burst.

## Where to send the requests

Two surfaces:

- **The router** (`localhost:7080`, model `auto`) — what agents use. Includes routing
  decisions; good for end-to-end numbers.
- **The model's own port** — the multi-model server (`:7070`) spawns each resident
  model on its own port. Find it in `ps aux | grep llama-server` (the `--port` of the
  child process) or in `GET localhost:7080/v1/models` (`status.args`). Hit the child
  port directly to bypass router queuing when measuring a single model.

Every llama.cpp response carries a `timings` object. That is the measurement source:

```json
"timings": {
  "cache_n": 0,                  // tokens served from cache -- must be 0 to trust prefill
  "prompt_n": 25,                // prompt tokens
  "prompt_ms": 281.2,
  "prompt_per_second": 88.9,     // prefill speed
  "predicted_n": 8,
  "predicted_ms": 234.6,
  "predicted_per_second": 29.8   // decode speed
}
```

Read it with:

```bash
curl -s http://127.0.0.1:<port>/v1/chat/completions \
  -H "Content-Type: application/json" \
  -d '{"model":"auto","messages":[{"role":"user","content":"..."}],"max_tokens":512}' \
  | python3 -c 'import json,sys; t=json.load(sys.stdin)["timings"]; print(t)'
```

## Measuring the depth curve (numbers 2, 3, 4)

Goal: prefill and decode tok/s at depths 0, 64k, 128k, 256k, 400k (or whatever the
config allows).

1. **Build filler.** Generate a large synthetic prompt of known size. Vary the words
   (mix sentences from different sources) so the prefix cache and the ngram speculator
   cannot cheat. Estimate tokens as characters/4, then verify with the first request's
   `prompt_n` and adjust.
2. **Fill the slot.** Send the filler as the first user message with
   `"max_tokens": 1`. This puts ~D tokens in the slot's KV cache. Keep the same slot:
   llama.cpp sticks a chat to a slot; do not restart the server between steps.
   Record KV memory after the fill (step 5 below gives the method) — that is number 4.
3. **Measure prefill at depth D.** Send a fresh, varied ~200-token question in the
   same conversation. Read `prompt_per_second`. Confirm `cache_n` is 0.
4. **Measure decode at depth D.** Send one more request asking for 512 tokens of
   varied text. Read `predicted_per_second`.
5. **Memory.** Read GTT usage before and after each step:
   `rocm-smi --showmeminfo vram`, or the router's memory report via `los`. The delta
   per 1k filler tokens is the KV cost. (On Strix Halo the KV lives in GTT, shared
   with system RAM — watch `free -g` too.)
6. **Repeat** for each depth. One table, five rows, two columns (prefill, decode).

Notes:

- The fill request itself is a prefill measurement at depth 0 → D; you get the
  average prefill rate over the whole fill for free.
- If the server refuses the fill (`context exceeded`), the pool is smaller than the
  config claims — that is a finding, record it.
- Deep fills take minutes. Budget for it: a 400k fill at ~200 tok/s prefill is ~30 min.
  Measure overnight or accept the coarse depths.

## Measuring the concurrency curve (number 5)

1. Pick one prompt (~1k tokens) and one generation length (512 tokens).
2. Launch N parallel requests (N = 1, 2, 4, 8) against the same model.
3. Record each stream's `predicted_per_second` and the aggregate (sum).
4. Expect a concave curve: batch-1 is latency-bound, batching recovers some
   throughput, then it flattens. Measured on this box (2026-12-10, Qwen4-35B):
   solo 22.7 tok/s; 4 concurrent ~9 tok/s each, 35.1 aggregate — 4x concurrency
   bought 1.55x throughput.

This curve decides `np`. `np` above the measured flattening point adds waiting, not
throughput. But `np` also decides how many agents keep a sticky slot instead of being
evicted and re-ingesting — sometimes the right reason to raise it is eviction, not
speed.

## Measuring quality at depth (the number no benchmark gives)

Speed says nothing about whether the model still answers correctly at 300k tokens.
Needle-in-haystack:

1. Build a long filler document. Insert one true, checkable fact at a known position
   (start, middle, end): e.g. "The vault code is 47-29-13."
2. Ask for the fact after the filler.
3. Repeat at each depth. Record found / wrong / not found.

If the model misses the needle at 256k, the deep window is dead weight no matter how
fast it is. For a 3B-active model, expect quality to fall off well before the native
context; find where, and cap the per-slot window there.

## From numbers to a configuration

The decision procedure for a given model and box:

1. **Budget.** Free GTT: `los` or the router's memory report. Keep the desktop and
   the restore headroom (`LOS_RESTORE_HEADROOM_GIB`, default 16). What is left is the
   pool's ceiling.
2. **KV cost per token.** From the depth curve (number 4): GiB per 1k tokens.
   Hybrid models (only some layers use full attention, e.g. Qwen4's 10-of-41) are
   far cheaper per token than dense models — measure, do not assume.
3. **Per-slot window** (`kv-unified-per-slot`) = the window you want clients to
   compact at (llamacpp-sync reads this key). Cap it at the depth where the needle
   test still passes and the decode rate is still acceptable. A window nobody can
   use well is worse than a smaller honest one.
4. **Pool** (`c`) ≥ per-slot × (number of sessions that must be deep at once).
   If you cannot afford that, keep the pool smaller and accept that deep sessions
   are one-at-a-time: with `kv-unified`, slots share the pool dynamically, so one
   deep session plus several shallow ones fit in a pool sized
   `deep_window + n_shallow × shallow_window`.
5. **`np`** from the concurrency curve, plus the eviction argument above.
6. **The crossover test — deep context vs compaction.** For a typical long task,
   compare:
   - time to finish the task with the context deep (slower prefill/decode), vs
   - time to compact + re-ingest the summary + continue (the ini notes put a 60k
     re-ingest at ~5 min at 200 tok/s).
   If the deep turn is slower than re-ingest, compaction wins at that depth. The
   crossover depth is the honest ceiling for daily use, even if the config allows
   more.
7. **Quant choice** (Q4_K_M vs Q8_0) is a separate axis: same procedure, but the
   comparison is quality-per-token on real tasks, and both variants' memory footprints
   must fit if you ever load them together.

## Recording results

When a measurement justifies a value in `models.ini`, write it into the comment above
that model's section, dated, with the method in one line:

```text
; 2026-12-10: kv-unified-per-slot 131072 -> 409600 ... MEASURED on this box:
; prefill 88 -> 40 tok/s from 0 to 256k; decode 22.7 -> 9 tok/s; needle found at
; 256k, missed at 384k. Pool unchanged; the 400k belongs to one slot.
```

Future readers (and future agents) tune from these comments. A number without its
date and method will be re-measured the hard way.

## Follow-ups

- A repeatable script (`bin/llamacpp-bench <model> <depths...>`) that runs the depth
  and concurrency procedures above and prints the table. Not written yet; this doc is
  the spec for it.
- The first real run of this procedure should fill in the Qwen4-35B depth curve
  (prefill/decode at 0/64k/128k/256k/400k) and the needle test, then the results go
  into the `models.ini` comment.
