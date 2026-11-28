#!/bin/sh
# Tear down wifi-sharing. Idempotent.
# Runbook: ~/dotfiles/modem/teardown.md
[ -f /run/gwshare/state ] || exit 0
. /run/gwshare/state

pkill -f "dnsmasq --conf-file=/run/gwshare/dnsmasq.conf" 2>/dev/null || true
ip addr del "${GW}/32" dev "$IFACE" 2>/dev/null || true
if [ "${STATIC:-0}" = "1" ]; then
  ip addr del "${MYIP}/24" dev "$IFACE" 2>/dev/null || true
fi
# Make sure the box's default route goes back to wifi.
ip route del default via "$GW" dev "$IFACE" 2>/dev/null || true
iptables -t nat -D POSTROUTING -s "$NET" -o "$OUT" -j MASQUERADE 2>/dev/null || true
iptables -D FORWARD -s "$NET" -o "$OUT" -j ACCEPT 2>/dev/null || true
iptables -D FORWARD -o "$IFACE" -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT 2>/dev/null || true
rm -f /run/gwshare/dnsmasq.conf
echo "gwshare: down"
