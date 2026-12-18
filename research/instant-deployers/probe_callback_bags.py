#!/usr/bin/env python3
"""Read-only follow-up: real Pons deployers, bag size, 4th c5a token, pre-print tape."""
from __future__ import annotations

import json
import time
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

from probe_callback_pick import (
    C5A,
    CAF,
    HANDOFF_DRAINED,
    HANDOFF_LIVE,
    ONEF,
    PONS,
    WETH,
    addr_of,
    http_bs,
    log,
    pages,
    parse_ts,
    wei,
)
from probe_trace_unlabeled import rpc

HERE = Path(__file__).resolve().parent
RAW = HERE / "out" / "callback-pick" / "callback_pick.json"
OUT = HERE / "out" / "callback-pick"

KNOWN_C5A = {
    "0xb497ffee09298db65a79bf856320e5e06ac7d494",
    "0x90c6f2b40fdeaa7c5bd31e3cd735061877d3e334",
    "0xa004ccc90ff747d5439364625fa453f41ec03091",
}


def mint_from_tx(h: str) -> str | None:
    data = http_bs(f"/transactions/{h}/token-transfers") or {}
    for it in data.get("items") or []:
        frm = addr_of(it.get("from"))
        if frm in {"", "0x0000000000000000000000000000000000000000"}:
            tok = addr_of((it.get("token") or {}).get("address") or it.get("token"))
            if tok:
                return tok
    rec = rpc("eth_getTransactionReceipt", [h]) or {}
    for lg in rec.get("logs") or []:
        tps = lg.get("topics") or []
        if not tps:
            continue
        if tps[0].lower().startswith("0xddf252ad") and len(tps) >= 3:
            frm = "0x" + tps[1][-40:]
            if frm == "0x" + "0" * 40:
                return (lg.get("address") or "").lower()
    return None


def real_creator(tok_row: dict) -> tuple[str | None, str | None]:
    cr = (tok_row.get("creator") or "").lower()
    cr_tx = tok_row.get("creation_tx")
    created = tok_row.get("created")
    if cr and cr != PONS:
        return cr, created
    if not cr_tx:
        return None, created
    tx = http_bs(f"/transactions/{cr_tx}") or {}
    return addr_of(tx.get("from")) or None, tx.get("timestamp") or created


def pons_bag(creator: str, cache: dict) -> dict:
    if creator in cache:
        return cache[creator]
    launches = []
    for tx in pages(f"/addresses/{creator}/transactions", 12, {"filter": "from"}):
        if addr_of(tx.get("to")) != PONS:
            continue
        h = tx.get("hash")
        tok = mint_from_tx(h)
        meta = {}
        if tok:
            info = http_bs(f"/tokens/{tok}") or {}
            meta = {"symbol": info.get("symbol"), "name": info.get("name")}
            time.sleep(0.08)
        launches.append(
            {
                "ts": tx.get("timestamp"),
                "hash": h,
                "token": tok,
                **meta,
            }
        )
        time.sleep(0.08)
    launches = list(reversed(launches))
    row = {
        "creator": creator,
        "n_pons": len(launches),
        "first": launches[0]["ts"] if launches else None,
        "last": launches[-1]["ts"] if launches else None,
        "tokens": launches,
    }
    cache[creator] = row
    log(f"  bag {creator[:10]} n={len(launches)} {[t.get('symbol') for t in launches]}")
    return row


def preprint(addr: str, first_buy: str | None, fund_ts: str | None) -> list[dict]:
    if not first_buy:
        return []
    fb = parse_ts(first_buy)
    rows = []
    for tx in pages(f"/addresses/{addr}/transactions", 8):
        ts = parse_ts(tx.get("timestamp"))
        if not ts or ts >= fb:
            continue
        if fund_ts and ts < parse_ts(fund_ts):
            continue
        frm = addr_of(tx.get("from"))
        if frm != addr:
            continue
        rows.append(
            {
                "ts": tx.get("timestamp"),
                "method": ((tx.get("method") or "") or "transfer")[:40],
                "eth": round(wei(tx.get("value")), 4),
                "to": addr_of(tx.get("to")),
                "hash": tx.get("hash"),
            }
        )
    return list(reversed(rows))


