#!/usr/bin/env python3
"""GMGN ATH (USD) and time-to-ATH for Instant census.

Do NOT use dev.ath_token_info — that is the creator's best token, not this print.
Token ATH = ath_price * supply. Time-to-ATH from 1m kline high matching ath_price.

  python3 gmgn_ath.py
  python3 gmgn_ath.py --limit 12
"""

from __future__ import annotations

import json
import subprocess
import time
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

from measure_launches import OUT, log

ETH_USD = 1873.0  # findings-era; ATH itself is USD from GMGN
SUPPLY = 1e9
THROTTLE = 1.15


def cls(r: dict) -> str:
    h = r.get("hold_s")
    m = r.get("multiple") or 0
    w = r.get("uniq_5m_after_dump")
    if h is None:
        return "NO_DUMP"
    if m >= 1.5 and h >= 30:
        return "WAIT_BID"
    if m >= 1.4 and h < 30:
        return "FAST_INTO_BID"
    if (w or 0) >= 50:
        return "DUMP_THEN_FLOW"
    return "SPRAY_DIE"


def gmgn(*args, tries: int = 5):
    last = None
    for i in range(tries):
        try:
            p = subprocess.run(
                ["gmgn-cli", *args, "--raw"],
                capture_output=True,
                text=True,
                timeout=45,
            )
            if p.returncode != 0:
                last = (p.stderr or p.stdout or "")[:400]
                time.sleep(2.0 + i * 1.5)
                continue
            return json.loads(p.stdout)
        except Exception as e:
            last = e
            time.sleep(2.0 + i * 1.5)
    raise RuntimeError(last)


def fnum(x) -> float | None:
    if x is None or x == "":
        return None
    try:
        return float(x)
    except (TypeError, ValueError):
        return None


def dump_fdv_eth(r: dict) -> float | None:
    dump = r.get("dump_eth")
    bag_pct = r.get("launch_bag_pct_supply")
    sell_pct = r.get("first_sell_pct_bag")
    if not dump or not bag_pct or not sell_pct:
        return None
    sold_supply = (sell_pct / 100.0) * (bag_pct / 100.0)
    if sold_supply <= 0:
        return None
    return dump / sold_supply


def token_ath(addr: str) -> dict:
    d = gmgn("token", "info", "--chain", "robinhood", "--address", addr)
    t = d.get("data", d) if isinstance(d, dict) else {}
    price = t.get("price") or {}
    now_px = fnum(price.get("price") if isinstance(price, dict) else price)
    ath_px = fnum(t.get("ath_price"))
    supply = fnum(t.get("circulating_supply") or t.get("total_supply")) or SUPPLY
    created = t.get("creation_timestamp")
    # creator-best ATH — keep only to prove we did not use it as this token's ATH
    creator_ath = (t.get("dev") or {}).get("ath_token_info") or {}
    return {
        "symbol": t.get("symbol"),
        "creation_timestamp": created,
        "ath_price": ath_px,
        "price": now_px,
        "supply": supply,
        "ath_mc": round(ath_px * supply, 2) if ath_px else None,
        "now_mc": round(now_px * supply, 2) if now_px else None,
        "holder_count": t.get("holder_count"),
        "creator_ath_token": (creator_ath.get("ath_token") or "").lower() or None,
        "creator_ath_mc": fnum(creator_ath.get("ath_mc")),
    }


