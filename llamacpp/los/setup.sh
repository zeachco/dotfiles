#!/usr/bin/env bash
#
# Build and install the los daemon/TUI (llamacpp OS -- see specs/los.md):
#
#   cargo build --release   incremental: a dotfiles_update with no source change
#                           relinks nothing and the install below is a no-op
#   ~/.local/bin/los        the binary (only when it differs)
#   los.service / com.zeachco.los   the daemon unit, enabled and (re)started when
#                           the binary changed -- a daemon restart drops no work,
#                           unlike the router's
#
# It also retires what it replaced, when found installed on this box:
# los-snapshot.service, los-snapshot.timer, llama-router-restore.service (the
# resume pair moved into the daemon), and seeds the measured-footprint cache from
# the old `los` menu's (~/.cache/los-menu/resident.tsv), once, so the replay and
# the TUI's fit verdicts start with the history instead of from zero.
#
# Called by llamacpp/archlinux/setup.sh and llamacpp/osx/setup.sh -- both behind
# the hardware gate, so only the two local-model boxes ever get here. Invoke with
# a literal `bash`, not "$SHELL" (same rule as the other installers here).

set -uo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]:-$0}")" && pwd)"

if ! command -v cargo >/dev/null 2>&1; then
  echo "los: skipped -- cargo is not installed (the router itself is unaffected)"
  exit 0
fi

echo -e "\033[0;34mcheck \033[0mlos daemon..."
cargo build --release --manifest-path "$SCRIPT_DIR/Cargo.toml" --quiet || {
  echo -e "\033[0;31mlos: build failed\033[0m"
  exit 1
}

BUILT="$SCRIPT_DIR/target/release/los"
INSTALLED="$HOME/.local/bin/los"
mkdir -p "$HOME/.local/bin"

# ---- the binary -------------------------------------------------------------------
# Restart the daemon only when the binary actually changed.
changed=0
if [[ ! -x "$INSTALLED" ]] || ! cmp -s "$BUILT" "$INSTALLED"; then
  install -m 755 "$BUILT" "$INSTALLED"
  changed=1
  echo "los: installed $INSTALLED"
fi

# ---- the measured-footprint cache, seeded from the old menu's --------------------
# ~/.cache/los-menu/resident.tsv holds every model the fzf menu ever measured; the
# replay planner and the TUI's fit verdict read ~/.cache/los/resident.tsv. Merge the
# history over so nothing has to be re-measured from scratch (new cache first, so on
# a conflict the fresher measurement wins). Idempotent: once merged, every run is a
# no-op rewrite of identical content.
new_cache="${XDG_CACHE_HOME:-$HOME/.cache}/los/resident.tsv"
old_cache="${XDG_CACHE_HOME:-$HOME/.cache}/los-menu/resident.tsv"
if [[ -f "$old_cache" ]]; then
  mkdir -p "$(dirname "$new_cache")"
  { cat "$new_cache" 2>/dev/null; cat "$old_cache"; } | awk -F'\t' '!seen[$1]++' >"$new_cache.merged"
  mv "$new_cache.merged" "$new_cache"
fi

# ---- the unit ------------------------------------------------------------------------
if [[ "$(uname -s)" == "Darwin" ]]; then
  label="com.zeachco.los"
  tpl="$SCRIPT_DIR/$label.plist"
  dest="$HOME/Library/LaunchAgents/$label.plist"
  mkdir -p "$HOME/Library/LaunchAgents" "$HOME/Library/Logs/los"
  rendered="$(mktemp)"
  sed -e "s|@HOME@|$HOME|g" "$tpl" >"$rendered"
  if grep -q '@[A-Z_]*@' "$rendered"; then
    echo "los: unsubstituted token left in $label.plist" >&2
    rm -f "$rendered"
    exit 1
  fi
  if [[ ! -f "$dest" ]] || ! cmp -s "$rendered" "$dest"; then
    install -m 644 "$rendered" "$dest"
    changed=1
    echo "los: installed $dest"
  fi
  rm -f "$rendered"
  # kickstart -k restarts whether or not the job is running; stop+start does not.
  launchctl kickstart -k "gui/$(id -u)/$label" 2>/dev/null \
    || launchctl bootstrap "gui/$(id -u)" "$dest" 2>/dev/null \
    || echo "los: could not start $label -- log out and back in, or: launchctl bootstrap gui/$(id -u) $dest"
else
  unit="los.service"
  tpl="$SCRIPT_DIR/$unit"
  dest="$HOME/.config/systemd/user/$unit"
  mkdir -p "$HOME/.config/systemd/user"
  if [[ ! -f "$dest" ]] || ! cmp -s "$tpl" "$dest"; then
    install -m 644 "$tpl" "$dest"
    systemctl --user daemon-reload
    changed=1
    echo "los: installed $dest"
  fi
  systemctl --user enable --now "$unit" ||
    echo "los: $unit failed to start" >&2

  # ---- retire the resume pair: the daemon does the snapshot and the replay now ----
  for old in los-snapshot.service los-snapshot.timer llama-router-restore.service; do
    if systemctl --user is-active --quiet "$old" 2>/dev/null ||
       [[ -f "$HOME/.config/systemd/user/$old" ]] ||
       systemctl --user is-enabled --quiet "$old" 2>/dev/null; then
      systemctl --user disable --now "$old" 2>/dev/null || true
      rm -f "$HOME/.config/systemd/user/$old"
      echo "los: retired $old (the daemon does the snapshot and the replay now)"
    fi
  done
fi

if [[ "$changed" == 1 ]] && [[ "$(uname -s)" != "Darwin" ]]; then
  # The unit or the binary changed: restart the daemon. It holds no requests --
  # it is a poller -- so this is always safe (unlike the router's restart).
  systemctl --user restart los.service 2>/dev/null || true
fi

echo "los: http://127.0.0.1:7070 controlled -- TUI: los | status: los status | logs: journalctl --user -u los.service -f"