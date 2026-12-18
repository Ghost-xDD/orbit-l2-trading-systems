#!/usr/bin/env python3
"""Is `price_gap` measuring our disadvantage, or just the leader's own impact?

`filters::gate_simulated_fill` compares our REVM fill price against
`leader_price_weth`, which `watcher.rs` computes as `size_weth / token_amount` —
the leader's *average* price across their whole swap, i.e. an average over the
pool as it was being pushed. Our sim then runs against the pool *after* that push
landed. On a thin launchpad pool those are not the same quantity, and the
difference is the leader's own price impact, which no copytrader can ever avoid.

Every one of the 15 recorded `price_gap` rejections has our price ABOVE the
leader's, +25% to +85%, never once below. Genuine latency drift would scatter
both ways, so a one-sided distribution points at a definitional mismatch rather
than a market move. This script tests that directly.

For each rejected buy it pulls the leader's V3 `Swap` log and decodes
`sqrtPriceX96`, which the pool emits as the price *after* the swap settled. That
is the honest benchmark for a copier: the price a perfectly instant copy would
have faced. If our sim price sits close to that post-swap spot, the gate is
rejecting the leader's impact and is miscalibrated. If it sits well above, the
gate is catching real adverse drift and should stay.

Usage: python3 diagnose_price_gap.py
"""
from __future__ import annotations

import json
import subprocess
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SSM_PSQL = REPO / "deploy" / "ssm-psql.sh"
V3_SWAP = "0xc42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67"

SQL = """\\pset format unaligned
\\pset fieldsep '|'
\\pset tuples_only on
SELECT lower(t.tx_hash), lower(t.token), t.leader_price_weth::float8,
       t.our_revm_price_weth::float8, t.ws_to_sim_ms
FROM leader_trades t JOIN leaders l ON lower(l.address)=lower(t.leader)
WHERE t.side='buy' AND l.enabled AND t.gate_reason='price_gap'
  AND t.tx_hash IS NOT NULL AND t.our_revm_price_weth IS NOT NULL
ORDER BY t.created_at DESC;
"""


def rpc_url() -> str:
    return subprocess.run(
        ["aws", "ssm", "get-parameter", "--region", "us-east-1", "--with-decryption",
         "--name", "/radar/prod/ALCHEMY_RPC", "--query", "Parameter.Value", "--output", "text"],
        capture_output=True, text=True, check=True).stdout.strip()


URL = rpc_url()


def rpc(method: str, params: list):
    req = urllib.request.Request(
        URL, data=json.dumps({"jsonrpc": "2.0", "id": 1, "method": method,
                              "params": params}).encode(),
        headers={"content-type": "application/json"})
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.load(r).get("result")


def call(to: str, selector: str) -> str | None:
    return rpc("eth_call", [{"to": to, "data": selector}, "latest"])


def s256(x: int) -> int:
    return x - (1 << 256) if x >= (1 << 255) else x


def main() -> None:
    out = subprocess.run(["bash", str(SSM_PSQL)], input=SQL,
                         capture_output=True, text=True, check=True).stdout
    rows = [l.split("|") for l in out.splitlines() if l.startswith("0x") and "|" in l]
    print(f"{len(rows)} price_gap rejections with a recorded sim price\n")

    hdr = (f"{'tx':<12} {'leader_avg':>14} {'post_swap_spot':>15} {'our_sim':>14} "
           f"{'vs_leader':>10} {'vs_spot':>9}")
    print(hdr)
    print("-" * len(hdr))

    vs_leader_all, vs_spot_all = [], []
    for tx, token, leader_px, our_px, _sim_ms in rows:
        leader_px, our_px = float(leader_px), float(our_px)
        rec = rpc("eth_getTransactionReceipt", [tx])
        if not rec:
            continue

        spot = None
        for lg in rec["logs"]:
            if not lg["topics"] or lg["topics"][0].lower() != V3_SWAP:
                continue
            pool = lg["address"]
            t0 = call(pool, "0x0dfe1681")  # token0()
            t1 = call(pool, "0xd21220a7")  # token1()
            if not t0 or not t1:
                continue
            t0a, t1a = "0x" + t0[-40:], "0x" + t1[-40:]
            if token not in (t0a, t1a):
                continue  # a different pool's swap riding in the same tx
            d = lg["data"][2:]
            sqrt_p = int(d[128:192], 16)
            dec0 = int(call(t0a, "0x313ce567") or "0x12", 16)
            dec1 = int(call(t1a, "0x313ce567") or "0x12", 16)
            # (sqrtPriceX96 / 2**96)**2 is token1-per-token0 in raw units.
            p10 = (sqrt_p / (1 << 96)) ** 2 * 10 ** (dec0 - dec1)
            # Express as WETH per token, whichever side the token sits on.
            spot = p10 if token == t0a else (1 / p10 if p10 else None)
            break

        if not spot or not leader_px:
            print(f"{tx[:10]:<12} {leader_px:>14.4e} {'n/a':>15} {our_px:>14.4e}")
            continue

        vs_leader = 100 * (our_px - leader_px) / leader_px
        vs_spot = 100 * (our_px - spot) / spot
        vs_leader_all.append(vs_leader)
        vs_spot_all.append(vs_spot)
        print(f"{tx[:10]:<12} {leader_px:>14.4e} {spot:>15.4e} {our_px:>14.4e} "
              f"{vs_leader:>+9.1f}% {vs_spot:>+8.1f}%")

    if vs_spot_all:
        n = len(vs_spot_all)
        print("\n" + "=" * 72)
        print(f"vs leader average fill : mean {sum(vs_leader_all)/n:+.1f}%  "
              f"median {sorted(vs_leader_all)[n//2]:+.1f}%  "
              f"({sum(1 for x in vs_leader_all if x > 25)}/{n} over the 2500bps gate)")
        print(f"vs post-swap pool spot : mean {sum(vs_spot_all)/n:+.1f}%  "
              f"median {sorted(vs_spot_all)[n//2]:+.1f}%  "
              f"({sum(1 for x in vs_spot_all if x > 25)}/{n} over the 2500bps gate)")
        print("=" * 72)


if __name__ == "__main__":
    main()
