# specs/model-presets.md — los model presets (the resources-aware wizard)

The per-model configuration a router serves is a **preset**: one `[id]`
section in the preset ini (`models.ini` on Arch, `osx.ini` on the Mac) with the
context pool, parallel slots, KV layout, cache type and the sampling tweaks.
`src/model_presets/` owns every rule that produces one:

- the **base struct** every preset is (`Preset`);
- the **per-model defaults** as functions (`models.rs`), normalized from the
  hand-tuned sections and scaled to the machine;
- the **GGUF header reader** (`gguf.rs`) that gives the KV cost per token;
- the **resources-aware advisor** that proposes a few configurations from the
  box's live memory and explains how each is optimized.

Everything in the module is pure: the caller passes the live budget in
(`Resources`) and does the I/O (the HuggingFace byte-range fetch, the local
file read, writing the preset ini). The two callers are the huggingface
download popup (specs/huggingface.md) and the TUI's enter-menu "configure
preset" action for a model on disk.

## The base struct

`Preset` holds every knob a section can set; `None` means "not set here" (the
key is omitted and the router inherits it from `[*]`):

| Field | Ini key | Meaning |
| --- | --- | --- |
| `context` | `c` | the context pool across all slots |
| `slots` | `np` | parallel slots |
| `kv_unified` | `kv-unified` | one shared KV pool instead of fixed c/np partitions |
| `kv_unified_per_slot` | `kv-unified-per-slot` | per-slot ceiling inside the shared pool (the window clients read) |
| `cache_type_k` / `cache_type_v` | `cache-type-k` / `cache-type-v` | KV cache type; q8_0 when unspecified, overridable |
| `cache_ram` | `cache-ram` | host prompt cache, MiB |
| `sleep_idle_seconds` | `sleep-idle-seconds` | idle sleep timer |
| `spec_type`, `ngl` | `spec-type`, `ngl` | speculative decode, offload |
| `dry_multiplier`, `dry_allowed_length`, `dry_penalty_last_n` | `dry-*` | DRY sampling (breaks repetition loops) |
| `cache_reuse`, `ubatch_size`, `no_warmup` | `cache-reuse`, `ubatch-size`, `no-warmup` | prefix reuse, batch size, graph warmup |

`Preset::base()` is the portable default: q8_0 KV, `kv-unified`, 4 slots,
cache-ram 16384, sleep 1800. `c` is never hardcoded there: the advisor
resolves it from the budget. `Preset::per_slot()` follows the router's rule
(`kv-unified-per-slot` under `kv-unified`, else `c`; `c/np` without
`kv-unified`). `Preset::section_text(id, comment)` writes the stable section
text (fixed key order, comment header).

## Per-model defaults and classification

`models::defaults_for(arch, id, class, total)` returns a `Preset` per family,
layered on the base: qwen4exp (6 slots, DRY 0.8/24/1024), qwen35 (6 slots),
deepseek2 (8 slots, cache-reuse 256, ubatch 512), gemma4 (4 slots, sleep 600),
deepseek4 (2 slots, cache-ram 4096); a solo model gets `no-warmup` and at most
4 slots; slot counts scale down on a small machine. All of it is portable
defaults, overridable in the written section.

`models::classify(arch, weights, total)` picks the class that decides what the
machine keeps for everything else:

- **solo** — weights are two thirds of the box or more: it runs alone;
- **companion** — a tenth or less, or the gemma4 family: runs beside a primary;
- **primary** — everything else.

`ModelClass::sibling_reserve(total)` adds the class reserve on top of the
desktop reserve (headroom): solo 0, primary 1/12, companion 1/3 of the box.

## The GGUF header

`gguf::parse_gguf(prefix)` reads the metadata from the first 256 KiB of the
GGUF (tolerating a truncated buffer). It extracts the numbers the KV estimate
needs: `block_count`, `context_length`, `head_count_kv`, `key_length`,
`value_length`, `kv_lora_rank` (MLA), `full_attention_interval`, the
`recurrent_layers` bool-array count (hybrids), `shared_kv_layers`, the SSM
sizes. `kv_elems_per_token()` sums every attention layer's KV heads times key
plus value length (MLA models use the packed latent size per layer), and
`state_elems_per_slot()` adds the fixed recurrent state. The formula matches
the measured notes in models.ini (Qwen4: 10 attention layers x 2 KV heads x
256 = 20 KiB/token at f16, ~10.6 KiB at q8_0; GLM-4.7: 47 x 576 = 54 KiB at
f16).

## The estimate

`estimate(profile, preset, overhead)` is weights + KV pool (`c` x KV bytes per
token) + state (`np` x state per slot) + a compute percentage + a fixed base
(1 GiB). The compute percentage is the simple rule the notes taught: a share
of the KV pool, bigger for a shared unified pool (25%) than a partitioned one
(15%), plus 1% per extra parallel slot. All constants live in `Overhead`, one
tunable place; the numbers are labelled estimates.

## The advisor

`advise(profile, defaults, resources, overhead)` turns the model and the live
budget into the options a wizard offers:

1. **single fast slot** — `np = 1`, `kv-unified`, `c` = the biggest that fits
   the whole-box budget (capped at the native context). Fastest decode, the
   biggest window for one conversation; no parallel chats.
2. **parallel slots (N)** — `np` from the model defaults scaled by the total
   memory, one shared pool with `kv-unified-per-slot` = pool/N (rounded to
   4096). Several agents at once without evicting each other; per-stream
   speed drops as slots fill.
3. **share the box (2 slots)** — sized to the memory free *now* beside the
   resident models, leaving the rest for another model. Omitted for a solo
   model.

Every option carries `context`, `slots`, `per_slot`, `kv_bytes`, `est_bytes`,
`fits_total`, `fits_free`, `needs_unload`, `short_bytes`, a `note` explaining
the tradeoff and `recommended` (single for solo, parallel otherwise).
`pick(options, kind)` returns the requested option, else the recommended one
(the default when nobody picked). The budget is `Resources { total, free,
desktop_reserve }`, read live from `gpu::probe()` (GTT on Linux, host RAM on
the Mac) with `config::headroom_gib()` as the desktop reserve; unknown memory
still produces options, without fake fit claims.

## Where it is used

- **HuggingFace download popup** (specs/huggingface.md): the daemon's
  `details` guides with the presets; the popup is the picker (up/down, the
  recommended option selected first); `download` takes the chosen kind and
  writes that preset as the model's `[id]` section.
- **Local model wizard**: the TUI enter menu's "configure preset
  (memory-aware wizard)" reads the local GGUF header (the `00001` shard for a
  split model), takes the on-disk weight size and the snapshot's GPU probe,
  and runs the same advisor; Enter writes the chosen section with
  `config::write_preset_section` and reloads the router. A resident model says
  the change applies on its next load.

## Writing the preset

`config::write_preset_section(id, section)` replaces an existing `[id]`
section (with the comment run directly above its header) or appends a new one,
atomically (tmp + rename), so the router never reads a half-written ini.

## Tests

`cargo test`: the GGUF parser on synthetic headers (dense, hybrid, MLA,
truncated, garbage), the per-model defaults and classification, the KV formula
against the measured Qwen4 numbers, the per-slot rule, the overhead rules, the
advisor's options and fit verdicts, `pick`, the section text and
`config::write_preset_section` (replace, append, comment run).
