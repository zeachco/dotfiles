# Setup: share the box's wifi internet with the Helix gateway LAN

## What this does

The box's wifi (`wlp192s0`, SSID `no`, 10.22.11.0/24) is the internet uplink.
The Videotron Helix Fi gateway owns the LAN (10.0.0.0/24, gateway 10.0.0.1).
The gateway's fiber WAN is dead, so its LAN has no internet.

The Videotron gateway locks its DHCP settings. You cannot disable its DHCP,
and you do not need to. This setup changes nothing on the gateway:

- The box aliases the gateway IP (10.0.0.1) on its wired port (`enp191s0`).
- A small service answers ARP for 10.0.0.1, so LAN traffic for the
  "gateway" lands on the box.
- The box NATs that traffic out on wifi.
- The box forwards DNS for 10.0.0.1 to 1.1.1.1 and 9.9.9.9 (dnsmasq).

Devices keep their existing leases and keep using 10.0.0.1 as gateway and
DNS. They do not need to reconnect.

## Prerequisites

- Cable: box port (`enp191s0`) to a LAN port of the gateway
  (not the fiber/ONT port).
- Gateway powered on and booted.
- Box wifi connected to `no` and working
  (check: `ping -c1 1.1.1.1` from the box).

## Install (new box, one time)

```sh
pkexec sh -c '
  install -d -m 755 /usr/local/sbin/gwshare
  install -m 755 ~/dotfiles/modem/bin/arp_takeover.py \
    ~/dotfiles/modem/bin/setup.sh \
    ~/dotfiles/modem/bin/run.sh \
    ~/dotfiles/modem/bin/teardown.sh /usr/local/sbin/gwshare/
  install -m 644 ~/dotfiles/modem/gwshare.service /etc/systemd/system/
  systemctl daemon-reload'
```

The service is NOT enabled. It does not start on boot.

## Start

1. Check the wired link and lease:

   ```sh
   ip -br -4 addr show enp191s0
   ```

   Expected: `10.0.0.x/24`. If there is no address:

   - Check the cable and the port.
   - Probe the gateway at L2:

     ```sh
     pkexec ip addr add 10.0.0.100/24 dev enp191s0
     pkexec arping -I enp191s0 -c 5 10.0.0.1
     pkexec ip addr del 10.0.0.100/24 dev enp191s0
     ```

     No ARP reply means the gateway is not alive at L2. Power-cycle it:
     unplug power for 30 s, plug back in, wait 2 min, repeat.
   - If the gateway answers ARP but never gives a DHCP lease, start
     anyway: `setup.sh` falls back to a static 10.0.0.100/24.

2. Start the share:

   ```sh
   pkexec systemctl start gwshare
   ```

3. Verify:

   ```sh
   systemctl status gwshare                # active (running)
   ip -br -4 addr show enp191s0            # shows 10.0.0.x/24 AND 10.0.0.1/32
   ip route                                # default: wifi (10.22.11.166) must stay primary
   ping -c2 10.0.0.1                       # answered by the box
   pkexec iptables -t nat -S POSTROUTING   # MASQUERADE line for 10.0.0.0/24
   ```

   From a device on the gateway wifi or LAN:

   ```sh
   ping -c2 10.0.0.1
   ping -c2 1.1.1.1
   ```

   Then open a web page on that device.

## Stop

See `teardown.md`. Short version: `pkexec systemctl stop gwshare`.

## Notes

- While running, the gateway admin page (10.0.0.1) is shadowed by the box.
  Stop the service before touching the gateway admin.
- Throughput is limited by the box's wifi (currently 2.4 GHz ch 6).
- IPv6 on the gateway segment is useless while the fiber WAN is down.
  The setup flushes it on `enp191s0`.
- The box's own traffic stays on wifi: the wired default route is demoted
  to metric 900 (wifi is metric 600).
- State file while running: `/run/gwshare/state`
  (iface, gateway, net, box ip, static flag).
