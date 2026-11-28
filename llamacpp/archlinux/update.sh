#!/usr/bin/env bash
#
# Keep ~/dev/llama.cpp current and its build in sync with the checkout.
#
# Runs from llamacpp/archlinux/setup.sh, so `dotfiles_update` picks up new
# llama.cpp architectures without a manual rebuild. Also runnable directly:
#
#   bash ~/dotfiles/llamacpp/archlinux/update.sh          # pull + build if stale
#   LLAMACPP_BUILD_FORCE=1 bash .../update.sh             # build even if current
#   LLAMACPP_REF=some-branch bash .../update.sh           # track something else
#   LLAMACPP_SKIP_UPDATE=1 bash .../update.sh             # skip entirely
#   LLAMACPP_RESTART=1     bash .../update.sh             # restart the router even if it holds a model
#
# Nothing here waits for input. After a build the router is restarted only when it holds
# no model; see the restart block at the end.
#
# WHY THIS EXISTS -- 2026-09-08. Qwen3.8-Flash-Next could not load:
#   E llama_model_load: error loading model: unknown model architecture: 'qwen4exp'
# The source had qwen4exp support; the BUILD did not. build/ held a half-finished
# rebuild -- libggml-base/libggml-cpu relinked to 0.22.0 on Aug 27, while
# libllama.so and llama-server were still the Aug 19 artifacts from six days before
# qwen4exp landed. Nothing reported that: `git log` looked current, the router
# started fine, and every pre-existing model kept working. Only a model needing a
# NEW arch surfaced it.
#
# So the staleness check is a stamp file written ONLY after a build exits 0, never
# an mtime comparison. An interrupted or failed build leaves the stamp stale and the
# next run retries -- which is exactly the case mtime got wrong.

set -uo pipefail

LLAMA_DIR="${LLAMA_CPP_DIR:-$HOME/dev/llama.cpp}"
BUILD_DIR="${LLAMA_CPP_BUILD:-$LLAMA_DIR/build}"
REF="${LLAMACPP_REF:-master}"
STAMP="$BUILD_DIR/.dotfiles-build-commit"

FAIL="\033[0;31m"
PASS="\033[0;32m"
WARN="\033[0;33m"
INFO="\033[0;34m"
NORM="\033[0m"

say()  { echo -e "${INFO}llama.cpp:${NORM} $*"; }
warn() { echo -e "${WARN}llama.cpp:${NORM} $*"; }
bad()  { echo -e "${FAIL}llama.cpp:${NORM} $*"; }
good() { echo -e "${PASS}llama.cpp:${NORM} $*"; }

[[ -n "${LLAMACPP_SKIP_UPDATE:-}" ]] && { say "skipped (LLAMACPP_SKIP_UPDATE set)"; exit 0; }

# ---- hardware gate ------------------------------------------------------------------
# Only the Strix Halo box builds llama.cpp from source. Every other machine that runs
# this repo -- laptops, the M4, Termux -- either has no llama.cpp checkout or has no
# business spending 32 cores on a Vulkan rebuild during a routine `dotfiles_update`.
#
# Two signals, both required. The CPU match is deliberately "RYZEN AI MAX" rather than
# the exact "MAX+ 395 w/ Radeon 8060S" string so a 385 or a BIOS that reformats the
# model name still matches; omarchy pins it to this desktop rather than a bare Arch
# server that happens to share the silicon.
. "$(cd -- "$(dirname -- "${BASH_SOURCE[0]:-$0}")" && pwd)/../shared/_hw-gate.sh"
. "$(cd -- "$(dirname -- "${BASH_SOURCE[0]:-$0}")" && pwd)/../shared/_herdr-changelog.sh"

is_strix_halo_omarchy() {
  [[ -d /usr/share/omarchy ]] || return 1
  is_ryzen_ai_max || return 1
  return 0
}

