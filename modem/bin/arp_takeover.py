#!/usr/bin/env python3
"""Answer ARP for the Helix gateway IP so LAN traffic lands on this box.

Usage: arp_takeover.py <iface> <gateway-ip>

No scapy needed: raw AF_PACKET socket. Replies to "who-has <gateway-ip>"
and sends periodic gratuitous ARP.

The frame builders below are pure functions (bytes in, bytes out) so the
tests in tests/gwshare/ can exercise the wire format without root.
"""
import fcntl
import socket
import struct
import sys
import time

GRATUITOUS_INTERVAL_S = 10
RECV_TIMEOUT_S = 1.0
BROADCAST_MAC = b"\xff" * 6
ZERO_IP = b"\x00" * 4

# Ethernet header: dst MAC 0:6, src MAC 6:12, ethertype 12:14 (0x0806 = ARP).
# ARP header starts at 14: hwtype 14:16, proto 16:18, hlen 18, plen 19,
# opcode 20:22, sender MAC 22:28, sender IP 28:32, target MAC 32:38,
# target IP 38:42.


def get_mac(iface: str) -> bytes:
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        info = fcntl.ioctl(s.fileno(), 0x8927, struct.pack("256s", iface.encode()[:15]))
        return info[18:24]
    finally:
        s.close()


def arp_reply_frame(frame: bytes, mymac: bytes, gw4: bytes):
    """Return the ARP reply frame for a request asking about gw4, else None.

    `frame` is a full Ethernet frame as received on the wire. The reply goes
    back to the requester's MAC and IP; anything that is not an ARP request
    for gw4 (other opcodes, other targets, non-ARP, short frames) is ignored.
    """
    if len(frame) < 42 or frame[12:14] != b"\x08\x06":
        return None
    opcode = struct.unpack("!H", frame[20:22])[0]
    if opcode != 1 or frame[38:42] != gw4:
        return None
    sender_mac, sender_ip = frame[22:28], frame[28:32]
    payload = struct.pack("!HHBBH6s4s6s4s", 1, 0x0800, 6, 4, 2, mymac, gw4, sender_mac, sender_ip)
    return sender_mac + mymac + struct.pack("!H", 0x0806) + payload


def gratuitous_frame(gw4: bytes, mymac: bytes) -> bytes:
    """A broadcast "I own gw4" announcement, sent periodically to keep the
    LAN's ARP caches pointed here after a restart or cache expiry."""
    # Target IP 0.0.0.0 and broadcast MAC: the RFC 5227 announcement shape.
    payload = struct.pack("!HHBBH6s4s6s4s", 1, 0x0800, 6, 4, 1, mymac, gw4, BROADCAST_MAC, ZERO_IP)
    return BROADCAST_MAC + mymac + struct.pack("!H", 0x0806) + payload


def main() -> None:
    if len(sys.argv) != 3:
        print(f"usage: {sys.argv[0]} <iface> <gateway-ip>", file=sys.stderr)
        raise SystemExit(2)
    iface, gw = sys.argv[1], sys.argv[2]
    mymac = get_mac(iface)
    gw4 = socket.inet_aton(gw)
    sock = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(0x0806))
    sock.bind((iface, 0))
    # A timeout keeps the loop ticking so the periodic gratuitous ARP goes
    # out even when no request arrives; without it recv() blocks forever.
    sock.settimeout(RECV_TIMEOUT_S)
    print(f"gwshare: answering ARP for {gw} as {mymac.hex(':')}", flush=True)

    last_grat = 0.0
    while True:
        try:
            data = sock.recv(65535)
        except socket.timeout:
            data = b""
        if data:
            reply = arp_reply_frame(data, mymac, gw4)
            if reply:
                sock.send(reply)
        now = time.time()
        if now - last_grat > GRATUITOUS_INTERVAL_S:
            last_grat = now
            sock.send(gratuitous_frame(gw4, mymac))


if __name__ == "__main__":
    main()