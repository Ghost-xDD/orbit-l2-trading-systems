"""How much of the observed V4 leader flow is actually single-hop copyable?

The V4 plan sized the opportunity as "V4 is the largest venue by leader
notional" — but `venue=v4` only means a V4 `Swap` log appeared somewhere in
the receipt. A multi-leg aggregator route through V3+V4 pools that never
touches WETH gets the same tag as a clean single-hop WETH->token V4 swap,
and only the latter is copyable by the single-hop `RadarSwapperV4` that
Phase 2 proposes (multi-hop is an explicit non-goal, §9 / parent §3).

Splits observed V4 flow by *notional* into:
  - single-hop, WETH/native-quoted  -> Phase 2 can copy this
  - everything else                 -> needs multi-hop RoutePlan

Input: CSV of `tx_hash,leader_size_weth` on stdin (from prod leader_trades).
"""

import json
import os
import subprocess
import sys
from collections import defaultdict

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


def pool_currencies(pool_id):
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


def classify(tx):
    receipt = json.loads(cast("receipt", tx, "--json"))
    legs = 0
    v4_pools = []
    for log in receipt["logs"]:
        topics = log.get("topics") or []
        if not topics:
            continue
        t = topics[0].lower()
        if t in (V2_SWAP, V3_SWAP):
            legs += 1
        elif t == V4_SWAP:
            legs += 1
            v4_pools.append(topics[1].lower())

    if legs == 1 and len(v4_pools) == 1:
        cur = pool_currencies(v4_pools[0])
        if cur and any(c in (WETH, NATIVE) for c in cur):
            quote = "native-ETH" if NATIVE in cur else "WETH"
            return f"single-hop V4, {quote}-quoted  [COPYABLE by Phase 2]"
        return "single-hop V4, no WETH/native side  [needs multi-hop]"
    return f"multi-leg route ({legs} legs)  [needs multi-hop RoutePlan]"


def main():
    rows = {}
    for line in sys.stdin:
        line = line.strip()
        if not line or "," not in line:
            continue
        tx, size = line.split(",", 1)
        try:
            rows[tx] = float(size)
        except ValueError:
            continue

    buckets = defaultdict(lambda: {"trades": 0, "weth": 0.0})
    for tx, size in rows.items():
        b = buckets[classify(tx)]
        b["trades"] += 1
        b["weth"] += size

    total_trades = sum(b["trades"] for b in buckets.values())
    total_weth = sum(b["weth"] for b in buckets.values())
    print(f"{total_trades} V4-tagged leader trades, {total_weth:.3f} WETH total\n")
    for label, b in sorted(buckets.items(), key=lambda kv: -kv[1]["weth"]):
        pct_t = 100 * b["trades"] / total_trades if total_trades else 0
        pct_w = 100 * b["weth"] / total_weth if total_weth else 0
        print(f"{b['trades']:3d} trades ({pct_t:4.0f}%)   {b['weth']:7.3f} WETH ({pct_w:4.0f}%)   {label}")


if __name__ == "__main__":
    main()