def kline_ath(addr: str, created: int, ath_px: float) -> dict:
    """Walk 1m kline until high ≈ ath_price, or 8h of empty pages."""
    if not created or not ath_px:
        return {"ath_unix": None, "tta_s": None, "kline_ok": False}
    t = int(created)
    end = int(created) + 8 * 3600
    best_ts, best_h = None, 0.0
    pages = 0
    empty = 0
    while t < end and pages < 30:
        to = min(t + 20 * 60, end)
        d = gmgn(
            "market",
            "kline",
            "--chain",
            "robinhood",
            "--address",
            addr,
            "--resolution",
            "1m",
            "--from",
            str(t),
            "--to",
            str(to),
        )
        time.sleep(THROTTLE)
        pages += 1
        xs = (d or {}).get("list") or []
        if not xs:
            empty += 1
            if empty >= 1 and best_ts:
                break
            if empty >= 3:
                break
            t = to
            continue
        empty = 0
        last = t
        for c in xs:
            ts = int(c["time"]) // 1000
            h = float(c["high"])
            last = ts
            if h > best_h:
                best_h, best_ts = h, ts
        if best_h >= 0.90 * ath_px:
            break
        t = last + 60
    ok = bool(best_ts and best_h >= 0.90 * ath_px)
    return {
        "ath_unix": best_ts,
        "tta_s": (best_ts - created) if best_ts else None,
        "kline_high": best_h or None,
        "kline_ok": ok,
        "kline_pages": pages,
    }


def load_launches() -> list[dict]:
    rows = []
    for name in ("launches.json", "new_launches.json"):
        p = OUT / name
        if p.exists():
            rows.extend(json.loads(p.read_text()).get("launches") or [])
    return rows


def load_proxy() -> dict[str, dict]:
    p = OUT / "bid_proxy.json"
    if not p.exists():
        return {}
    out = {}
    for r in json.loads(p.read_text()).get("launches") or []:
        tok = (r.get("token") or "").lower()
        if tok:
            out[tok] = r
    return out


def ghost_bid(proxy: dict | None) -> bool:
    if not proxy:
        return False
    return (
        proxy.get("mode") == "SPRAY_DIE"
        and bool(proxy.get("still_in", {}).get("12"))
        and (proxy.get("ratio", {}).get("t12") or 0) >= 1.15
    )


