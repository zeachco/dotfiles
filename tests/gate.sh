#!/usr/bin/env bash
# The repo's verification gate, in one place.
#
# Syntax-checks every language this repo ships (bash AND zsh for the files the
# login shell sources), lints the shell files with shellcheck, the Rust crate
# with clippy and the Python files with ruff, parses the JSON/TOML config files
# it stows, and optionally runs the test suites. Every complexity pass ran these checks by hand;
# CI (.github/workflows/ci.yml) calls this script, so local and CI verify the
# same thing.
#
# Usage:
#   bash tests/gate.sh          syntax gate only (a few seconds)
#   bash tests/gate.sh --tests  syntax gate + the test suites (about 40 s)
#
# Every failure prints a "<LANG> FAIL: <path>" line. Exit 0 = green, 1 = failures.
set -u
cd "$(dirname "$0")/.." || exit 1

# Fail closed: a missing checker is a gate failure, not a silent skip.
for tool in bash luac node python3 shellcheck zsh; do
  command -v "$tool" >/dev/null 2>&1 || { echo "GATE FAIL: $tool not found"; exit 1; }
done
# ruff is the Python lint bar (the rule set lives in ruff.toml, repo root).
# One binary, no toolchain: a box missing it gets the install line.
command -v ruff >/dev/null 2>&1 || {
  echo "GATE FAIL: ruff not found -- install: uv tool install ruff, pipx install ruff or brew install ruff"
  exit 1
}
# The TOML sweep needs tomllib (python 3.11+); same fail-closed rule.
python3 -c 'import tomllib' 2>/dev/null || { echo "GATE FAIL: python3 has no tomllib (need 3.11+)"; exit 1; }

fails=0

# --- shell ---------------------------------------------------------------
# Shebang-based, not extension-based: bin/kokoro-serve, bin/llamacpp-* and
# friends are Python without a .py suffix, and bash -n chokes on them. Sourced
# partials (_*.sh, variants/*/profile.sh) carry no shebang but are still bash,
# so they join the sweep by extension. Symlinks (the skills dirs) are skipped:
# reading them follows the link into another package. One picker feeds both
# sweeps below so they can never drift apart.
shell_sweep_files() {
  git ls-files | while IFS= read -r f; do
    [ -L "$f" ] && continue
    [ -f "$f" ] || continue
    case "$f" in
      *.sh) printf '%s\n' "$f" ;;
      *) head -c 80 "$f" | grep -qE '^#!.*/(env )?(ba|z)?sh' && printf '%s\n' "$f" ;;
    esac
  done
}

while IFS= read -r f; do
  bash -n "$f" 2>/dev/null || { echo "SH FAIL: $f"; fails=$((fails + 1)); }
done < <(shell_sweep_files)

# --- shellcheck -----------------------------------------------------------
# Same sweep as bash -n, one level deeper: bash -n catches syntax, not bugs
# (an unquoted expansion, an rm -rf that would hit / when a variable is
# empty). Warning level: the repo is clean at it, so the gate stays green and
# a new warning is a new failure. Sourced partials declare their shell with a
# `# shellcheck shell=bash` directive; cross-file sourcing uses `# shellcheck
# source=`. The file-wide disables that remain (SC2034 in _cap.sh, SC2139 in
# the profiles) each carry a comment saying why.
while IFS= read -r f; do
  shellcheck -S warning "$f" >/dev/null 2>&1 || {
    echo "SHELLCHECK FAIL: $f"
    shellcheck -S warning -f gcc "$f" 2>&1 | head -n 20
    fails=$((fails + 1))
  }
done < <(shell_sweep_files)

