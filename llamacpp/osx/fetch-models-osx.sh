#!/usr/bin/env bash
# Fetch the macOS router's model set. ~104 GB. Resumable and idempotent: re-run to
# continue an interrupted download; a completed file is skipped, not re-reported as
# failed. Safe to run while the router is up -- a directory that appears mid-run is
# picked up on the next router restart (`los-restart`).
#
# Deliberately NOT invoked by setup.sh -- see the note at the end of
# variants/osx/setup.sh. Opt in with LOS_FETCH_MODELS=1.
#
# LAYOUT RULE (llama.cpp v0.3.0 tools/server/README.md):
#   * a single-file GGUF at the TOP LEVEL of --models-dir gets the filename stem as
#     its id;
#   * a multimodal or multi-shard model MUST live in a SUBDIRECTORY, and its
#     projector filename MUST start with "mmproj". The id is then the DIRECTORY name.
#
# The two gemmas ship an mmproj, and Qwen keeps its subdirectory so its id stays
# stable -- so all three get a subdirectory, and the directory names below are
# therefore the exact strings that must appear as section headers in
# llamacpp/osx/osx.ini and as model ids in any client config. Both gemma repos also
# name the projector `mmproj-BF16.gguf`, which is a second reason the subdirectories
# are mandatory: they would collide at the top level.
#
# MTP draft heads go in ~/models-drafts, a SIBLING of ~/models rather than a
# subdirectory of it: anything under --models-dir is scanned, and three unrelated
# ggufs in one directory would be read as one multi-shard model.
set -uo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]:-$0}")" && pwd)"
. "$SCRIPT_DIR/../shared/_fetch-lib.sh"

MODELS="${LOS_MODELS_DIR:-$HOME/models}"
DRAFTS="${LOS_DRAFTS_DIR:-$HOME/models-drafts}"

# --- id: gemma-4-E2B-it ---- 3.11 + 0.99 GB. Vision. Cheapest: fan-out, OCR. ------
fetch unsloth/gemma-4-E2B-it-GGUF gemma-4-E2B-it-Q4_K_M.gguf "$MODELS/gemma-4-E2B-it"
fetch unsloth/gemma-4-E2B-it-GGUF mmproj-BF16.gguf           "$MODELS/gemma-4-E2B-it"

# --- id: Qwen3.8-27B ------- 14.25 GB. The "think hard" model. -------------------
# NOTE the id differs from the Ryzen box's `qwen3.8` (same model, different directory
# name). Client configs that target both boxes need both strings.
# 2026-11-03: UD-IQ4_XS instead of UD-Q4_K_M (-2.1 GB, no measurable quality delta)
# and NO mmproj: the model is text-only in every client config (see vision-relay),
# so the 0.9 GiB projector was pure Metal overhead. A single gguf in a subdirectory
# still gets the DIRECTORY name as its id (same as ~/models/laya), so the id is
# unchanged. Retired files live in ~/models-retired/Qwen3.8-27B.
fetch unsloth/Qwen3.8-27B-GGUF Qwen3.8-27B-UD-IQ4_XS.gguf "$MODELS/Qwen3.8-27B"

# --- id: GLM-4.7-Flash-UD-Q4_K_XL -- 17.52 GB (16.32 GiB). Local default on the Mac. -----
# A client config names this model as its local default on this box
# (~/.pi/agent/models.json "defaultModel", served off this router at :7070). Until
# 2026-11-04 it was fetched only by shared/fetch-initial-models.sh, so a fresh box that
# skipped the initial download had a client pointing at an id the router never listed.
# Single file at the TOP LEVEL of --models-dir, so the id is the filename stem; no
# mmproj (text-only, same reasoning as Qwen above). osx.ini has no section for it: it
# runs on the [*] defaults (c = 32768, np = 1), which match the window the configs declare.
#
# MLX vs GGUF: the other local models on this box (qwen3.8:27b-mlx, gemma4:12b-mlx) are
# MLX builds, which only exist on Apple silicon. GLM is the GGUF build here, and the GGUF is
# also the only option for the Ryzen box (no MLX on Linux) -- but it is deliberately
# NOT fetched there: retired 2026-10-12 because ~27 GiB resident does not fit beside
# qwen3.8 under the 62.5 GiB GTT cap. See llamacpp/archlinux/fetch-models.sh ("light
# tier, single-file models") and light.ini before re-adding it on that side.
fetch unsloth/GLM-4.7-Flash-GGUF GLM-4.7-Flash-UD-Q4_K_XL.gguf "$MODELS"

