#!/usr/bin/env python3
"""Read-only: first-minute buyers after a known fat EIS. Blockscout only."""
from __future__ import annotations

import json
import time
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

from probe_callback_pick import addr_of, http_bs, log, pages, parse_ts

HERE = Path(__file__).resolve().parent
OUT = HERE / "out" / "swarm-after"
OUT.mkdir(parents=True, exist_ok=True)

CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
ETH_USD = 1880.0

CASES = [
    {
        "book": "callback",
        "symbol": "SUMMER",
        "token": "0xafc2fb0fb995451f5cff2c135533de6b1e29eb1f",
        "leader": "0x91bbe24b1f9bd88828dbcd3e7162de972c25ef4f",
        "print_ts": "2026-08-16T01:27:58.000000Z",
        "print_eth": 2.0,
    },
    {
        "book": "industrial",
        "symbol": "Fan",
        "token": "0x6c4f535b41c77d9829c92a21737d899562253607",
        "leader": "0x2b9d165a8b126690ef59390bee41ee44d8043b7e",
        "print_ts": "2026-08-15T13:00:19.000000Z",
        "print_eth": 3.90,
    },
    {
        "book": "leftover-follow",
        "symbol": "TROLL",
        "token": "0x47f6562f878303d831a4c10f17d80a303ed8f76d",
        "leader": "0xc75f9de181e6cb4bd89aa657f28141364309d013",
        "print_ts": "2026-08-14T19:08:55.000000Z",
        "print_eth": 3.68,
    },
]


def bucket_usd(usd: float) -> str:
    if usd < 2:
        return "<$2"
    if usd < 12:
        return "$2-12"
    if usd < 40:
        return "$12-40"
    if usd < 200:
        return "$40-200"
    if usd < 1500:
        return "$200-1.5k"
    return ">=1.5k"


def run_case(case: dict) -> dict:
    token = case["token"]
    leader = case["leader"].lower()
    t0 = parse_ts(case["print_ts"])
    log(f"\n=== {case['symbol']} {case['book']} {t0.isoformat()} ===")

    # newest-first; stop once we are clearly before the print
    window = []
    for it in pages(f"/tokens/{token}/transfers", max_pages=25):
        t = parse_ts(it.get("timestamp"))
        if not t:
            continue
        dt = (t - t0).total_seconds()
        if dt < -8:
            break
        if dt > 120:
            continue
        window.append(
            {
                "ts": it.get("timestamp"),
                "dt": round(dt, 2),
                "from": addr_of(it.get("from")),
                "to": addr_of(it.get("to")),
                "hash": it.get("transaction_hash") or it.get("hash"),
            }
        )
        time.sleep(0.03)

    hashes = []
    seen_h = set()
    for x in window:
        h = x["hash"]
        if h and h not in seen_h:
            seen_h.add(h)
            hashes.append(h)

    buys = []
    for h in hashes:
        time.sleep(0.07)
        tx = http_bs(f"/transactions/{h}") or {}
        if addr_of(tx.get("to")) != CAF:
            continue
        eth = int(tx.get("value") or 0) / 1e18
        if eth <= 0:
            continue
        buyer = addr_of(tx.get("from"))
        usd = eth * ETH_USD
        dt = next((x["dt"] for x in window if x["hash"] == h), None)
        buys.append(
            {
                "hash": h,
                "from": buyer,
                "eth": round(eth, 6),
                "usd": round(usd, 2),
                "dt": dt,
                "bucket": bucket_usd(usd),
                "is_leader": buyer == leader,
                "method": (tx.get("method") or "")[:20],
            }
        )
    buys.sort(key=lambda r: r.get("dt") if r.get("dt") is not None else 99)

    small = [b for b in buys if (not b["is_leader"]) and b["usd"] < 40]
    funds = []
    for b in small[:12]:
        time.sleep(0.1)
        page = http_bs(f"/addresses/{b['from']}/transactions", {"filter": "to"}) or {}
        items = page.get("items") or []
        inn = items[-1] if items else None
        funds.append(
            {
                "buyer": b["from"],
                "buy_usd": b["usd"],
                "dt": b["dt"],
                "fund_from": addr_of(inn.get("from")) if inn else None,
                "fund_eth": int(inn.get("value") or 0) / 1e18 if inn else None,
                "fund_ts": inn.get("timestamp") if inn else None,
            }
        )

    out = {
        **case,
        "n_xfers_120s": len(window),
        "n_eth_buys": len(buys),
        "n_unique": len({b["from"] for b in buys}),
        "buckets": dict(Counter(b["bucket"] for b in buys)),
        "non_leader_eth": round(sum(b["eth"] for b in buys if not b["is_leader"]), 4),
        "buys": buys,
        "small_funds": funds,
    }
    log(
        f"  buys={out['n_eth_buys']} unique={out['n_unique']} "
        f"non_leader_eth={out['non_leader_eth']} buckets={out['buckets']}"
    )
    return out


def main():
    results = [run_case(c) for c in CASES]
    path = OUT / "swarm_after.json"
    path.write_text(
        json.dumps({"generated": datetime.now(timezone.utc).isoformat(), "cases": results}, indent=2)
    )
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
