#!/bin/sh
# Main service process: run the ARP takeover for the lifetime of the service.
# setup.sh (ExecStartPre) writes /run/gwshare/state with IFACE and GW. Refuse to exec
# the root takeover with empty args if that state is missing or incomplete.
STATE=/run/gwshare/state
if [ ! -f "$STATE" ]; then
  echo "run.sh: missing $STATE; not starting the takeover" >&2
  exit 1
fi
# shellcheck source=/dev/null  # $STATE is runtime state written by the stopper
. "$STATE"
if [ -z "$IFACE" ] || [ -z "$GW" ]; then
  echo "run.sh: $STATE did not set IFACE and GW; not starting the takeover" >&2
  exit 1
fi
exec /usr/bin/python3 /usr/local/sbin/gwshare/arp_takeover.py "$IFACE" "$GW"
