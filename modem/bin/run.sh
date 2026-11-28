#!/bin/sh
# Main service process: run the ARP takeover for the lifetime of the service.
. /run/gwshare/state
exec /usr/bin/python3 /usr/local/sbin/gwshare/arp_takeover.py "$IFACE" "$GW"
