#!/usr/bin/env bash
#
# Build and install the los daemon/TUI (llamacpp OS -- see specs/los.md):
#
#   cargo build --release   incremental: a dotfiles_update with no source change
#                           relinks nothing and the install below is a no-op
#   ~/.local/bin/los        the entry point: a wrapper that runs the binary built
#                           FROM SOURCE, rebuilding it first when the sources
#                           changed (only when it differs)
#   ~/.local/bin/los.bin    the compiled binary: the fallback for a box without
#                           a source tree (only when it differs)
#   los.service / com.zeachco.los   the daemon unit, enabled and (re)started when
#                           the binary changed -- a daemon restart drops no work,
#                           unlike the router's
#
# The daemon also serves the request path on :7080 (the `auto` alias, the
# auto-* tiers, the slot leases, the request log), so it retires the node auto
# router that used to own that port: llama-autorouter.service /
# com.zeachco.llama-autorouter, when found installed on this box. It also
# retires what it replaced earlier: los-snapshot.service, los-snapshot.timer,
# llama-router-restore.service (the resume pair moved into the daemon),
# framework-rgb@<user>.service + /usr/local/bin/framework-rgb (the keyboard-LED
# ring is an addon of this daemon now -- see addons/README.md), and seeds the
# measured-footprint cache from the old `los` menu's
# (~/.cache/los-menu/resident.tsv), once, so the replay and the TUI's fit
# verdicts start with the history instead of from zero.
#
# Called by llamacpp/archlinux/setup.sh and llamacpp/osx/setup.sh -- both behind
# the hardware gate, so only the two local-model boxes ever get here. Invoke with
# a literal `bash`, not "$SHELL" (same rule as the other installers here).

set -uo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]:-$0}")" && pwd)"

# The same verify-and-fallback rule as los.sh's find_cargo: the cargo on PATH
# may be a mise shim that cannot run outside a shell (no rust version pinned in
# mise, no real cargo on the shim's fallback PATH), so pick the first candidate
# that actually runs `cargo --version`.
CARGO_BIN=""
for c in "$(command -v cargo 2>/dev/null)" \
         "$HOME/.cargo/bin/cargo" \
         "$HOME/.local/share/mise/shims/cargo" \
         /opt/homebrew/bin/cargo \
         /usr/local/bin/cargo; do
  [ -n "$c" ] && [ -x "$c" ] || continue
  if "$c" --version >/dev/null 2>&1; then CARGO_BIN="$c"; break; fi
done
if [[ -z "$CARGO_BIN" ]]; then
  echo "los: skipped -- no working cargo found (the router itself is unaffected)"
  exit 0
fi

echo -e "\033[0;34mcheck \033[0mlos daemon..."
# The hardware-feedback addons (addons/): framework-rgb compiles into the
# daemon when framework_tool is on PATH -- the same graceful skip the old
# framework-ryzen/setup.sh had. A box without the tool builds the core alone
# (the default), and the root steps below skip themselves. los.sh's rebuild
# follows the same rule, so a source edit never drops the addon.
# Addon features: every addon is attempted, and one that does not compile on
# this box is dropped from this build instead of failing the whole thing
# (build-lib.sh degrades the feature set and reports what it dropped).
# Which features are attempted lives in build-lib.sh (los_default_features).
# shellcheck source=build-lib.sh
. "$SCRIPT_DIR/build-lib.sh"
# shellcheck disable=SC2034  # build-lib.sh reads it (los_try_build runs it)
LOS_MANIFEST="$SCRIPT_DIR/Cargo.toml"
los_build_degrading "$(los_default_features)" || {
  echo -e "\033[0;31mlos: build failed even without addons\033[0m"
  exit 1
}
if [ -n "$LOS_BUILD_DROPPED" ]; then
  echo -e "\033[0;33mlos: addon(s) dropped -- failed to compile on this box:$LOS_BUILD_DROPPED\033[0m"
fi

BUILT="$SCRIPT_DIR/target/release/los"
WRAPPER="$SCRIPT_DIR/los.sh"
BIN_DEST="$HOME/.local/bin/los.bin"
LOS_DEST="$HOME/.local/bin/los"
mkdir -p "$HOME/.local/bin"

# ---- the binary and the entry point -------------------------------------------------
# Restart the daemon only when the binary actually changed. The wrapper goes
# last: until it lands, ~/.local/bin/los is still the old binary (or nothing).
changed=0
if [[ ! -x "$BIN_DEST" ]] || ! cmp -s "$BUILT" "$BIN_DEST"; then
  install -m 755 "$BUILT" "$BIN_DEST"
  changed=1
  echo "los: installed $BIN_DEST"
