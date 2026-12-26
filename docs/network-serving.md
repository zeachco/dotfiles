# Serving the main model server on the network

The main server is the llama.cpp router on port `7070`
(`llama-router.service`). It serves every model in `~/models/llama`.
The `los` daemon on port `7080` serves the `auto` alias and stays on
loopback. It is not a network endpoint.

Three settings make the router reachable from another device:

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

The `los` daemon on `:7080` stays on `127.0.0.1` on purpose. The alias is
a local convenience. The router is the LAN endpoint.

## 2. Allow the LAN subnet in the firewall

The box runs ufw with default-deny incoming. Find the LAN subnet first:

```sh
ip -4 addr show scope global
```

On this box the wifi address is `192.168.10.124/24`, so the subnet is
`192.168.10.0/24`. Add the rule for it:

```sh
pkexec ufw allow from 192.168.10.0/24 to any port 7070 proto tcp
```

`sudo` works too. Use `pkexec` when the terminal cannot ask for a
password; a desktop polkit dialog asks for it instead.

The router binds `::`, so also allow the IPv6 link-local range:

```sh
pkexec ufw allow from fe80::/10 to any port 7070 proto tcp
```

Check the rules:

```sh
pkexec ufw status
```

The rules persist in `/etc/ufw/user.rules` and `/etc/ufw/user6.rules`.
To remove one, run `ufw delete` with the same arguments. A rule for another
subnet does not open the router; this box also has an old `10.0.0.0/24`
rule that does not match its LAN.

`--host ::` does not open a hole in ufw by itself. Both steps are needed.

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
```

Read the result, do not assume:

| What you see | What it means |
| --- | --- |
| `200` | the name, the route, the listener, and the firewall work |
| timeout | a firewall rule drops the packet; check ufw for this subnet |
| connection refused | the listener is missing or bound to loopback |
| name not found | mDNS did not resolve; check `avahi-daemon` on both sides |

`ping ai.local` proves only ICMP. It does not prove that TCP port 7070 is
open.

## Security

The router has no authentication. Anyone on the same LAN can list the
models, load a model, and send prompts. Use a trusted LAN, or add a
network rule that narrows the source.

The `auto` alias (`:7080`) and its slot leases are loopback-only. Remote
clients talk to the router and name a concrete model.
