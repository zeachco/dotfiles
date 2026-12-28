# Serving the model servers on the network

The llama.cpp router on port `7070` (`llama-router.service`) serves every model
in `~/models/llama`. The `los` daemon on port `7080` serves the `auto` alias
and its tiers, the slot leases and the request log. Both are network
endpoints: remote clients point at `ai.local:7080` for `auto`, or at
`ai.local:7070` for a concrete model.

Three settings make a port reachable from another device:

1. a bind address that is not loopback;
2. a firewall rule that allows the LAN subnet;
3. a name that the other devices can resolve (mDNS).

Do all three. A missing firewall rule looks healthy on the box: the
port is open locally and `ping` works, but every other device times out.

## 1. Bind the router to the network

`llamacpp/archlinux/llama-router.service` starts the router with
`--host ::` and `--port 7070`. This is a dual-stack bind. cpp-httplib
binds `::` with `IPV6_V6ONLY=0`, so one socket accepts IPv4 and IPv6. The
`net.ipv6.bindv6only` sysctl is `0` on this box.

Use `--host 0.0.0.0` only if you want IPv4-only. A loopback address
(`127.0.0.1`) serves the box alone.

After a change to the unit, apply it:

```sh
systemctl --user daemon-reload
systemctl --user restart llama-router.service
ss -tlnp | grep 7070
```

The listener shows `*:7070` for the dual-stack bind, or `0.0.0.0:7070`
for the IPv4-only bind.

`llamacpp/los/los.service` sets `AUTOROUTER_HOST=::` for the `los` daemon, so
its request path on `:7080` is also dual-stack. The code default stays
`127.0.0.1` for a bare `los daemon`; the unit is what exposes the port.

Apply it and check both listeners:

```sh
systemctl --user daemon-reload
systemctl --user restart los.service
ss -tlnp | grep -E '7070|7080'
```

Both listeners show `*:7070` and `*:7080` for the dual-stack bind.

## 2. Allow the LAN subnet in the firewall

The box runs ufw with default-deny incoming. Find the LAN subnet first:

```sh
ip -4 addr show scope global
```

On this box the wifi address is `192.168.10.124/24`, so the subnet is
`192.168.10.0/24`. Add the rules for both ports:

```sh
pkexec ufw allow from 192.168.10.0/24 to any port 7070 proto tcp
pkexec ufw allow from 192.168.10.0/24 to any port 7080 proto tcp
```

`sudo` works too. Use `pkexec` when the terminal cannot ask for a
password; a desktop polkit dialog asks for it instead.

Both units bind `::`, so also allow the IPv6 link-local range:

```sh
pkexec ufw allow from fe80::/10 to any port 7070 proto tcp
pkexec ufw allow from fe80::/10 to any port 7080 proto tcp
```

`llamacpp/los/setup.sh` installs the `:7080` rules itself on each setup run
when ufw is enabled and a rule is missing, from the default route's subnet.
The `:7070` rules are still added by hand.

Check the rules:

```sh
pkexec ufw status
```

The rules persist in `/etc/ufw/user.rules` and `/etc/ufw/user6.rules`.
To remove one, run `ufw delete` with the same arguments. A rule for another
subnet does not open the router; this box also has an old `10.0.0.0/24`
rule that does not match its LAN.

A dual-stack bind does not open a hole in ufw by itself. Both steps are needed.

## 3. Resolve the name

Avahi publishes the box as `<hostname>.local`. The hostname here is `ai`,
so the name is `ai.local`. The `iph` shell helper prints
`"$(hostname).local"`.

Check the name from the other device:

```sh
getent hosts ai.local
```

The box also publishes an IPv6 link-local (`fe80::`) record. Some
clients use it and some use the IPv4 record. The dual-stack bind and
the `fe80::/10` rule cover both.

## 4. Verify from another device

Run this from a second machine on the same LAN:

```sh
curl -s -o /dev/null -w '%{http_code}\n' http://ai.local:7070/health
```

The answer is `200`. Then list the models:

```sh
curl -s http://ai.local:7070/v1/models
curl -s -o /dev/null -w '%{http_code}\n' http://ai.local:7080/health
curl -s http://ai.local:7080/v1/models
```

The `:7080` model list is `auto` and the `auto-*` tiers. Read the result, do
not assume:

| What you see | What it means |
| --- | --- |
| `200` | the name, the route, the listener, and the firewall work |
| timeout | a firewall rule drops the packet; check ufw for this subnet |
| connection refused | the listener is missing or bound to loopback |
| name not found | mDNS did not resolve; check `avahi-daemon` on both sides |

`ping ai.local` proves only ICMP. It does not prove that a TCP port is
open.

## Federating two boxes

One los box (the hub) can serve the models of another box as its own. The hub
polls the remote's `:7080` (`GET /v1/peers`) and forwards requests for the
remote's models there, so the only port the hub needs on the remote is `:7080`.
The remote's router (`:7070`) stays local to the remote: the remote's own los
reaches it on loopback.

Do the three settings above for `:7080` on the remote -- bind, firewall, name --
then point the hub at it:

```sh
los remote add http://remote.local:7080 <name>
los remote test <name>
los remotes
```

`<name>` is the label the hub gives the box: it appears in the `peer` field of
`/v1/models` and in the serve-from pin. The remote must run a los new enough to
serve `/v1/peers`; an older one is marked `unsupported` and skipped, which is
never fatal. The hub holds no model files for a remote model and downloads
nothing -- the remote serves what it already has. When both boxes list the same
id, choose the server with `los serve-from <model> <name>` (the default is
local-wins).

Federation carries the same caution as the ports above: no authentication and
no TLS. Keep it to a trusted LAN.

## Security

The servers have no authentication. Anyone on the same LAN can list the
models, load a model, send prompts, and claim slot leases on `:7080`. Use
a trusted LAN, or add a network rule that narrows the source.
