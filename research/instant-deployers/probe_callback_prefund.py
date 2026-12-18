#!/usr/bin/env python3
"""Read-only: earlier-than-fund touches on callback bags (printed vs skipped).

Does not arm, paste, retune, or crawl 476b.
"""
from __future__ import annotations

import json
import time
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

from probe_callback_pick import (
    BANKS,
    CAF,
    HANDOFF_DRAINED,
    HANDOFF_LIVE,
    PONS,
    SINKS,
    WETH,
    addr_of,
    http_bs,
    log,
    pages,
    parse_ts,
    wei,
)

HERE = Path(__file__).resolve().parent
OUT = HERE / "out" / "callback-pick"
CACHE = OUT / "prefund-cache"
CACHE.mkdir(parents=True, exist_ok=True)

SCOUT_476B = "0x476b594d4e88a5e7c096809c9f389795523be251"
INFRA = {
    PONS,
    CAF,
    WETH,
    "0x0000000000000000000000000000000000000000",
    "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0",
    "0x8366a39cc670b4001a1121b8f6a443a643e40951",
    "0x736d76699c26d0d966744cae304c000d471f7f35",
} | set(BANKS.values()) | set(SINKS.values())

WINDOWS_H = (2, 12, 48, 168)
SKIP_PFX = {"0d3fd4a7"}  # industrial 32-bag miss; different book


def fund_clock(row: dict):
    fb = parse_ts(row.get("first_buy"))
    cands = []
    for b in row.get("births") or []:
        t = parse_ts(b.get("ts"))
        if t:
            cands.append(t)
    for i in row.get("internals") or []:
        if (i.get("to") or "") != row.get("addr"):
            continue
        if (i.get("eth") or 0) < 3:
            continue
        t = parse_ts(i.get("ts"))
        if t and (fb is None or t <= fb):
            cands.append(t)
    if cands:
        return min(cands)
    return fb


def load_sessions():
    pick = json.loads((OUT / "callback_pick.json").read_text())
    bags = json.loads((OUT / "callback_bags.json").read_text())
    by_pfx = {s["pfx"]: s for s in bags["sessions"]}
    out = []
    for pfx in HANDOFF_LIVE + HANDOFF_DRAINED + ["1f944eeb"]:
        if pfx in SKIP_PFX:
            continue
        prow = pick["printers"].get(pfx) or {}
        srow = by_pfx.get(pfx) or {}
        cr = None
        printed = {t["token"] for t in srow.get("tokens") or []}
        bag = []
        if srow.get("tokens"):
            cr = srow["tokens"][0].get("creator")
            if cr and cr in bags["creators"]:
                bag = bags["creators"][cr]["tokens"]
        fund = fund_clock(prow)
        out.append(
            {
                "pfx": pfx,
                "addr": prow.get("addr"),
                "fund": fund,
                "first_buy": parse_ts(prow.get("first_buy")),
                "creator": cr,
                "printed": printed,
                "bag": bag,
                "symbols": srow.get("symbols") or [],
            }
        )
    return out


def token_transfers(tok: str, before, oldest_h=168, max_pages=10) -> list[dict]:
    key = CACHE / f"xfer_{tok}.json"
    if key.exists():
        items = json.loads(key.read_text())
    else:
        items = []
        for it in pages(f"/tokens/{tok}/transfers", max_pages):
            items.append(
                {
                    "ts": it.get("timestamp"),
                    "from": addr_of(it.get("from")),
                    "to": addr_of(it.get("to")),
                    "hash": it.get("transaction_hash") or it.get("tx_hash") or it.get("hash"),
                    "method": it.get("method"),
                }
            )
        key.write_text(json.dumps(items))
        time.sleep(0.08)
    rows = []
    for it in items:
        t = parse_ts(it.get("ts"))
        if not t or not before or t >= before:
            continue
        age_h = (before - t).total_seconds() / 3600
        if age_h > oldest_h:
            continue
        rows.append({**it, "age_h": round(age_h, 3)})
    return rows


def cps(row: dict) -> list[str]:
    out = []
    for k in ("from", "to"):
        a = (row.get(k) or "").lower()
        if a and a not in INFRA:
            out.append(a)
    return out


def last_non_infra(rows: list[dict]):
    for r in rows:  # already newest-first among pre-fund
        if cps(r):
            return r
    return None


