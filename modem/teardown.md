# Teardown: revert the wifi sharing (gwshare)

## Stop the share

```sh
pkexec systemctl stop gwshare
```

systemd runs `teardown.sh`, which:

- kills the dnsmasq instance for the share,
- removes the 10.0.0.1/32 alias (and the static 10.0.0.100/24 if it was
  used),
- deletes the wired default route (box traffic goes back to wifi),
- removes the NAT and FORWARD iptables rules.

## Verify the clean state

```sh
ip -br -4 addr show enp191s0      # only the DHCP lease 10.0.0.x/24 (or no
                                  # address if the cable is out)
pgrep -a dnsmasq                  # empty
pgrep -af arp_takeover            # empty
pkexec iptables -t nat -S POSTROUTING   # no MASQUERADE for 10.0.0.0/24
ip route                          # default via 10.22.11.166 dev wlp192s0
ping -c2 1.1.1.1                  # box internet still on wifi
```

Gateway LAN devices: the gateway was never changed, so its DHCP and routing
are intact. Device ARP caches refresh within about a minute; if a device
still points at the box, power-cycle it or rejoin the wifi.

## Remove the feature entirely (optional)

Do this when you are done with the setup for good.

```sh
pkexec sh -c '
  systemctl stop gwshare
  rm /etc/systemd/system/gwshare.service
  systemctl daemon-reload
  rm -r /usr/local/sbin/gwshare
  rm -rf /run/gwshare'
```

Keep the source in `~/dotfiles/modem/` for the next time.

## Other state

- `net.ipv4.ip_forward` was already 1 before this feature (KVM). Leave it.
  Reset it with `pkexec sysctl net.ipv4.ip_forward=0` only if you want;
  KVM bridging needs it back.
- The service is not enabled, so a reboot with the cable in does not start
  the share.
- Unplugging the ethernet cable restores the original state fully.