def main():
    raw = json.loads(RAW.read_text())
    printers = raw["printers"]
    cache: dict = {}
    sessions = []

    log("=== real creators + bags ===")
    for pfx in HANDOFF_LIVE + HANDOFF_DRAINED + ["1f944eeb"]:
        row = printers.get(pfx)
        if not row:
            continue
        tokens = []
        for t in row.get("tokens") or []:
            cr, created = real_creator(t)
            time.sleep(0.08)
            bag = pons_bag(cr, cache) if cr else None
            first = t.get("first_print")
            age_d = None
            if created and first:
                try:
                    age_d = round((parse_ts(first) - parse_ts(created)).total_seconds() / 86400, 2)
                except Exception:
                    age_d = None
            sibs = [x.get("symbol") or (x.get("token") or "")[:10] for x in (bag or {}).get("tokens") or []]
            printed_idx = None
            if bag:
                for i, x in enumerate(bag["tokens"]):
                    if x.get("token") == t["token"]:
                        printed_idx = i
            tokens.append(
                {
                    "token": t["token"],
                    "symbol": t.get("symbol"),
                    "creator": cr,
                    "created": created,
                    "age_days": age_d,
                    "n_pons": bag["n_pons"] if bag else None,
                    "bag_symbols": sibs,
                    "launch_index": printed_idx,
                    "n_legs": t.get("n_legs"),
                    "first_print": first,
                }
            )
            log(
                f"  {pfx} {t.get('symbol')} creator={(cr or '')[:10]} "
                f"pons={tokens[-1]['n_pons']} idx={printed_idx} age={age_d} bag={sibs}"
            )

        fund_ts = None
        if row.get("births"):
            fund_ts = row["births"][0].get("ts")
        elif row.get("internals"):
            ins = [i for i in row["internals"] if i.get("to") == row["addr"]]
            if ins:
                fund_ts = sorted(ins, key=lambda x: x.get("ts") or "")[0]["ts"]
        pre = preprint(row["addr"], row.get("first_buy"), fund_ts)
        time.sleep(0.1)
        buys = row.get("buys") or []
        sessions.append(
            {
                "pfx": pfx,
                "n_names": row.get("n_names"),
                "n_buys": row.get("n_buys"),
                "adds": row.get("same_token_adds"),
                "sizes": [b.get("eth") for b in buys],
                "symbols": [t.get("symbol") for t in tokens],
                "hold_s": row.get("hold_s"),
                "drains": [(d.get("eth"), d.get("to_lab")) for d in row.get("drains") or []],
                "n_approve": len(row.get("approves") or []),
                "methods": row.get("methods"),
                "preprint": pre,
                "preprint_methods": sorted({p["method"] for p in pre}),
                "tokens": tokens,
                "same_creator": len({t["creator"] for t in tokens if t.get("creator")}) <= 1,
            }
        )

    log("\n=== c5a195fc bag ===")
    c5a = pons_bag(C5A, cache)
    printed_by = []
    for pfx, row in printers.items():
        for t in row.get("tokens") or []:
            printed_by.append((pfx, t.get("symbol"), t.get("token")))
    fourth = [t for t in c5a["tokens"] if t.get("token") and t["token"] not in KNOWN_C5A]
    # who printed the 4th later?
    fourth_hits = []
    for t in fourth:
        tok = t.get("token")
        if not tok:
            continue
        # any of our printers?
        hit = [p for p, s, x in printed_by if x == tok]
        fourth_hits.append({**t, "printed_by_census": hit})
        log(f"  4th? {t.get('ts')} {t.get('symbol')} {tok[:12]} census={hit}")

    bag_sizes = [t["n_pons"] for s in sessions for t in s["tokens"] if t.get("n_pons") is not None]
    ages = [t["age_days"] for s in sessions for t in s["tokens"] if t.get("age_days") is not None]
    same_cr = sum(1 for s in sessions if s["same_creator"] and s["n_names"] >= 1)
    pre_empty = sum(1 for s in sessions if not s["preprint"])
    launch_idx = Counter(
        t["launch_index"] for s in sessions for t in s["tokens"] if t.get("launch_index") is not None
    )

    summary = {
        "n_sessions": len(sessions),
        "names": dict(Counter(s["n_names"] for s in sessions)),
        "creator_bag_sizes": dict(Counter(bag_sizes)),
        "age_days_min_max": [min(ages), max(ages)] if ages else None,
        "age_days_median": sorted(ages)[len(ages) // 2] if ages else None,
        "sessions_same_creator": same_cr,
        "preprint_empty": pre_empty,
        "launch_index": dict(launch_idx),
        "c5a_n": c5a["n_pons"],
        "c5a_symbols": [t.get("symbol") for t in c5a["tokens"]],
        "c5a_fourth": fourth_hits,
    }
    log("\n=== summary ===")
    log(json.dumps(summary, indent=2, default=str))

    path = OUT / "callback_bags.json"
    path.write_text(
        json.dumps(
            {
                "generated": datetime.now(timezone.utc).isoformat(),
                "summary": summary,
                "sessions": sessions,
                "creators": cache,
            },
            indent=2,
            default=str,
        )
    )
    log(f"wrote {path}")


if __name__ == "__main__":
    main()