def creator_prefund(creator: str, before) -> dict:
    native_in = []
    from_txs = []
    for tx in pages(f"/addresses/{creator}/transactions", 12):
        t = parse_ts(tx.get("timestamp"))
        if not t or not before:
            continue
        if t >= before:
            continue
        age_h = (before - t).total_seconds() / 3600
        if age_h > 168:
            break
        frm = addr_of(tx.get("from"))
        to = addr_of(tx.get("to"))
        val = wei(tx.get("value"))
        rec = {
            "ts": tx.get("timestamp"),
            "age_h": round(age_h, 3),
            "eth": round(val, 4),
            "from": frm,
            "to": to,
            "method": ((tx.get("method") or "") or "transfer")[:40],
            "hash": tx.get("hash"),
        }
        if to == creator and val >= 0.4:
            native_in.append(rec)
        if frm == creator:
            from_txs.append(rec)
    internals = []
    try:
        for it in pages(f"/addresses/{creator}/internal-transactions", 8):
            t = parse_ts(it.get("timestamp"))
            if not t or not before or t >= before:
                continue
            val = wei(it.get("value"))
            if val < 0.4:
                continue
            age_h = (before - t).total_seconds() / 3600
            if age_h > 168:
                continue
            internals.append(
                {
                    "ts": it.get("timestamp"),
                    "age_h": round(age_h, 3),
                    "eth": round(val, 4),
                    "from": addr_of(it.get("from")),
                    "to": addr_of(it.get("to")),
                    "hash": it.get("transaction_hash") or it.get("hash"),
                }
            )
    except Exception as e:
        internals = [{"error": str(e)}]
    return {
        "native_in_ge04_7d": native_in[:12],
        "from_7d": from_txs[:12],
        "internal_ge04_7d": internals[:12],
        "n_native_in": len(native_in),
        "n_from": len(from_txs),
    }