fi
if [[ ! -f "$LOS_DEST" ]] || ! cmp -s "$WRAPPER" "$LOS_DEST"; then
  install -m 755 "$WRAPPER" "$LOS_DEST"
  changed=1
  echo "los: installed $LOS_DEST (runs the source build, rebuilds when it changed)"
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

  # ---- retire the node auto router: the los daemon serves :7080 now -------------
  old_ar="com.zeachco.llama-autorouter"
  if launchctl print "gui/$(id -u)/$old_ar" >/dev/null 2>&1 ||
     [[ -f "$HOME/Library/LaunchAgents/$old_ar.plist" ]]; then
    launchctl bootout "gui/$(id -u)/$old_ar" 2>/dev/null || true
    rm -f "$HOME/Library/LaunchAgents/$old_ar.plist"
    echo "los: retired $old_ar (the los daemon serves :7080 now)"
  fi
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

  # ---- retire the node auto router: the los daemon serves :7080 now --------------
  # The request path (the `auto` alias, the auto-* tiers, the slot leases, the
  # request log) moved into the daemon; the node autorouter's contract is pinned
  # by llamacpp/los/tests/autorouter/ against this binary.
  old_ar="llama-autorouter.service"
  if systemctl --user is-active --quiet "$old_ar" 2>/dev/null ||
     [[ -f "$HOME/.config/systemd/user/$old_ar" ]] ||
     systemctl --user is-enabled --quiet "$old_ar" 2>/dev/null; then
    systemctl --user disable --now "$old_ar" 2>/dev/null || true
    rm -f "$HOME/.config/systemd/user/$old_ar"
    echo "los: retired $old_ar (the los daemon serves :7080 now)"
  fi

  # ---- allow :7080 from the LAN in ufw --------------------------------------------
  # The unit binds AUTOROUTER_HOST=:: (dual-stack), but ufw still default-denies
  # incoming. Add the firewall rules here, the same set docs/network-serving.md
  # describes for :7070: the default-route interface's subnet(s) over IPv4 and the
  # IPv6 link-local range. Idempotent: read the world-readable user.rules files and
  # only ask for sudo when a rule is missing.
  ufw_rule_present() { # file subnet port
    [ -r "$1" ] || return 1
    awk -v s="$2" -v p="$3" '
      index($0, "-p tcp ") && index($0, "--dport " p " ") &&
      index($0, "-s " s " ") && index($0, "-j ACCEPT") { found = 1 }
      END { exit !found }
    ' "$1"
  }
  if [ -f /etc/ufw/ufw.conf ] && grep -q '^ENABLED=yes$' /etc/ufw/ufw.conf &&
    command -v ufw >/dev/null 2>&1; then
    missing=0
    subnets=()
    if command -v ip >/dev/null 2>&1; then
      dev="$(ip -4 route show default 2>/dev/null |
        awk '{ for (i = 1; i <= NF; i++) if ($i == "dev") { print $(i + 1); exit } }')"
      if [ -n "$dev" ]; then
        while IFS= read -r subnet; do
          [ -n "$subnet" ] || continue
          subnets+=("$subnet")
          ufw_rule_present /etc/ufw/user.rules "$subnet" 7080 || missing=1
        done < <(ip -4 route show dev "$dev" scope link 2>/dev/null |
          awk '$1 ~ /^[0-9.]+\/[0-9]+$/ { print $1 }')
      fi
    fi
    ufw_rule_present /etc/ufw/user6.rules fe80::/10 7080 || missing=1
    if [ "$missing" == 1 ]; then
      if sudo -v 2>/dev/null; then
        for subnet in "${subnets[@]}"; do
          ufw_rule_present /etc/ufw/user.rules "$subnet" 7080 ||
            sudo ufw allow from "$subnet" to any port 7080 proto tcp >/dev/null
        done
        ufw_rule_present /etc/ufw/user6.rules fe80::/10 7080 ||
          sudo ufw allow from fe80::/10 to any port 7080 proto tcp >/dev/null
        echo "los: allowed :7080 from the LAN in ufw"
      else
        echo "los: allow :7080 from the LAN in ufw from a terminal, then re-run setup:"
        for subnet in "${subnets[@]}"; do
          echo "       sudo ufw allow from $subnet to any port 7080 proto tcp"
        done
        echo "       sudo ufw allow from fe80::/10 to any port 7080 proto tcp"
      fi
    fi
  fi
fi