def med(xs: list[float]) -> float | None:
    xs = sorted(x for x in xs if x is not None)
    if not xs:
        return None
    return xs[len(xs) // 2]


def summarize(rows: list[dict]) -> dict:
    by = defaultdict(list)
    for r in rows:
        if r.get("error"):
            continue
        by[r["mode"]].append(r)
        if r.get("ghost_bid"):
            by["GHOST_BID"].append(r)
    out = {}
    for mode, xs in by.items():
        aths = [r["ath_mc"] for r in xs if r.get("ath_mc") is not None]
        ttas = [r["tta_s"] for r in xs if r.get("tta_s") is not None]
        after = [r["tta_after_dump_s"] for r in xs if r.get("tta_after_dump_s") is not None]
        out[mode] = {
            "n": len(xs),
            "ath_p50": round(med(aths) or 0, 0),
            "ath_p10": round(sorted(aths)[max(0, len(aths) // 10)], 0) if aths else None,
            "ath_p90": round(sorted(aths)[min(len(aths) - 1, (9 * len(aths)) // 10)], 0)
            if aths
            else None,
            "ge_10k": sum(1 for a in aths if a >= 10_000),
            "ge_20k": sum(1 for a in aths if a >= 20_000),
            "ge_30k": sum(1 for a in aths if a >= 30_000),
            "ge_50k": sum(1 for a in aths if a >= 50_000),
            "tta_p50_s": round(med(ttas) or 0) if ttas else None,
            "tta_after_dump_p50_s": round(med(after) or 0) if after else None,
            "kline_ok": sum(1 for r in xs if r.get("kline_ok")),
        }
    return out


def print_summary(summary: dict) -> None:
    print("\n=== GMGN ATH USD (ath_price * supply; not creator ath_token_info) ===")
    for mode in (
        "WAIT_BID",
        "DUMP_THEN_FLOW",
        "FAST_INTO_BID",
        "SPRAY_DIE",
        "GHOST_BID",
        "NO_DUMP",
    ):
        if mode not in summary:
            continue
        b = summary[mode]
        print(
            f"  {mode:<16} n={b['n']:<3} p10=${b['ath_p10'] or 0:<7.0f} "
            f"p50=${b['ath_p50']:<7.0f} p90=${b['ath_p90'] or 0:<7.0f}  "
            f">=10k {b['ge_10k']}/{b['n']}  >=30k {b['ge_30k']}/{b['n']}  "
            f">=50k {b['ge_50k']}/{b['n']}  tta_p50={b['tta_p50_s']}s  "
            f"after_dump_p50={b['tta_after_dump_p50_s']}s"
        )


def main() -> None:
    import argparse

    ap = argparse.ArgumentParser()
    ap.add_argument("--limit", type=int, default=0)
    ap.add_argument("--skip-kline", action="store_true")
    ap.add_argument("--out", type=Path, default=OUT / "gmgn_ath.json")
    args = ap.parse_args()

    launches = load_launches()
    proxy = load_proxy()
    if args.limit:
        wb = [r for r in launches if cls(r) == "WAIT_BID"]
        ghost_toks = {
            t
            for t, p in proxy.items()
            if p.get("mode") == "SPRAY_DIE"
            and p.get("still_in", {}).get("12")
            and (p.get("ratio", {}).get("t12") or 0) >= 1.15
        }
        ghost = [r for r in launches if (r.get("token") or "").lower() in ghost_toks]
        rest = [
            r
            for r in launches
            if cls(r) not in ("WAIT_BID",) and (r.get("token") or "").lower() not in ghost_toks
        ]
        launches = wb + ghost + rest[: max(0, args.limit)]

    done = {}
    if args.out.exists():
        prev = json.loads(args.out.read_text())
        for r in prev.get("launches") or []:
            tok = (r.get("token") or "").lower()
            if tok and not r.get("error"):
                done[tok] = r
        log(f"resume {len(done)} already in {args.out}")

    log(f"gmgn-ath n={len(launches)} skip_kline={args.skip_kline}")
    out_rows = []
    for i, r in enumerate(launches, 1):
        tok = (r.get("token") or "").lower()
        px = proxy.get(tok) or {}
        if tok in done:
            row = done[tok]
            out_rows.append(row)
            continue
        try:
            info = token_ath(tok)
            time.sleep(THROTTLE)
            kline = {"ath_unix": None, "tta_s": None, "kline_ok": False}
            if not args.skip_kline and info.get("ath_price") and info.get("creation_timestamp"):
                kline = kline_ath(tok, int(info["creation_timestamp"]), info["ath_price"])
            fdv = dump_fdv_eth(r)
            ath_unix = kline.get("ath_unix")
            dump_unix = r.get("dump_unix")
            tta_after = None
            if ath_unix and dump_unix:
                tta_after = ath_unix - dump_unix
            row = {
                "label": r.get("label"),
                "name": r.get("name"),
                "token": tok,
                "mode": cls(r),
                "ghost_bid": ghost_bid(px),
                "hold_s": r.get("hold_s"),
                "multiple": r.get("multiple"),
                "uniq_5m": r.get("uniq_5m_after_dump"),
                "dump_eth": r.get("dump_eth"),
                "dump_fdv_eth": round(fdv, 3) if fdv else None,
                "dump_fdv_usd": round(fdv * ETH_USD, 0) if fdv else None,
                "ratio_t12": (px.get("ratio") or {}).get("t12"),
                **info,
                **kline,
                "tta_after_dump_s": tta_after,
            }
        except Exception as e:
            log(f"  [{i}] fail {tok[:12]} {e}")
            row = {
                "label": r.get("label"),
                "name": r.get("name"),
                "token": tok,
                "mode": cls(r),
                "error": str(e)[:300],
            }
            time.sleep(2)
        out_rows.append(row)
        if i % 10 == 0 or i == len(launches):
            log(
                f"[{i}/{len(launches)}] {r.get('label')} {cls(r)} "
                f"ath={row.get('ath_mc')} tta={row.get('tta_s')} {(r.get('name') or '')[:24]}"
            )
            payload = {
                "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                "n": len(out_rows),
                "eth_usd": ETH_USD,
                "summary": summarize(out_rows),
                "launches": out_rows,
            }
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(json.dumps(payload, indent=2))

    summary = summarize(out_rows)
    payload = {
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "n": len(out_rows),
        "eth_usd": ETH_USD,
        "summary": summary,
        "launches": out_rows,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(payload, indent=2))
    log(f"wrote {args.out}")
    print_summary(summary)


if __name__ == "__main__":
    main()
