#!/usr/bin/env bash

# ==============================================================================
# WORK MODE
# ==============================================================================

# Toggle work mode: Google Chrome as the default browser and Slack running.
# Off swaps the default to Brave Origin and closes Slack.
# Usage: work [1]  -> Chrome;  work [0|false|off] -> Brave Origin (default: 1)
work() {
  local enabled=true
  case "${1:-}" in
  0 | false | off) enabled=false ;;
  esac

  if [ ! -d /usr/share/omarchy ]; then
    echo "work: not implemented on this OS (Omarchy only for now)" >&2
    return 1
  fi

  # Interactive shells export BROWSER=omarchy-launch-browser, which makes
  # xdg-settings refuse; that launcher reads this default anyway.
  if [ "$enabled" = true ]; then
    env -u BROWSER xdg-settings set default-web-browser google-chrome.desktop || return 1
    pgrep -x slack >/dev/null || (setsid uwsm-app -- slack >/dev/null 2>&1 </dev/null &)
    echo "work: on (Google Chrome, Slack started)"
  else
    env -u BROWSER xdg-settings set default-web-browser brave-origin.desktop || return 1
    pkill -x slack
    echo "work: off (Brave Origin, Slack closed)"
  fi
}
