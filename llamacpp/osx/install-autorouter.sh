#!/usr/bin/env bash
#
# Install the llama.cpp auto router as a launchd USER AGENT (:7080, loopback).
#
# The auto router (llamacpp/shared/autorouter.mjs) serves the model alias `auto` in
# front of the router on :7070. pi (llamacpp-auto/auto) and opencode use it, so no
# client names a fixed model. This is the macOS twin of the auto router block in
# llamacpp/archlinux/install.sh.
#
# Same shape as install.sh: guard, render the template, cmp -s it against the
# installed file, and exit 0 before it touches a running agent when nothing changed.
#
# Invoke this with `bash`, not "$SHELL" (see the note in install.sh). bash 3.2 only.

set -euo pipefail

LABEL="com.zeachco.llama-autorouter"
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]:-$0}")" && pwd)"
TEMPLATE="$SCRIPT_DIR/$LABEL.plist"
AGENT_DIR="$HOME/Library/LaunchAgents"
INSTALLED="$AGENT_DIR/$LABEL.plist"
DOMAIN="gui/$(id -u)"
DOT_DIR="${DOT_DIR:-$HOME/dotfiles}"

# ---- guard: the agent needs node at install time ---------------------------------
# No node, no alias. The router itself is not affected and clients can still use
# concrete model ids. The path is NOT resolved to the Cellar: the brew symlink stays
# valid after `brew upgrade node`.
NODE_BIN="$(command -v node || true)"
if [[ -z "$NODE_BIN" || ! -x "$NODE_BIN" ]]; then
  echo "llama auto router skipped: node is not on PATH (the router is not affected)"
  exit 0
fi

mkdir -p "$HOME/Library/Logs/llama-router" "$AGENT_DIR"

# ---- render ----------------------------------------------------------------------
RENDERED="$(mktemp -t llama-autorouter-plist)"
trap 'rm -f "$RENDERED"' EXIT

sed \
  -e "s|@NODE@|$NODE_BIN|g" \
  -e "s|@HOME@|$HOME|g" \
  -e "s|@DOT_DIR@|$DOT_DIR|g" \
  "$TEMPLATE" >"$RENDERED"

if ! plutil -lint "$RENDERED" >/dev/null; then
  echo "llama auto router: rendered plist failed plutil -lint" >&2
  exit 1
fi
if grep -q '<string>@[A-Z_]*@' "$RENDERED"; then
  echo "llama auto router: unsubstituted token left in the plist:" >&2
  grep -n '<string>@[A-Z_]*@' "$RENDERED" >&2
  exit 1
fi

# ---- idempotence -----------------------------------------------------------------
if [[ -f "$INSTALLED" ]] \
  && cmp -s "$RENDERED" "$INSTALLED" \
  && launchctl print "$DOMAIN/$LABEL" >/dev/null 2>&1; then
  echo "llama auto router: agent is already installed and loaded"
  exit 0
fi

# bootout on a label that was never loaded exits 113. That is the first-run path.
launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
install -m 644 "$RENDERED" "$INSTALLED"
launchctl bootstrap "$DOMAIN" "$INSTALLED"
launchctl kickstart -k "$DOMAIN/$LABEL"

echo "llama auto router: bootstrapped $LABEL -> http://127.0.0.1:7080 (model alias 'auto')"
echo "llama auto router: logs at ~/Library/Logs/llama-router/autorouter.log"
