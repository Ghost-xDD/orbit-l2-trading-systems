#!/usr/bin/env python3
"""Hopper-side activity on printed token vs skipped siblings before C75 print.

Swarm-after is known. This is the hopper, not the pack.
"""
from __future__ import annotations

import json
import time
from datetime import datetime, timezone, timedelta
from pathlib import Path

from probe_hopper_inventory import (
    CAF,
    C75,
    HOPPERS,
    OUT as HOUT,
    PONS,
    rpc,
)
from probe_trace_unlabeled import OUT, http_bs, lab, log, wei

HERE = Path(__file__).resolve().parent
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
SKIP = {
    "0x0000000000000000000000000000000000000000",
    PONS,
    CAF,
    C75,
    WETH,
}

HOPPER_ADDRS = set(HOPPERS.values())
FUND_TXS = [
    "0xeae7b7f01cceb2c27d3877bb3672fd2a5424be770d909dcaa0dde9ea15a33957",
    "0x76032b78846be78e97e41839735cc6eab38117a128f32847cbb93e9c1d3bc040",
]


def parse_ts(s):
    if not s:
        return None
    return datetime.fromisoformat(s.replace("Z", "+00:00").replace("+00:00", "+00:00"))


def addrs_in(inp: str) -> list[str]:
    h = (inp or "").lower().replace("0x", "")
    if len(h) < 8:
        return []
    body = h[8:]
    out = []
    for i in range(0, len(body) - 63, 64):
        a = "0x" + body[i + 24 : i + 64]
        if a != "0x" + "0" * 40:
            out.append(a)
    return out


def decode_fund_calldata():
    log("=== Instant leftover calldata (c0e40 arm) ===")
    rows = []
    known = {
        "0xb497ffee09298db65a79bf856320e5e06ac7d494",
        "0x90c6f2b40fdeaa7c5bd31e3cd735061877d3e334",
        "0xa004ccc90ff747d5439364625fa453f41ec03091",
        "0x1f944eeb6ec3ec869959f389cecb69301e20f7ed",
    }
    for h in FUND_TXS:
        tx = rpc("eth_getTransactionByHash", [h]) or {}
        addrs = addrs_in(tx.get("input") or "")
        hit = [a for a in addrs if a in known]
        rows.append(
            {
                "hash": h,
                "sel": (tx.get("input") or "")[:10],
                "n_addrs": len(addrs),
                "hit_1f944_or_prints": hit,
                "addrs": addrs[:16],
            }
        )
        log(f"  {h[:18]} sel={(tx.get('input') or '')[:10]} n_addrs={len(addrs)} hit={hit}")
        for a in addrs[:12]:
            log(f"    {lab(a)}")
    return rows


def erc20_around(addr: str, token: str, start: datetime, end: datetime):
    params = {
        "fromBlock": "0x0",
        "toBlock": "latest",
        "fromAddress": addr,
        "contractAddresses": [token],
        "category": ["erc20"],
        "order": "desc",
        "maxCount": "0x14",
        "withMetadata": True,
        "excludeZeroValue": False,
    }
    try:
        res = rpc("alchemy_getAssetTransfers", [params]) or {}
    except Exception as e:
        return {"error": str(e), "n": 0}
    hits = []
    for x in res.get("transfers") or []:
        ts = parse_ts((x.get("metadata") or {}).get("blockTimestamp"))
        if not ts or ts < start or ts >= end:
            continue
        hits.append(
            {
                "ts": (x.get("metadata") or {}).get("blockTimestamp"),
                "from": (x.get("from") or "").lower(),
                "to": (x.get("to") or "").lower(),
                "value": x.get("value"),
                "hash": x.get("hash"),
            }
        )
    return {"n": len(hits), "hits": hits[:8]}


def hopper_methods_before(addr: str, before: datetime, minutes=120):
    start = before - timedelta(minutes=minutes)
    params = {"filter": "from"}
    rows = []
    for _ in range(6):
        data = http_bs(f"/addresses/{addr}/transactions", params) or {}
        items = data.get("items") or []
        if not items:
            break
        oldest = None
        for it in items:
            ts = parse_ts(it.get("timestamp"))
            if not ts:
                continue
            oldest = ts if oldest is None else min(oldest, ts)
            if ts >= before or ts < start:
                continue
            to = it.get("to") or {}
            if isinstance(to, dict):
                to = (to.get("hash") or "").lower()
            else:
                to = (to or "").lower()
            rows.append(
                {
                    "ts": it.get("timestamp"),
                    "method": it.get("method") or "transfer",
                    "eth": round(wei(it.get("value")), 4),
                    "to": to,
                    "to_lab": lab(to),
                    "hash": it.get("hash"),
                }
            )
        nxt = data.get("next_page_params")
        if not nxt or (oldest and oldest < start):
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)
    return rows


def main():
    launches = json.loads((HOUT / "launches.json").read_text())
    pd = json.loads((HERE / "out" / "leader-pick" / "print_deployers.json").read_text())
    c75 = [r for r in pd if r.get("leader") == "c75f9" and r.get("token") and r.get("ts")]
    tok_print = {r["token"].lower(): r["ts"] for r in c75}

    # AD5330 only — 7 printed
    ad = [x for x in launches if x.get("lab") == "AD5330"]
    printed = [x for x in ad if x.get("printed")]
    skipped = [x for x in ad if not x.get("printed")]
    log(f"AD5330 bag {len(ad)} printed={len(printed)} skip={len(skipped)}")

    hopper = HOPPERS["AD5330"]
    compare = []
    for p in printed:
        tok = p["token"].lower()
        pts = parse_ts(p["printed"].get("ts") or tok_print.get(tok))
        if not pts:
            log(f"  no print ts {tok[:12]}")
            continue
        start = pts - timedelta(hours=2)
        erc = erc20_around(hopper, tok, start, pts)
        # one skip sibling
        sib = skipped[len(compare) % max(1, len(skipped))]
        sib_erc = erc20_around(hopper, sib["token"].lower(), start, pts)
        methods = hopper_methods_before(hopper, pts, minutes=30)
        interesting = [
            m
            for m in methods
            if m["method"] not in ("", "transfer") or m["eth"] >= 0.05
        ]
        row = {
            "token": tok,
            "print_ts": pts.isoformat(),
            "hopper_erc20_on_printed_2h": erc,
            "hopper_erc20_on_sibling_2h": {"token": sib["token"], **sib_erc},
            "hopper_from_30m": interesting[:20],
            "hopper_from_30m_methods": sorted({m["method"] for m in methods}),
        }
        compare.append(row)
        log(
            f"  {pts.isoformat()} printed_erc20={erc.get('n')} "
            f"sib_erc20={sib_erc.get('n')} methods_30m={row['hopper_from_30m_methods']}"
        )
        time.sleep(0.05)

    calldata = decode_fund_calldata()
    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "note": "swarm enters after leader — not measured here",
        "ad5330": compare,
        "instant_calldata": calldata,
    }
    path = OUT / "hopper_preprint.json"
    path.write_text(json.dumps(out, indent=2, default=str))
    log(f"wrote {path}")


if __name__ == "__main__":
    main()