# ---- the Framework RGB addon: root helper + retirement of the old daemon -----
# The addon (addons/framework-rgb) runs INSIDE the los daemon (user); writing
# the keyboard LEDs needs root, so the root half is one tiny helper
# (los-rgb-helper, built from addons/framework-rgb/helper.rs) installed
# root-owned with a sudoers NOPASSWD rule -- see addons/README.md
# "Privileges". The old root daemon (framework-rgb@<user>.service +
# /usr/local/bin/framework-rgb, installed by framework-ryzen/) is retired
# here: the los daemon is the one process that polls the router now, and the
# addon inherits its rules (sleeping models never probed).
#
# Both steps need sudo. They run only when something actually changed (the
# helper binary or the sudoers rule) or when the old daemon is still
# installed, so a no-op dotfiles_update never prompts; when sudo is not
# available (no tty -- e.g. inside a Herdr workspace) the step prints what to
# run and skips, and the daemon runs without the LEDs until it is done once
# from a terminal.
if [[ "$(uname -s)" == "Linux" ]]; then
  rgb_helper_src="$SCRIPT_DIR/target/release/los-rgb-helper"
  rgb_helper_dst="/usr/local/bin/los-rgb-helper"
  rgb_sudoers="/etc/sudoers.d/los-rgb"
  rgb_legacy_unit="/etc/systemd/system/framework-rgb@.service"
  rgb_legacy_bin="/usr/local/bin/framework-rgb"

  rgb_need_helper=0
  rgb_need_retire=0
  if [[ " $LOS_BUILD_FEATURES " == *" framework-rgb "* ]]; then
    # The helper binary is the signal: it is world-readable and byte-comparable,
    # and the sudoers rule is written in the SAME sudo block below, so an
    # identical helper means the rule is installed too. The sudoers file itself
    # cannot be checked from here -- /etc/sudoers.d is drwxr-x--- root:root, so
    # a plain user cannot stat anything inside it and `-f` would be permanently
    # false (a no-op update would ask for sudo every time).
    if [[ ! -f "$rgb_helper_dst" ]] || ! cmp -s "$rgb_helper_src" "$rgb_helper_dst"; then
      rgb_need_helper=1
    fi
  fi
  if [[ -f "$rgb_legacy_unit" || -x "$rgb_legacy_bin" ]]; then
    rgb_need_retire=1
  fi

  if [[ "$rgb_need_helper" == 1 || "$rgb_need_retire" == 1 ]]; then
    if sudo -v 2>/dev/null; then
      if [[ "$rgb_need_helper" == 1 ]]; then
        # The rule is exact on purpose (no argument wildcard): root can only
        # ever run the helper with no arguments; the colors ride on stdin.
        if sudo install -Dm755 "$rgb_helper_src" "$rgb_helper_dst" &&
          printf '%s ALL=(root) NOPASSWD: %s\n' "$(id -un)" "$rgb_helper_dst" |
          sudo tee "$rgb_sudoers" >/dev/null &&
          sudo chmod 0440 "$rgb_sudoers" &&
          sudo visudo -cf "$rgb_sudoers" >/dev/null 2>&1; then
          echo "los: installed $rgb_helper_dst + $rgb_sudoers (Framework RGB addon)"
        else
          sudo rm -f "$rgb_sudoers"
          echo -e "\033[0;31mlos: the Framework RGB helper install failed\033[0m"
        fi
      fi
      if [[ "$rgb_need_retire" == 1 ]]; then
        # The legacy user unit (framework-rgb.service) predates the template;
        # the template unit is the system daemon this replaces.
        systemctl --user disable --now framework-rgb.service 2>/dev/null || true
        rm -f "$HOME/.config/systemd/user/framework-rgb.service"
        sudo systemctl disable --now "framework-rgb@$(id -un).service" 2>/dev/null || true
        sudo rm -f "$rgb_legacy_unit" "$rgb_legacy_bin"
        sudo systemctl daemon-reload
        echo "los: retired framework-rgb@<user>.service (the los daemon drives the LEDs now)"
      fi
    else
      echo "los: Framework RGB root steps skipped (sudo unavailable) -- run once from a terminal:"
      echo "       sudo -v && bash $SCRIPT_DIR/setup.sh"
    fi
  fi
fi

if [[ "$changed" == 1 ]] && [[ "$(uname -s)" != "Darwin" ]]; then
  # The unit or the binary changed: restart the daemon. It holds no requests --
  # it is a poller -- so this is always safe (unlike the router's restart).
  systemctl --user restart los.service 2>/dev/null || true
fi

echo "los: :7070 controlled, :7080 request path -- TUI: los | status: los status | logs: journalctl --user -u los.service -f"