#!/usr/bin/env python3
"""Wire-format tests for modem/bin/arp_takeover.py.

Pure parsing/building only — no sockets, no root. Run:
    python3 -B tests/gwshare/test_arp_takeover.py
"""
import struct
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "modem" / "bin"))
import arp_takeover  # noqa: E402

GW = arp_takeover.socket.inet_aton("10.0.0.1")
MY_MAC = b"\xaa\xbb\xcc\xdd\xee\xff"
REQ_MAC = b"\x11\x22\x33\x44\x55\x66"
REQ_IP = arp_takeover.socket.inet_aton("10.0.0.254")


def make_frame(ethertype: int, arp: bytes) -> bytes:
    return b"\x00" * 6 + REQ_MAC + struct.pack("!H", ethertype) + arp


def arp_packet(opcode: int, sender_mac: bytes, sender_ip: bytes,
               target_mac: bytes, target_ip: bytes) -> bytes:
    # "!" = network byte order, same as the module under test.
    return struct.pack("!HHBBH6s4s6s4s", 1, 0x0800, 6, 4, opcode,
                       sender_mac, sender_ip, target_mac, target_ip)


class ArpReplyFrameTest(unittest.TestCase):
    def test_replies_to_request_for_gateway(self):
        req = make_frame(0x0806, arp_packet(1, REQ_MAC, REQ_IP, b"\x00" * 6, GW))
        reply = arp_takeover.arp_reply_frame(req, MY_MAC, GW)
        self.assertIsNotNone(reply)
        self.assertEqual(len(reply), 42)
        # Ethernet: addressed back to the requester.
        self.assertEqual(reply[0:6], REQ_MAC)
        self.assertEqual(reply[6:12], MY_MAC)
        self.assertEqual(reply[12:14], b"\x08\x06")
        # ARP: reply, we own the gateway IP, the requester learns our MAC.
        # Absolute frame offsets: opcode 20:22, sender MAC 22:28,
        # sender IP 28:32, target MAC 32:38, target IP 38:42.
        self.assertEqual(struct.unpack("!H", reply[20:22])[0], 2)
        self.assertEqual(reply[22:28], MY_MAC)
        self.assertEqual(reply[28:32], GW)
        self.assertEqual(reply[32:38], REQ_MAC)
        self.assertEqual(reply[38:42], REQ_IP)

    def test_ignores_request_for_another_ip(self):
        req = make_frame(0x0806, arp_packet(1, REQ_MAC, REQ_IP, b"\x00" * 6,
                                            arp_takeover.socket.inet_aton("10.0.0.99")))
        self.assertIsNone(arp_takeover.arp_reply_frame(req, MY_MAC, GW))

    def test_ignores_arp_reply(self):
        req = make_frame(0x0806, arp_packet(2, REQ_MAC, REQ_IP, MY_MAC, GW))
        self.assertIsNone(arp_takeover.arp_reply_frame(req, MY_MAC, GW))

    def test_ignores_non_arp_frame(self):
        req = make_frame(0x0800, b"\x00" * 28)
        self.assertIsNone(arp_takeover.arp_reply_frame(req, MY_MAC, GW))

    def test_ignores_short_frame(self):
        self.assertIsNone(arp_takeover.arp_reply_frame(b"\xff" * 20, MY_MAC, GW))

    def test_ignores_inarp_reply(self):
        # Only ARP requests (opcode 1) for the gateway get a reply.
        req = make_frame(0x0806, arp_packet(3, REQ_MAC, REQ_IP, b"\x00" * 6, GW))
        self.assertIsNone(arp_takeover.arp_reply_frame(req, MY_MAC, GW))


class GratuitousFrameTest(unittest.TestCase):
    def test_announces_gateway_to_broadcast(self):
        frame = arp_takeover.gratuitous_frame(GW, MY_MAC)
        self.assertEqual(len(frame), 42)
        self.assertEqual(frame[0:6], arp_takeover.BROADCAST_MAC)
        self.assertEqual(frame[6:12], MY_MAC)
        self.assertEqual(struct.unpack("!H", frame[20:22])[0], 1)
        self.assertEqual(frame[22:28], MY_MAC)
        self.assertEqual(frame[28:32], GW)
        self.assertEqual(frame[38:42], b"\x00" * 4)  # RFC 5227: target IP 0.0.0.0


class WireFormatRegressionTest(unittest.TestCase):
    """The 2026-12-14 fix: the old code read the ethertype at 14:16 and the
    ARP header at 22:42, so it never answered anything and crashed on the
    first frame it did see (missing target-MAC argument in the gratuitous
    call). These pin the correct offsets against a hand-built frame."""

    def test_ethertype_sits_at_12_14(self):
        req = make_frame(0x0806, arp_packet(1, REQ_MAC, REQ_IP, b"\x00" * 6, GW))
        self.assertEqual(req[12:14], b"\x08\x06")
        self.assertNotEqual(req[14:16], b"\x08\x06")
        self.assertIsNotNone(arp_takeover.arp_reply_frame(req, MY_MAC, GW))

    def test_opcode_sits_at_20_22(self):
        req = make_frame(0x0806, arp_packet(1, REQ_MAC, REQ_IP, b"\x00" * 6, GW))
        self.assertEqual(struct.unpack("!H", req[20:22])[0], 1)
        self.assertEqual(struct.unpack("!H", req[28:30])[0], 2560)  # old code's wrong slot


if __name__ == "__main__":
    unittest.main(verbosity=2)