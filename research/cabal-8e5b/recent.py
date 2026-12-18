#!/usr/bin/env python3
"""What did the desk do since SINCE? Buys by token, hub fundings, big ETH moves.

Never prints RPC URLs or keys.
"""
from __future__ import annotations

import json
import sys
from collections import defaultdict
from pathlib import Path

import expand as e

OUT = Path(__file__).resolve().parent / "out"
SINCE = sys.argv[1] if len(sys.argv) > 1 else "2026-10-03T14:00:00"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
USDG = "0x5fc5360d0400a0fd4f2af552add042d716f1d168"
HUBS = {
    "0xe029f0e0cca8fbe9d8865c69e0484819d783a7d3": "e029 hub",
    "0xb6e20c2291e5f373188c6efdd5ae328d4515a9a3": "b6e2 bank",
    "0x700435153a33349c6b4cbf511113a0d866bece1a": "7004",
    "0xeb1fecfdde58cfae2375a19b0f0ef29967820b31": "eb1f shuttle",
    "0x95c06537767ea15047701e857b7c30eb9e967621": "95c0",
    "0xd0c9d75c143bc7e42343a985d3b8cfd8ac2dc144": "d0c9",
    "0xbd48b04d4754aff4c1125f32989670e928d39e81": "bd48",
    "0x82c1e7ea879caa60b2e884b2b30e152042e39da5": "82c1 pot",
    "0x375cdf9a99a752a2bccd4f3e4c38e5542a3f62ea": "375c",
    "0xb62795c01d7ca529b972504988b4011d675165e8": "b627",
}


def erc20_in(addr: str):
    rows, page = [], None
    for _ in range(6):
        params = {
            "toAddress": addr,
            "category": ["erc20"],
            "order": "desc",
            "maxCount": "0x3e8",
            "fromBlock": hex(e.FROM_BLOCK),
            "toBlock": "latest",
            "withMetadata": True,
        }
        if page:
            params["pageKey"] = page
        res = e.rpc("alchemy_getAssetTransfers", [params]) or {}
        rows.extend(res.get("transfers") or [])
        page = res.get("pageKey")
        if not page:
            break
    return rows


def main():
    latest = int(e.rpc("eth_blockNumber", []), 16)
    # find start block by walking back from SINCE estimate (10 blocks/s)
    from datetime import datetime, timezone

    t0 = datetime.fromisoformat(SINCE).replace(tzinfo=timezone.utc)
    now = datetime.now(timezone.utc)
    secs = (now - t0).total_seconds()
    e.FROM_BLOCK = max(0, latest - int(secs * 10) - 20_000)
    print(f"latest block {latest}, window {secs/3600:.1f}h from {SINCE}Z", flush=True)

    roster = [r["address"].lower() for r in json.loads((OUT / "roster.json").read_text())]
    members = set(roster)
    watch = sorted(members | set(HUBS))

    buys_by_tok = defaultdict(list)
    fundings = []
    big = []
    per_wallet = {}
    for a in watch:
        outs, _ = e.transfers(a, "fromAddress")
        outs = [r for r in outs if e.ts(r) >= SINCE]
        mine = {}
        n_buys = 0
        for r in outs:
            to = (r.get("to") or "").lower()
            v = e.val(r)
            h = (r.get("hash") or "").lower()
            if to in e.ROUTERS and v >= e.MIN_BUY_ETH:
                mine[h] = (e.ts(r), v, int(r["blockNum"], 16), to)
                n_buys += 1
            elif to and to not in e.ROUTERS and to not in e.IGNORE:
                if e.LINK_MIN <= v <= e.LINK_MAX and a in HUBS and to not in members:
                    fundings.append((e.ts(r), HUBS[a], a, to, v))
                if v >= 0.5:
                    big.append((e.ts(r), a, to, v))
        per_wallet[a] = n_buys
        if mine:
            for r in erc20_in(a):
                h = (r.get("hash") or "").lower()
                if h not in mine:
                    continue
                c = ((r.get("rawContract") or {}).get("address") or "").lower()
                if c in (WETH, USDG, ""):
                    continue
                ts, v, blk, router = mine[h]
                buys_by_tok[c].append((ts, blk, a, v, r.get("asset"), router))

    print(f"\nwallets with buys in window: {sum(1 for v in per_wallet.values() if v)} of {len(watch)}")
    print(f"tokens bought: {len(buys_by_tok)}")
    rows = []
    for tok, evs in buys_by_tok.items():
        evs.sort()
        ms = {x[2] for x in evs}
        rows.append((evs[0][0], tok, evs, ms))
    rows.sort()
    print("\n=== TOKENS (oldest first)  members / total ETH / first buy ===")
    for ts, tok, evs, ms in rows:
        sym = evs[0][4]
        eth = sum(x[3] for x in evs)
        blks = sorted({x[1] for x in evs})
        span = blks[-1] - blks[0]
        names = ",".join(sorted(m[2:6] for m in ms))
        print(f"{ts[5:16]}Z {str(sym)[:12]:12} {tok}  members={len(ms):2} eth={eth:5.2f} span={span:4}blk  [{names}]")

    print("\n=== HUB FUNDING TO NEW ADDRESSES (0.02-6 ETH) ===")
    for ts, label, a, to, v in sorted(fundings):
        print(f"{ts[5:16]}Z {label:12} -> {to}  {v:.3f}")
    if not fundings:
        print("  none")

    print("\n=== ETH MOVES >= 0.5 ===")
    for ts, a, to, v in sorted(big):
        print(f"{ts[5:16]}Z {a[:10]} -> {to}  {v:.3f}")
    if not big:
        print("  none")

    print("\n=== BUYS PER WALLET ===")
    for a, n in sorted(per_wallet.items(), key=lambda x: -x[1]):
        if n:
            print(f"  {a} {n}")


if __name__ == "__main__":
    main()