def main():
    sessions = load_sessions()
    log(f"sessions={len(sessions)} (skipped {SKIP_PFX})")

    token_rows = []
    creator_rows = {}
    touchers = defaultdict(lambda: {"printed": set(), "skipped": set(), "sessions": set()})

    for s in sessions:
        fund = s["fund"]
        log(f"\n=== {s['pfx']} fund={fund} buy={s['first_buy']} bag={len(s['bag'])} printed={len(s['printed'])} ===")
        if s["creator"] and s["creator"] not in creator_rows:
            creator_rows[s["creator"]] = creator_prefund(s["creator"], fund)
            cr = creator_rows[s["creator"]]
            log(
                f"  creator {s['creator'][:10]} native_in_7d={cr['n_native_in']} "
                f"from_7d={cr['n_from']} int={len(cr['internal_ge04_7d'])}"
            )
            for r in cr["native_in_ge04_7d"][:4]:
                log(f"    IN  {r['ts']} {r['eth']} from {r['from'][:10]} {r['method']} {r['age_h']}h")
            for r in cr["from_7d"][:3]:
                log(f"    FROM {r['ts']} {r['eth']} {r['method']} -> {r['to'][:10]} {r['age_h']}h")
            time.sleep(0.1)

        for t in s["bag"]:
            tok = t.get("token")
            if not tok:
                continue
            printed = tok in s["printed"]
            xfers = token_transfers(tok, fund)
            last = last_non_infra(xfers)
            by_win = {h: [x for x in xfers if x["age_h"] <= h] for h in WINDOWS_H}
            cps_all = []
            for x in xfers:
                for a in cps(x):
                    cps_all.append(a)
                    kind = "printed" if printed else "skipped"
                    touchers[a][kind].add(tok)
                    touchers[a]["sessions"].add(s["pfx"])
            row = {
                "pfx": s["pfx"],
                "token": tok,
                "symbol": t.get("symbol"),
                "printed": printed,
                "n_xfer_7d": len(by_win[168]),
                "n_xfer_48h": len(by_win[48]),
                "n_xfer_12h": len(by_win[12]),
                "n_xfer_2h": len(by_win[2]),
                "last": last,
                "last_age_h": last["age_h"] if last else None,
                "last_cps": cps(last) if last else [],
                "unique_cps_7d": sorted(set(cps_all)),
                "has_476b": SCOUT_476B in cps_all,
            }
            token_rows.append(row)
            last_s = f"{last['age_h']}h {','.join(a[:10] for a in row['last_cps'])}" if last else "none"
            log(
                f"  {'HIT ' if printed else 'skip'} {t.get('symbol'):12} "
                f"2h={row['n_xfer_2h']} 12h={row['n_xfer_12h']} 48h={row['n_xfer_48h']} "
                f"7d={row['n_xfer_7d']} last={last_s} 476b={row['has_476b']}"
            )

    # printed vs skipped last-touch
    def med(xs):
        xs = sorted(x for x in xs if x is not None)
        return xs[len(xs) // 2] if xs else None

    hit = [r for r in token_rows if r["printed"]]
    skip = [r for r in token_rows if not r["printed"]]

    # touchers that only hit printed tokens, ≥2 sessions
    exclusive = []
    for a, v in touchers.items():
        if a in INFRA:
            continue
        if v["printed"] and not v["skipped"] and len(v["sessions"]) >= 2:
            exclusive.append(
                {
                    "addr": a,
                    "n_printed": len(v["printed"]),
                    "n_sessions": len(v["sessions"]),
                    "sessions": sorted(v["sessions"]),
                }
            )
    exclusive.sort(key=lambda x: (-x["n_sessions"], -x["n_printed"]))

    mixed = []
    for a, v in touchers.items():
        if v["printed"] and v["skipped"] and len(v["sessions"]) >= 2:
            mixed.append(
                {
                    "addr": a,
                    "n_printed": len(v["printed"]),
                    "n_skipped": len(v["skipped"]),
                    "n_sessions": len(v["sessions"]),
                }
            )
    mixed.sort(key=lambda x: -x["n_sessions"])

    creators_with_in = sum(1 for c in creator_rows.values() if c["n_native_in"] > 0)
    hit_2h = sum(1 for r in hit if r["n_xfer_2h"] > 0)
    skip_2h = sum(1 for r in skip if r["n_xfer_2h"] > 0)
    hit_12h = sum(1 for r in hit if r["n_xfer_12h"] > 0)
    skip_12h = sum(1 for r in skip if r["n_xfer_12h"] > 0)
    hit_48h = sum(1 for r in hit if r["n_xfer_48h"] > 0)
    skip_48h = sum(1 for r in skip if r["n_xfer_48h"] > 0)

    summary = {
        "n_sessions": len(sessions),
        "n_printed": len(hit),
        "n_skipped": len(skip),
        "printed_last_age_h_median": med([r["last_age_h"] for r in hit]),
        "skipped_last_age_h_median": med([r["last_age_h"] for r in skip]),
        "printed_touched_2h": f"{hit_2h}/{len(hit)}",
        "skipped_touched_2h": f"{skip_2h}/{len(skip)}",
        "printed_touched_12h": f"{hit_12h}/{len(hit)}",
        "skipped_touched_12h": f"{skip_12h}/{len(skip)}",
        "printed_touched_48h": f"{hit_48h}/{len(hit)}",
        "skipped_touched_48h": f"{skip_48h}/{len(skip)}",
        "printed_476b": sum(1 for r in hit if r["has_476b"]),
        "skipped_476b": sum(1 for r in skip if r["has_476b"]),
        "creators_native_in_7d": f"{creators_with_in}/{len(creator_rows)}",
        "exclusive_touchers_ge2_sessions": exclusive[:12],
        "mixed_touchers_ge2_sessions": mixed[:8],
    }
    log("\n=== summary ===")
    log(json.dumps(summary, indent=2, default=str))

    path = OUT / "callback_prefund.json"
    path.write_text(
        json.dumps(
            {
                "generated": datetime.now(timezone.utc).isoformat(),
                "note": "research only. earlier-than-fund. do not paste printers/sinks/banks.",
                "summary": summary,
                "sessions": [
                    {
                        "pfx": s["pfx"],
                        "fund": s["fund"].isoformat() if s["fund"] else None,
                        "first_buy": s["first_buy"].isoformat() if s["first_buy"] else None,
                        "creator": s["creator"],
                    }
                    for s in sessions
                ],
                "tokens": token_rows,
                "creators": creator_rows,
            },
            indent=2,
            default=str,
        )
    )
    log(f"wrote {path}")


if __name__ == "__main__":
    main()
