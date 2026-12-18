#!/usr/bin/env python3
"""Who buys first? Per-token buy order across confirmed desk members.

Scout signature: first on tokens that several members buy, in a smaller clip
than the members that follow. Never prints RPC URLs or keys.
"""
from __future__ import annotations

import json
import statistics
import time
from collections import defaultdict
from pathlib import Path

import expand as e

OUT = Path(__file__).resolve().parent / "out"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
USDG = "0x5fc5360d0400a0fd4f2af552add042d716f1d168"

REJECT = {
    "0x3d90e59212b2382de80eca721efbda673574253a",
    "0x6a1e3ffebad7fbb62c754f5b0e9b0ed6d7cce3f0",
    "0x209e8af5d8c21d900d0b8cd777dbe6bf8f9cfe86",
    "0x9e7042a50c55fdb64eb267aa5815291e2c1f7cdd",
    "0xa9047b5bc6bb89e2e935abc3a7461526ac551882",
    "0x8139bcc3ab093f1c2fe8359256e3443864f31816",
    "0x65cf4ed02cebbffcbbc0878762ebeb18070a39a5",
}


def erc20_in(addr: str, max_pages: int = 8):
    rows, page = [], None
    for _ in range(max_pages):
        params = {
            "toAddress": addr,
            "category": ["erc20"],
            "order": "desc",
            "maxCount": "0x3e8",
            "fromBlock": hex(e.FROM_BLOCK),
            "toBlock": "latest",
            "withMetadata": False,
        }
        if page:
            params["pageKey"] = page
        res = e.rpc("alchemy_getAssetTransfers", [params]) or {}
        rows.extend(res.get("transfers") or [])
        page = res.get("pageKey")
        if not page:
            break
        time.sleep(0.03)
    return rows


def main():
    w = json.loads((OUT / "watchlist.json").read_text())
    members = [r["address"] for r in w["traders"] if r["address"] not in REJECT]
    print("members", len(members), flush=True)

    buys = defaultdict(list)  # token -> [(block, ts_idx, member, eth, hash)]
    for i, a in enumerate(members):
        outs, _ = e.transfers(a, "fromAddress")
        mine = {}
        for r in outs:
            to = (r.get("to") or "").lower()
            v = e.val(r)
            if to in e.ROUTERS and v >= e.MIN_BUY_ETH:
                mine[(r.get("hash") or "").lower()] = (int(r["blockNum"], 16), v)
        toks = {}
        for r in erc20_in(a):
            h = (r.get("hash") or "").lower()
            if h not in mine:
                continue
            c = ((r.get("rawContract") or {}).get("address") or "").lower()
            if c in (WETH, USDG, ""):
                continue
            toks[h] = c
        for h, (blk, v) in mine.items():
            c = toks.get(h)
            if c:
                buys[c].append((blk, a, v, h))
        print(f"[{i+1:2}/{len(members)}] {a[:10]} buys={len(mine)} mapped={len(toks)}", flush=True)

    # first buy per (token, member)
    per = defaultdict(lambda: defaultdict(list))
    for tok, evs in buys.items():
        for blk, a, v, h in sorted(evs):
            per[tok][a].append((blk, v))

    (OUT / "scout_buys.json").write_text(
        json.dumps({t: [list(x) for x in v] for t, v in buys.items()})
    )
    stat = {
        a: {"tokens": 0, "multi": 0, "first": 0, "tie": 0, "clips_first": [], "clips_follow": [], "lead": []}
        for a in members
    }
    shared_tokens = 0
    for tok, byw in per.items():
        for a, lst in byw.items():
            stat[a]["tokens"] += 1
        if len(byw) < 2:
            continue
        shared_tokens += 1
        firsts = {a: lst[0] for a, lst in byw.items()}
        min_blk = min(b for b, _ in firsts.values())
        at_min = [a for a, (b, _) in firsts.items() if b == min_blk]
        later = sorted(b for b, _ in firsts.values() if b > min_blk)
        for a, (blk, v) in firsts.items():
            stat[a]["multi"] += 1
            if blk == min_blk and len(at_min) == 1:
                stat[a]["first"] += 1
                stat[a]["clips_first"].append(v)
                if later:
                    stat[a]["lead"].append(later[0] - blk)
            elif blk == min_blk:
                stat[a]["tie"] += 1
            else:
                stat[a]["clips_follow"].append(v)

    def med(x):
        return statistics.median(x) if x else 0.0

    print(f"\ntokens with >=1 mapped buy: {len(per)}   bought by 2+ members: {shared_tokens}\n")
    print(f"{'wallet':44} {'shared':>6} {'1st':>4} {'tie':>4} {'late':>4} {'1st%':>5} {'leadblk':>7} {'clip1st':>7} {'clipLate':>8}")
    rows = []
    for a, s in stat.items():
        if s["multi"] == 0:
            continue
        pct = 100 * s["first"] / s["multi"]
        rows.append((pct, a, s))
    rows.sort(key=lambda t: (-t[0], -t[2]["multi"]))
    for pct, a, s in rows:
        late = s["multi"] - s["first"] - s["tie"]
        print(
            f"{a:44} {s['multi']:6} {s['first']:4} {s['tie']:4} {late:4} {pct:4.0f}% "
            f"{med(s['lead']):7.0f} {med(s['clips_first']):7.3f} {med(s['clips_follow']):8.3f}"
        )
    (OUT / "scout_check.json").write_text(
        json.dumps({a: {**s, "clips_first": None, "clips_follow": None} for a, s in stat.items()}, indent=1)
    )


if __name__ == "__main__":
    main()
