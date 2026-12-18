"""Are V4 leader trades single-hop WETH<->token, or multi-hop legs?

`venues::extract` tags a trade `venue=v4` when it sees a V4 `Swap` log in
the receipt. That says nothing about whether the *whole* trade was a single
V4 hop we could copy directly. The hook survey turned up pools where
neither currency is WETH or native ETH, which is only reachable via a
multi-hop route — so count the swap legs per receipt and check whether the
V4 pool actually touches WETH/native.

Multi-hop routes are an explicit non-goal of the V4 plan (§9, parent §3),
so this decides how much of the observed V4 flow Phase 2 can really copy.
"""

import json
import os
import subprocess
import sys
from collections import Counter

RPC = os.environ["RPC"]
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
NATIVE = "0x" + "00" * 20
POOL_MANAGER = "0x8366a39CC670B4001A1121B8F6A443A643e40951"

V2_SWAP = "0xd78ad95fa46c994b6551d0da85fc275fe613ce37657fb8d5e3d130840159d822"
V3_SWAP = "0xc42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67"
V4_SWAP = "0x40e9cecb9f5f1f1c5b9c97dec2917b7ee92e57ba5563708daca94dd84ad7112f"
INITIALIZE = "0xdd466e674ea557f56295e2d0218a125ea4b4f0f6f3307b95f85e6110838d6438"

_key_cache = {}


def cast(*args):
    return subprocess.run(
        ["cast", *args, "--rpc-url", RPC], capture_output=True, text=True, check=True
    ).stdout.strip()


def pool_key(pool_id):
    if pool_id in _key_cache:
        return _key_cache[pool_id]
    logs = json.loads(
        cast("logs", "--from-block", "0", "--to-block", "latest",
             "--address", POOL_MANAGER, INITIALIZE, pool_id, "--json")
    )
    key = None
    for log in logs:
        t = log["topics"]
        if t[1].lower() == pool_id:
            key = ("0x" + t[2][-40:], "0x" + t[3][-40:])
            break
    _key_cache[pool_id] = key
    return key


def main():
    txs = [l.strip() for l in sys.stdin if l.strip()]
    shapes = Counter()
    for tx in txs:
        receipt = json.loads(cast("receipt", tx, "--json"))
        legs = Counter()
        v4_pools = []
        for log in receipt["logs"]:
            t = (log.get("topics") or [None])[0]
            if not t:
                continue
            t = t.lower()
            if t == V2_SWAP:
                legs["v2"] += 1
            elif t == V3_SWAP:
                legs["v3"] += 1
            elif t == V4_SWAP:
                legs["v4"] += 1
                v4_pools.append(log["topics"][1].lower())

        touches_weth = False
        for pid in v4_pools:
            key = pool_key(pid)
            if key and any(c in (WETH, NATIVE) for c in key):
                touches_weth = True

        total_legs = sum(legs.values())
        shape = (
            f"legs={total_legs} ({'+'.join(f'{k}x{v}' for k, v in sorted(legs.items()))})"
            f"  v4_pool_touches_weth_or_native={touches_weth}"
        )
        shapes[shape] += 1
        print(f"{tx[:14]}…  {shape}")

    print("\n=== route shapes across V4-tagged leader trades ===")
    for shape, n in shapes.most_common():
        print(f"{n:3d}  {shape}")


if __name__ == "__main__":
    main()