if ! is_strix_halo_omarchy; then
  # Silent on purpose: this is the common case on every other machine, and a warning
  # on each dotfiles_update would train you to ignore this script's output.
  exit 0
fi

command -v git >/dev/null 2>&1 || { warn "git not available, skipping"; exit 0; }
[[ -d "$LLAMA_DIR/.git" ]] || { say "no checkout at $LLAMA_DIR, skipping (see docs/ryzen-llm-setup.md)"; exit 0; }

# ---- serialize ----------------------------------------------------------------------
# A login shell and a manual run can collide; two concurrent cmake builds in one
# directory corrupt object files rather than merely racing.
#
# The lock lives OUTSIDE the checkout. Putting it in the repo root made this script
# fail its own "working tree is dirty" check on the very next run -- the lock showed up
# as an untracked file, so it pulled nothing and built nothing, silently.
LOCK_FILE="${XDG_RUNTIME_DIR:-/tmp}/dotfiles-llamacpp-update.lock"
exec 9>"$LOCK_FILE" 2>/dev/null || true
if command -v flock >/dev/null 2>&1; then
  flock -n 9 || { warn "another update is already running, skipping"; exit 0; }
fi

cd "$LLAMA_DIR" || exit 0

# ---- never clobber local work -------------------------------------------------------
if [[ -n "$(git status --porcelain 2>/dev/null)" ]]; then
  warn "working tree at $LLAMA_DIR is dirty -- not pulling, not building"
  warn "  commit/stash there, or set LLAMACPP_SKIP_UPDATE=1 to silence this"
  exit 0
fi

CURRENT_BRANCH="$(git rev-parse --abbrev-ref HEAD 2>/dev/null)"

# ---- fast-forward -------------------------------------------------------------------
# Only when we are actually on the tracked ref. A deliberate PR-branch checkout (which
# is how the qwen4exp situation above started) keeps its source untouched but still gets
# its BINARY rebuilt below, so a pinned branch is never silently served by a stale build.
if [[ "$CURRENT_BRANCH" != "$REF" ]]; then
  warn "on branch '$CURRENT_BRANCH', not '$REF' -- skipping pull, will still build if stale"
  warn "  \`git -C $LLAMA_DIR checkout $REF\` to resume tracking, or set LLAMACPP_REF"
else
  say "fetching origin..."
  if ! git fetch origin --quiet 2>/dev/null; then
    warn "fetch failed (offline?) -- continuing with the local checkout"
  fi
  BEFORE="$(git rev-parse HEAD)"
  # --ff-only: a diverged local branch is reported, never rewritten.
  if git merge --ff-only "origin/$REF" --quiet 2>/dev/null; then
    AFTER="$(git rev-parse HEAD)"
    if [[ "$BEFORE" != "$AFTER" ]]; then
      say "$REF $(git rev-parse --short "$BEFORE") -> $(git rev-parse --short "$AFTER") ($(git rev-list --count "$BEFORE..$AFTER") commits)"
      llamacpp_herdr_changelog_tab "$LLAMA_DIR" "$BEFORE" "$AFTER"
    fi
  else
    warn "cannot fast-forward $CURRENT_BRANCH onto origin/$REF -- diverged, leaving it alone"
  fi
fi

HEAD_SHA="$(git rev-parse HEAD)"
BUILT_SHA="$(cat "$STAMP" 2>/dev/null || echo none)"

# ---- decide whether to build --------------------------------------------------------
NEEDS_BUILD=0
if [[ -n "${LLAMACPP_BUILD_FORCE:-}" ]]; then
  NEEDS_BUILD=1; REASON="LLAMACPP_BUILD_FORCE set"
elif [[ ! -x "$BUILD_DIR/bin/llama-server" ]]; then
  NEEDS_BUILD=1; REASON="llama-server is not built yet"
elif [[ "$BUILT_SHA" == none ]]; then
  # No stamp: either a build predating this script, or one that never finished. Both
  # are unproven, so rebuild. Costs nothing when the tree really is current -- make
  # has nothing to do and the run is a few seconds.
  NEEDS_BUILD=1; REASON="no build stamp -- provenance unknown"