# --- id: Bespoke-Nimble-9B-v3-Q4_K_M -- 6.32 GB. Decision model (classifier). -----
# Added 2026-11-17. Same file as the Ryzen box (llamacpp/archlinux/fetch-models.sh).
# Base model: Qwen3.5-9B. The GGUF carries `<arch>.decision.type = nimble`, so the
# router reports `output_modalities = ["decisions"]`. pi's built-in llama.cpp provider
# lists it as a classifier (/v1/systemone). bin/llamacpp-sync keeps it out of the chat
# model lists.
# Single file at the TOP LEVEL of --models-dir, so the id is the filename stem.
# LICENSE: CC BY-NC 4.0. Non-commercial use only.
# The Mac router autoloads: the first classify call loads it (7.58 GiB, see osx.ini).
fetch ggml-org/Bespoke-Nimble-9B-v3-GGUF Bespoke-Nimble-9B-v3-Q4_K_M.gguf "$MODELS"

# --- id: Qwen4-35B-A3B-Q4_K_M -- ~31 GiB, 3 shards + 0.6 GiB projector. -----------
# Added 2026-12-07. Same files as the Ryzen box (llamacpp/archlinux/fetch-models.sh).
# Only Q4_K_M: the Q8_0 variant (~46 GiB) does not fit in 48 GiB of unified memory.
# ~31 GiB of weights is close to the Metal wired limit (~36 GiB), so unload the other
# models first (`los-unload <id>`). Needs a llama.cpp build with the qwen4exp
# architecture: run llamacpp/osx/update.sh, then los-restart.
# Shard 00001 holds metadata only. All shards MUST share one subdirectory; the
# directory name is the model id.
for n in 1 2 3; do
  fetch ggml-org/Qwen4-35B-A3B-GGUF "Qwen4-35B-A3B-Q4_K_M-0000$n-of-00003.gguf" "$MODELS/Qwen4-35B-A3B-Q4_K_M"
done
fetch ggml-org/Qwen4-35B-A3B-GGUF mmproj-Qwen4-35B-A3B-Q8_0.gguf "$MODELS/Qwen4-35B-A3B-Q4_K_M"

# --- id: Neutrino-2-Q5_0 -- 18.65 GB (17.37 GiB). 26.4B looped reasoning model. ---
# Added 2026-12-27. Neutrino-2 is the Fermion Research compression of Inkling-2-Mini
# (Thinking Machines Lab), arch inkling2_loop. The official release
# (FermionResearch/Neutrino-2, 4.8 GB) is NOT a GGUF: only the `fermion` runtime reads
# it. This file is an independent conversion by paulccg. It expands the compressed
# weights to Q5_0 / Q8_0, and it is the only conversion that stock llama.cpp loads.
# The 5.23 GB "packed" GGUFs (shurenberg23, hirokidesuyo) need a patched llama.cpp
# with CUDA, Vulkan or AVX2 kernels, and there is no Metal kernel. So on this router
# the model has the size and the speed of a normal 18 GB model, without the speculative
# decoding head and without Fermion-KV. Fermion's benchmark scores are for the
# original release, not for this requantized file.
# Needs a llama.cpp build with the inkling2_loop architecture: brew's 0.3.0 does not
# have it. Run llamacpp/osx/update.sh, then los-restart.
# Single file at the TOP LEVEL of --models-dir, so the id is the filename stem.
# LICENSE: Fermion Community License 1.1. Free for personal non-commercial use, for
# research and education, and for organisations below US$1M of revenue and of funding.
# Other organisations may evaluate it for 30 days, then need a commercial license.
# Do not use the outputs to train another model.
fetch paulccg/Neutrino-2-GGUF Neutrino-2-Q5_0.gguf "$MODELS"

# --- MTP draft heads ------- 1.57 GB total. Optional speculative decode. ----------
# Cheap enough to always have on disk; wiring them up is a commented-out block at the
# bottom of llamacpp/osx/osx.ini, to be enabled one model at a time after reading the
# accept rate off /metrics.
fetch unsloth/gemma-4-E2B-it-GGUF MTP/mtp-gemma-4-E2B-it-Q8_0.gguf "$DRAFTS"
fetch unsloth/Qwen3.8-27B-GGUF    MTP/mtp-Qwen3.8-27B-Q4_0.gguf    "$DRAFTS"

echo
echo "Layout on disk:"
find "$MODELS" "$DRAFTS" -name '*.gguf' -print 2>/dev/null | sed "s#^$HOME/#  ~/#" | sort

# Prove the bytes against the digests HF returned, then have the router rescan in
# place (GET /v1/models?reload=1) instead of restarting it.
fetch_verify "$MODELS" "$DRAFTS"
routers_reload 7070

echo
echo "Confirm the ids the router actually assigned (restart with los-restart if it was down):"
echo "  los-models"
echo "They must be exactly: gemma-4-E2B-it, Qwen3.8-27B, GLM-4.7-Flash-UD-Q4_K_XL, Bespoke-Nimble-9B-v3-Q4_K_M, Qwen4-35B-A3B-Q4_K_M, Neutrino-2-Q5_0"
echo "Cross-check them against llamacpp/osx/osx.ini with: los-check"

fetch_report
