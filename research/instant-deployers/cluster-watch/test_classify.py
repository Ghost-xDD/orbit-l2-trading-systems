#!/usr/bin/env python3
"""Unit tests for watch-list classification. No network."""
from __future__ import annotations

import unittest

from dashboard import classify_actions, classify_flow

HUBS = {
    "0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6",
    "0x0eaced04ec017ea0d9985b6bcd16657b5b2dac78",
}

ROSTER = {
    "seeds": [{"address": "0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff"}],
    "siblings": [
        {
            "address": "0xd124f5c41210d6bb15608c8cc5acfaec30885131",
            "pons_24d": 9,
            "instant_7d": 8,
        },
        {
            "address": "0x3a5796375171ab915a7a7799a95c67769d26ab5b",
            "pons_24d": 35,
            "instant_7d": 0,
        },
        {
            "address": "0x438fb54086fc71f9cb4343440164cd5d2655f3ea",
            "pons_24d": 24,
            "instant_7d": 0,
        },
    ],
}


def addrs(rows):
    return [r["address"] for r in rows]


class ClassifyFlowTests(unittest.TestCase):
    def test_held_bag(self):
        out = classify_flow(3.5, [], HUBS)
        self.assertEqual(out["flow"], "held")
        self.assertIsNone(out["forward_to"])

    def test_relay_forwards_drip(self):
        dest = "0x438fb54086fc71f9cb4343440164cd5d2655f3ea"
        out = classify_flow(2.97, [{"to": dest, "eth": 2.967}], HUBS)
        self.assertEqual(out["flow"], "relay")
        self.assertEqual(out["forward_to"], dest)

    def test_return_to_hub(self):
        hub = "0x0eaced04ec017ea0d9985b6bcd16657b5b2dac78"
        out = classify_flow(3.62, [{"to": hub, "eth": 2.85}], HUBS)
        self.assertEqual(out["flow"], "return_hub")
        self.assertEqual(out["forward_to"], hub)

    def test_small_spray_is_not_relay(self):
        out = classify_flow(10.0, [{"to": "0x" + "11" * 20, "eth": 0.4}], HUBS)
        self.assertEqual(out["flow"], "held")


class ClassifyActionsTests(unittest.TestCase):
    def test_in_window_launches_go_to_add(self):
        snap = {
            "all": [
                {
                    "address": "0xd124f5c41210d6bb15608c8cc5acfaec30885131",
                    "eth": 10.0,
                    "source": "drip",
                    "pons": 9,
                    "instant": 10,
                    "is_new": False,
                    "role": "known-sibling",
                    "flow": "held",
                }
            ]
        }
        act = classify_actions(snap, ROSTER)
        self.assertEqual(addrs(act["add"]), ["0xd124f5c41210d6bb15608c8cc5acfaec30885131"])
        self.assertEqual(act["watch"], [])

    def test_known_sibling_quiet_is_not_watch(self):
        snap = {
            "all": [
                {
                    "address": "0x3a5796375171ab915a7a7799a95c67769d26ab5b",
                    "eth": 3.62,
                    "source": "drip",
                    "pons": 0,
                    "instant": 0,
                    "is_new": False,
                    "role": "known-sibling",
                    "flow": "return_hub",
                    "forward_to": "0x0eaced04ec017ea0d9985b6bcd16657b5b2dac78",
                }
            ]
        }
        act = classify_actions(snap, ROSTER)
        self.assertEqual(act["add"], [])
        self.assertEqual(act["watch"], [])
        self.assertEqual(addrs(act["rest"]), ["0x3a5796375171ab915a7a7799a95c67769d26ab5b"])

    def test_relay_hop_is_not_next_identity(self):
        snap = {
            "all": [
                {
                    "address": "0x6ad10c704839760f5fdf5700f71186b13b5714b6",
                    "eth": 2.97,
                    "source": "drip",
                    "pons": 0,
                    "instant": 0,
                    "is_new": True,
                    "role": "new",
                    "flow": "relay",
                    "forward_to": "0x438fb54086fc71f9cb4343440164cd5d2655f3ea",
                }
            ]
        }
        act = classify_actions(snap, ROSTER)
        self.assertEqual(act["add"], [])
        self.assertEqual(act["watch"], [])
        self.assertIn("0x6ad10c704839760f5fdf5700f71186b13b5714b6", addrs(act["rest"]))

    def test_relay_dest_known_sibling_quiet_is_not_watch(self):
        snap = {
            "all": [
                {
                    "address": "0x438fb54086fc71f9cb4343440164cd5d2655f3ea",
                    "eth": 2.97,
                    "source": "relay_dest",
                    "pons": 0,
                    "instant": 0,
                    "is_new": False,
                    "role": "known-sibling",
                    "flow": "held",
                    "relayed_by": "0x6ad10c704839760f5fdf5700f71186b13b5714b6",
                }
            ]
        }
        act = classify_actions(snap, ROSTER)
        self.assertEqual(act["add"], [])
        self.assertEqual(act["watch"], [])

    def test_second_hop_relay_is_not_watch(self):
        snap = {
            "all": [
                {
                    "address": "0x2b9d165a8b126690ef59390bee41ee44d8043b7e",
                    "eth": 5.0,
                    "source": "relay_dest",
                    "pons": 0,
                    "instant": 0,
                    "is_new": True,
                    "role": "new",
                    "flow": "relay",
                    "forward_to": "0x438fb54086fc71f9cb4343440164cd5d2655f3ea",
                }
            ]
        }
        act = classify_actions(snap, ROSTER)
        self.assertEqual(act["add"], [])
        self.assertEqual(act["watch"], [])

    def test_fresh_held_bag_is_watch(self):
        snap = {
            "all": [
                {
                    "address": "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "eth": 3.5,
                    "source": "drip",
                    "pons": 0,
                    "instant": 0,
                    "is_new": True,
                    "role": "new",
                    "flow": "held",
                }
            ]
        }
        act = classify_actions(snap, ROSTER)
        self.assertEqual(addrs(act["watch"]), ["0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"])
        self.assertEqual(act["add"], [])


if __name__ == "__main__":
    unittest.main()