elif [[ "$BUILT_SHA" != "$HEAD_SHA" ]]; then
  NEEDS_BUILD=1; REASON="built $(git rev-parse --short "$BUILT_SHA" 2>/dev/null || echo "$BUILT_SHA"), HEAD is $(git rev-parse --short "$HEAD_SHA")"
fi

if ((NEEDS_BUILD == 0)); then
  good "build is current at $(git rev-parse --short "$HEAD_SHA")"
  exit 0
fi

say "rebuilding: $REASON"

# ---- build-dependency preflight ------------------------------------------------------
# The Vulkan backend needs the SDK headers and glslc at BUILD time, not just the driver
# at run time -- and they can disappear without anything else breaking: on 2026-08-25
# `pacman -Rns vulkan-headers` was run by hand, the Aug 27 rebuild died on
#   fatal error: vulkan/vulkan_core.h: No such file or directory
# inside a -j16 stream nobody read, and the router kept serving the Aug 19 binary for
# two weeks. Fail here, loudly, with the fix, before spending any CPU.
MISSING=()
command -v cmake >/dev/null 2>&1 || MISSING+=(cmake)
[[ -f /usr/include/vulkan/vulkan_core.h ]] || MISSING+=(vulkan-headers)
[[ -f /usr/include/spirv/unified1/spirv.hpp ]] || MISSING+=(spirv-headers)
command -v glslc >/dev/null 2>&1 || MISSING+=(shaderc)
if ((${#MISSING[@]} > 0)); then
  bad "cannot build: missing ${MISSING[*]}"
  bad "  sudo pacman -S --needed ${MISSING[*]}"
  bad "  (variants/archlinux/setup.sh installs these; re-run dotfiles_update after)"
  exit 1
fi

# ---- configure ----------------------------------------------------------------------
# Vulkan only, matching docs/ryzen-llm-setup.md; GGML_HIP stays OFF (Phase 4 uses a separate
# build-hip/ tree). ccache is installed on this box but was never wired into the build
# -- 0 hits out of 54 lookups -- which is most of why a routine rebuild was expensive
# enough to put off. Setting the launcher on an existing cache is a re-configure, not a
# wipe: the Vulkan shader outputs in build/ survive.
CMAKE_ARGS=(
  -S "$LLAMA_DIR" -B "$BUILD_DIR"
  -DCMAKE_BUILD_TYPE=Release
  -DGGML_VULKAN=ON
  -DGGML_HIP=OFF
)
if command -v ccache >/dev/null 2>&1; then
  CMAKE_ARGS+=(-DCMAKE_C_COMPILER_LAUNCHER=ccache -DCMAKE_CXX_COMPILER_LAUNCHER=ccache)
fi

CONFIGURE_LOG="${XDG_CACHE_HOME:-$HOME/.cache}/dotfiles-llamacpp-configure.log"
mkdir -p "$(dirname "$CONFIGURE_LOG")"
if ! cmake "${CMAKE_ARGS[@]}" >"$CONFIGURE_LOG" 2>&1; then
  bad "cmake configure failed -- build/ left as-is, stamp untouched"
  cat "$CONFIGURE_LOG"
  bad "full log: $CONFIGURE_LOG"
  exit 1
fi

# ---- build --------------------------------------------------------------------------
# Half the cores, same "leave headroom" reasoning as the router's CPUQuota in
# install.sh: this can run while the router is serving.
JOBS="${LLAMACPP_BUILD_JOBS:-$(( $(nproc) / 2 ))}"
((JOBS < 1)) && JOBS=1
say "building with -j$JOBS (this takes a while)..."

# Full output goes to a log; the terminal gets progress plus, on failure, the lines
# that matter. With -j16 the one `fatal error:` scrolls past inside hundreds of
# progress lines and interleaved jobs -- both earlier failures here were reported as
# "build FAILED" with no visible cause.
BUILD_LOG="${XDG_CACHE_HOME:-$HOME/.cache}/dotfiles-llamacpp-build.log"
mkdir -p "$(dirname "$BUILD_LOG")"
cmake --build "$BUILD_DIR" -j"$JOBS" 2>&1 | tee "$BUILD_LOG" | grep -E '^\[ *[0-9]+%\]|error|Error|\*\*\*'
if [[ "${PIPESTATUS[0]}" != 0 ]]; then
  bad "build FAILED -- stamp left at '$BUILT_SHA', next run will retry"
  bad "  full log: $BUILD_LOG -- first errors:"
  grep -n -E 'error:|Error [0-9]|undefined reference' "$BUILD_LOG" | head -8 | sed 's/^/    /'
  bad "  the router keeps running the previous binary, which is the safe outcome"
  exit 1
fi

# Only now is the build proven. Anything that dies before this line leaves the stamp
# stale, which is the whole point.
echo "$HEAD_SHA" > "$STAMP"
good "built $(git rev-parse --short "$HEAD_SHA")"

# ---- restart? ------------------------------------------------------------------------
# Decide without asking. A prompt here hangs `dotfiles_update` in a herdr pane or a cron
# run, and an un-restarted router is the exact state that hid the qwen4exp problem: the
# router forks a child per model, so once libllama.so is replaced a child loaded
# afterwards (los) runs the new code under a parent still mapped to the old.
#
# Rule: restart when the router holds no model, leave it alone when it holds one. A
# resident model is minutes of ingest and los-snapshot would replay the whole resident
# set right after a restart, so a loaded router keeps the old binary and gets a reminder.
# A router this script cannot read counts as loaded, never as idle.
#   LLAMACPP_RESTART=1   restart regardless            LLAMACPP_RESTART=0   never restart
#
# The unit name is explicit, not a glob: it has to match install.sh, and a glob would
# also catch a foreground los-server run that is not a unit at all.

# The router's resident models, one id per line; no output means an empty router.
# Returns non-zero when the router (or python3) cannot be read, so an unreachable router
# is never mistaken for an idle one. Counts "sleeping" as resident: that child is up and
# would have to reload its weights, and a /slots call on it would WAKE it anyway.
_resident_models() {
  command -v python3 >/dev/null 2>&1 || return 1
  curl -sf -m 3 "http://127.0.0.1:7070/v1/models" 2>/dev/null | python3 -c '
import sys, json
for m in json.load(sys.stdin).get("data", []):
    if ((m.get("status") or {}).get("value")) in ("loaded", "loading", "sleeping"):
        print(m["id"])' 2>/dev/null
}

UNIT=llama-router.service
systemctl --user is-active --quiet "$UNIT" 2>/dev/null || exit 0

echo
warn "$UNIT is still running the PREVIOUS binary"

restart=
why=
case "${LLAMACPP_RESTART:-}" in
  1|y|yes) restart=y ;;
  0|n|no)
    warn "not restarted (LLAMACPP_RESTART=0) -- when idle:"
    warn "  systemctl --user restart $UNIT" ;;
  *)
    resident=$(_resident_models) || restart=n
    if [[ -z "$restart" ]]; then
      if [[ -z "$resident" ]]; then
        restart=y
        why=" -- the router holds no model"
      else
        warn "not restarted -- $(printf '%s\n' "$resident" | wc -l) model(s) resident:"
        printf '%s\n' "$resident" | sed 's/^/    /'
        warn "  when idle: systemctl --user restart $UNIT"
      fi
    else
      warn "not restarted -- cannot read the model list on :7070"
    fi ;;
esac

if [[ "$restart" == y ]]; then
  say "restarting $UNIT$why"
  if systemctl --user restart "$UNIT"; then
    good "restarted -- bring models back with los"
  else
    bad "restart failed -- systemctl --user status $UNIT"
    exit 1
  fi
fi
