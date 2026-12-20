# shellcheck shell=bash
# Network and process helpers shared by the profiles that do not carry their
# own copies: the shared profile sources this, and the rpi3 profile (which
# replaces the shared one on the board) sources it too. One definition, so the
# guard below cannot drift between variants again.
#
# The termux profile keeps its own killport/ipp: Android has no lsof and no
# dig, and its /proc/net/tcp fallback is deliberate.

killport() {
  # The guard is load-bearing: `lsof -i :` with no port lists every connection on
  # the box, and the kill below would take out every listening process.
  if [ -z "${1:-}" ]; then
    echo "Usage: killport <port_number>"
    return 1
  fi
  # No `xargs -r`: this profile also runs on macOS, whose xargs has no -r. The
  # empty-input check below does the same job portably.
  local pids
  pids=$(lsof -i ":$1" 2>/dev/null | grep LISTEN | awk '{print $2}')
  if [ -n "$pids" ]; then
    echo "$pids" | xargs kill -9
  else
    echo "No process listening on port $1"
  fi
}

iph() {
  echo "$(hostname).local"
}

ipp() {
  if command -v dig &>/dev/null; then
    dig +short myip.opendns.com @resolver1.opendns.com
  else
    curl -s https://api.ipify.org; echo
  fi
}

ipl() {
  if command -v ip &>/dev/null; then
    ip -4 route get 1.1.1.1 2>/dev/null | grep -oP 'src \K[0-9.]+'
  elif command -v ipconfig &>/dev/null; then
    ipconfig getifaddr en0 2>/dev/null
  else
    ifconfig 2>/dev/null | grep broadcast | awk '{print $2}'
  fi
}

# `herdr update` regenerates ~/.config/herdr/config.toml and drops the [keys]
# table from configs/herdr/keys.toml, so re-apply it right after a successful
# update.
herdr() {
  command herdr "$@"
  local rc=$?
  if [ "$1" = update ] && [ "$rc" -eq 0 ]; then
    "$DOT_DIR/bin/herdr-config" ensure-keys
  fi
  return "$rc"
}