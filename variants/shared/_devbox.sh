# shellcheck shell=bash
# Devbox auto-entry, in one copy. Sourced by variants/shared/profile.sh and
# by variants/termux/profile.sh (whose cd hook calls it); the termux profile
# used to carry its own stale copy of check_for_devbox (no DEVBOX_SETUP, no
# `shellenv --recompute`) until this partial was extracted — keep it here,
# not in a profile.
#
# check_for_devbox: enters a devbox shell when the current directory has a
# devbox.json and the shell is not already inside one for this path. Called
# after a clone (shared profile) and on every cd (termux).
check_for_devbox() {
  if [[ -f "devbox.json" ]]; then

    if [[ -n "$DEVBOX_WORKING_DIR" && "$DEVBOX_WORKING_DIR" != "$(pwd)" ]]; then
      # We are already in a devbox shell but from a different path
      # Let's initialize the shell again to match the current path
      DEVBOX_WORKING_DIR="$(pwd)"
      export DEVBOX_WORKING_DIR
      echo "Updating devbox shell to ($DEVBOX_WORKING_DIR)..."
      eval "$(devbox shellenv --recompute)"
    elif [[ -z "$DEVBOX_WORKING_DIR" ]]; then
      echo "Found devbox.json. Entering devbox shell..."
      which devbox >/dev/null || curl -fsSL https://get.jetify.com/devbox | bash
      DEVBOX_WORKING_DIR="$(pwd)"
      export DEVBOX_WORKING_DIR
      # auto-entered shells (cd / new pane) never own the setup — see ds()
      DEVBOX_SETUP="${DEVBOX_SETUP:-0}" devbox shell
      echo "Left the devbox shell."
    fi
  fi
}