# --- zsh (the files the login shell sources) -------------------------------
# The shell profile is sourced from the login shell's rc file, which is ~/.zshrc
# or ~/.bashrc depending on $SHELL (utils.sh USER_SOURCE_FILE). On a zsh box,
# bash -n is not the runtime parser: a profile that only zsh can parse would
# pass the sweep above, and every shell on that box would then break at startup.
# So every file that can be sourced when a shell starts is also checked with
# zsh -n: the profiles, the partials they source, the llamacpp helpers those
# partials load, and utils.sh (the archlinux and nixos profiles source it).
for f in variants/*/profile.sh variants/shared/_*.sh utils.sh; do
  zsh -n "$f" 2>/dev/null || { echo "ZSH FAIL: $f"; fails=$((fails + 1)); }
done

# --- rust ----------------------------------------------------------------
# One Rust crate ships: llamacpp/los (the daemon/TUI and its addons; the
# Framework keyboard-LED addon lives in llamacpp/los/addons/ and compiles
# behind a feature -- see llamacpp/los/addons/README.md; the traffic monitor
# is the monitoring feature, specs/monitoring.md). cargo is not on
# every box this gate runs on, so the crate is checked when it is present and
# the sweep is noted as skipped when it is not -- los installs from source on
# the two local-model boxes, which both have it. fmt --check parses only, no
# build; on failure it prints the diff, the same way the shellcheck sweep
# prints findings. check builds every target of the crate; the second check
# turns the addon features on, so a broken addon fails the gate even on a box
# without the addon's hardware.
if command -v cargo >/dev/null 2>&1; then
  crate="llamacpp/los"
  cargo fmt --check --manifest-path "$crate/Cargo.toml" >/dev/null 2>&1 || {
    echo "FMT FAIL: $crate"
    cargo fmt --check --manifest-path "$crate/Cargo.toml" 2>&1 | head -n 20
    fails=$((fails + 1))
  }
  cargo check --quiet --manifest-path "$crate/Cargo.toml" --all-targets 2>/dev/null \
    || { echo "CARGO FAIL: $crate"; fails=$((fails + 1)); }
  cargo check --quiet --manifest-path "$crate/Cargo.toml" --all-targets \
    --features framework-rgb --features echo --features monitoring 2>/dev/null \
    || { echo "CARGO FAIL: $crate (addons)"; fails=$((fails + 1)); }
  # clippy is the Rust lint tier, the same role shellcheck and ruff play for
  # the other languages: warning level, the repo is clean at it, so a new
  # warning is a new failure. -D warnings turns warnings into a non-zero exit.
  # One run with the addon features on covers core and addons -- the features
  # only add code here, so it cannot hide anything the plain sweep would catch.
  cargo clippy --quiet --manifest-path "$crate/Cargo.toml" --all-targets \
    --features framework-rgb --features echo --features monitoring -- -D warnings >/dev/null 2>&1 \
    || {
      echo "CLIPPY FAIL: $crate (missing component? rustup component add clippy)"
      cargo clippy --manifest-path "$crate/Cargo.toml" --all-targets \
        --features framework-rgb --features echo --features monitoring -- -D warnings 2>&1 | head -n 20
      fails=$((fails + 1))
    }
else
  echo "SKIP: cargo not found -- the rust fmt/check/clippy sweep needs it"
fi

# --- lua -----------------------------------------------------------------
while IFS= read -r f; do
  luac -p "$f" 2>/dev/null || { echo "LUA FAIL: $f"; fails=$((fails + 1)); }
done < <(git ls-files '*.lua')

# --- node ----------------------------------------------------------------
# .js/.mjs check in place. .ts cannot (node --check parses .ts as plain JS and
# trips on `import type`), so it goes through a .mts copy: node 26 strips the
# types, then checks. Same trick tests/discover uses.
while IFS= read -r f; do
  node --check "$f" 2>/dev/null || { echo "NODE FAIL: $f"; fails=$((fails + 1)); }
done < <(git ls-files '*.js' '*.mjs')
while IFS= read -r f; do
  tmp="$(mktemp --suffix=.mts)"
  if cp "$f" "$tmp"; then
    node --check "$tmp" 2>/dev/null || { echo "NODE FAIL: $f"; fails=$((fails + 1)); }
  else
    echo "NODE FAIL: $f (could not copy to .mts)"; fails=$((fails + 1))
  fi
  rm -f "$tmp"
done < <(git ls-files '*.ts')

# --- python --------------------------------------------------------------
# Shebang-based like the shell sweep, not extension-based: bin/ai-say,
# bin/kokoro-serve and bin/llamacpp-* are Python without a .py suffix, and an
# extension-only sweep would never see them. *.py files join by extension even
# without a shebang. One picker feeds both sweeps below so they can never
# drift apart.
python_sweep_files() {
  git ls-files | while IFS= read -r f; do
    [ -L "$f" ] && continue
    [ -f "$f" ] || continue
    case "$f" in
      *.py) printf '%s\n' "$f" ;;
      *) head -c 80 "$f" | grep -qE '^#!.*python' && printf '%s\n' "$f" ;;
    esac
  done
}

# py_compile writes a .pyc next to the source by default; point it at one
# throwaway file so the working tree stays clear (no __pycache__).
while IFS= read -r f; do
  python3 -c 'import py_compile, sys; py_compile.compile(sys.argv[1], cfile="/tmp/gate-pyc-check", doraise=True)' "$f" 2>/dev/null || { echo "PY FAIL: $f"; fails=$((fails + 1)); }
done < <(python_sweep_files)

# --- python lint (ruff) --------------------------------------------------
# Same sweep as the syntax check above, one level deeper: py_compile catches
# syntax, ruff catches the mistakes around it -- an undefined name, an f-string
# with nothing to interpolate, a variable assigned and never read. The rule set
# is pinned in ruff.toml (repo root): the correctness rules, not the style
# ones. The repo is clean at this level, so the gate stays green and a new
# finding is a new failure -- the same bar the shellcheck sweep holds. Ruff
# discovers ruff.toml by walking up from each file, so the config and the
# sweep cannot drift apart either.
py_files=()
while IFS= read -r f; do py_files+=("$f"); done < <(python_sweep_files)
if [ "${#py_files[@]}" -gt 0 ]; then
  ruff check "${py_files[@]}" >/dev/null 2>&1 || {
    echo "RUFF FAIL:"
    ruff check "${py_files[@]}" 2>&1 | head -n 20
    fails=$((fails + 1))
  }
fi

# --- json / toml ----------------------------------------------------------
# The stowed configs are data the apps parse at startup: a syntax error here
# passes every check above and only surfaces when an app fails to load (pi's
# model list is seeded from models.seed.json before stow, so a broken seed
# leaves pi with no providers at all). Parse every tracked file with the
# stdlib so the gate catches it at commit time instead.
while IFS= read -r f; do
  [ -L "$f" ] && continue
  [ -f "$f" ] || continue
  python3 -c 'import json, sys; json.load(open(sys.argv[1], encoding="utf-8"))' "$f" 2>/dev/null || { echo "JSON FAIL: $f"; fails=$((fails + 1)); }
done < <(git ls-files '*.json')
while IFS= read -r f; do
  [ -L "$f" ] && continue
  [ -f "$f" ] || continue
  python3 -c 'import tomllib, sys; tomllib.load(open(sys.argv[1], "rb"))' "$f" 2>/dev/null || { echo "TOML FAIL: $f"; fails=$((fails + 1)); }
done < <(git ls-files '*.toml')

# --- test suites (opt-in) ------------------------------------------------
if [ "${1:-}" = "--tests" ]; then
  echo "== tests/ai-say (fake pactl/pw-play + fake Kokoro daemon; no sound card needed) =="
  python3 -B tests/ai-say/test_ai_say.py || fails=$((fails + 1))
  echo "== tests/discover (llamacpp-discover.ts sanitisation; node type stripping) =="
  node --test tests/discover/ || fails=$((fails + 1))
  echo "== tests/loop (ai-loop/qa-loop engine state machine with fake children; node type stripping) =="
  node --test tests/loop/ || fails=$((fails + 1))
  echo "== tests/voice (voice.ts wake file -> messages; no mic, fake pi) =="
  node --test tests/voice/ || fails=$((fails + 1))
  echo "== tests/listen (listen providers' shared logic + micd wake gate + mock stream; system python, no mic, no model) =="
  python3 -B tests/listen/test_listen.py || fails=$((fails + 1))
  echo "== tests/gwshare (ARP takeover wire format) =="
  python3 -B tests/gwshare/test_arp_takeover.py || fails=$((fails + 1))
  echo "== llamacpp/los request path (slot lease arbiter + routing contract; fake upstream + spawned router; Rust) =="
  if command -v cargo >/dev/null 2>&1; then
    cargo test --quiet --manifest-path llamacpp/los/Cargo.toml --test autorouter || fails=$((fails + 1))
  else
    echo "SKIP: cargo not found -- the los request-path suite is Rust and needs it"
  fi
  echo "== llamacpp/los unit tests (daemon + addons: the framework-rgb ring pattern, the helper's frame validation, the monitoring capture and stores; features on, Rust) =="
  if command -v cargo >/dev/null 2>&1; then
    cargo test --quiet --manifest-path llamacpp/los/Cargo.toml --bin los --bin los-rgb-helper \
      --features framework-rgb --features echo --features monitoring || fails=$((fails + 1))
  else
    echo "SKIP: cargo not found -- the los unit tests are Rust and need it"
  fi
  echo "== tests/llamacpp-sync (JSONC splice + context maths + both-client sync; fake router, no network) =="
  python3 -B tests/llamacpp-sync/test_sync.py || fails=$((fails + 1))
  echo "== tests/audit (llamacpp-audit: local-router filter, preset cascade, context maths; temp trees only) =="
  python3 -B tests/audit/test_audit.py || fails=$((fails + 1))
  echo "== tests/ai-loop (loop logic: chat log, notes, prompts, events; temp git trees, fake gh) =="
  python3 -B tests/ai-loop/test_ai_loop.py || fails=$((fails + 1))
  echo "== tests/qa-loop (QA loop: arg shapes, gh gate, qa label, prompts, run-app skill commit; temp git trees, fake gh) =="
  python3 -B tests/qa-loop/test_qa_loop.py || fails=$((fails + 1))
  echo "== tests/update-sync (dotfiles_update guard: dirty/unpushed abort, clean pass; temp repos) =="
  python3 -B tests/update-sync/test_update_sync.py || fails=$((fails + 1))
  echo "== tests/variant-detect (OS detection: one shared dotfiles_variant, no fork in setup.sh) =="
  python3 -B tests/variant-detect/test_variant_detect.py || fails=$((fails + 1))
  echo "== tests/devbox (devbox auto-entry: branches, DEVBOX_SETUP default, single copy) =="
  python3 -B tests/devbox/test_devbox.py || fails=$((fails + 1))
  echo "== tests/stow-link (stow_link conflict cleanup: full paths with spaces, fake stow) =="
  python3 -B tests/stow-link/test_stow_link.py || fails=$((fails + 1))
  echo "== tests/tray (tray plugin pure logic: which tray icons the bar hides; node) =="
  node --test tests/tray/ || fails=$((fails + 1))
  echo "== tests/seed-file (seed_file helper: copy, never overwrite, one definition) =="
  python3 -B tests/seed-file/test_seed_file.py || fails=$((fails + 1))
  echo "== tests/git-aliases (use/_set/gcommits + common git aliases: one definition, all profiles source it) =="
  python3 -B tests/git-aliases/test_git_aliases.py || fails=$((fails + 1))
fi

if [ "$fails" -gt 0 ]; then
  echo "gate: $fails failure(s)"
  exit 1
fi
echo "gate: green"