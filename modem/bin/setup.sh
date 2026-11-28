#!/bin/sh
# Bring up wifi-sharing for the Helix gateway LAN. Idempotent.
# Runbook: ~/dotfiles/modem/setup.md
set -eu
IFACE=enp191s0
OUT=wlp192s0

ADDR=$(ip -4 -o addr show "$IFACE" | awk '/inet /{print $4; exit}')
STATIC=0
if [ -z "$ADDR" ]; then
  # No DHCP lease (gateway DHCP not answering). Fall back to a static
  # address in the Helix Fi subnet. Do NOT add a default route here:
  # the box keeps its own traffic on wifi.
  ip addr add 10.0.0.100/24 dev "$IFACE"
  ADDR=10.0.0.100/24
  STATIC=1
fi
GW=$(ip -4 route show dev "$IFACE" | awk '/default/{print $3; exit}')
[ -n "$GW" ] || GW=10.0.0.1
NET=$(ip -4 route show dev "$IFACE" | awk '/scope link/{print $1; exit}')
[ -n "$NET" ] || { echo "gwshare: no link route on $IFACE" >&2; exit 1; }
MYIP=$(echo "$ADDR" | cut -d/ -f1)

# Keep the box's own traffic on wifi: the wired default route (if any)
# must lose to the wifi one (metric 600).
ip route change default via "$GW" dev "$IFACE" metric 900 2>/dev/null || true

mkdir -p /run/gwshare
cat > /run/gwshare/state <<EOF
IFACE=$IFACE
OUT=$OUT
GW=$GW
NET=$NET
MYIP=$MYIP
STATIC=$STATIC
EOF

# Take over the gateway IP locally.
ip addr replace "${GW}/32" dev "$IFACE"

# NAT + FORWARD (idempotent).
iptables -t nat -C POSTROUTING -s "$NET" -o "$OUT" -j MASQUERADE 2>/dev/null \
  || iptables -t nat -A POSTROUTING -s "$NET" -o "$OUT" -j MASQUERADE
iptables -C FORWARD -s "$NET" -o "$OUT" -j ACCEPT 2>/dev/null \
  || iptables -A FORWARD -s "$NET" -o "$OUT" -j ACCEPT
iptables -C FORWARD -o "$IFACE" -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT 2>/dev/null \
  || iptables -A FORWARD -o "$IFACE" -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT

# The gateway WAN is dead, so no useful IPv6 on this segment.
ip -6 addr flush dev "$IFACE" 2>/dev/null || true

# DNS: answer on the spoofed gateway IP and on this box's own IP.
cat > /run/gwshare/dnsmasq.conf <<EOF
port=53
bind-interfaces
no-resolv
no-hosts
no-poll
listen-address=$GW
listen-address=$MYIP
server=1.1.1.1
server=9.9.9.9
cache-size=500
EOF
dnsmasq --conf-file=/run/gwshare/dnsmasq.conf

echo "gwshare: up — box=$MYIP iface=$IFACE net=$NET spoof=$GW out=$OUT static=$STATIC"
