#!/usr/bin/env python3
"""Reconstruct the seed wallet's trading style from GMGN activity + e492 census.

    python3 style.py
    python3 style.py --pages 40 --token-info 60
"""
from __future__ import annotations

import argparse
import json
import statistics as st
from collections import Counter, defaultdict
from datetime import datetime, timezone

from common import OUT, SEED, ensure_out, log
from score import cli, fetch_activity, reconstruct


def band_hold(s):
    if s < 60:
        return "<1m"
    if s < 300:
        return "1-5m"
    if s < 900:
        return "5-15m"
    if s < 3600:
        return "15-60m"
    if s < 6 * 3600:
        return "1-6h"
    return ">6h"


def band_age(s):
    if s is None:
        return "unknown"
    if s < 60:
        return "<1m"
    if s < 300:
        return "1-5m"
    if s < 900:
        return "5-15m"
    if s < 3600:
        return "15-60m"
    if s < 6 * 3600:
        return "1-6h"
    if s < 24 * 3600:
        return "6-24h"
    if s < 7 * 24 * 3600:
        return "1-7d"
    return ">7d"


def band_mc(mc):
    if mc is None:
        return "unknown"
    if mc < 5_000:
        return "<5k"
    if mc < 20_000:
        return "5-20k"
    if mc < 50_000:
        return "20-50k"
    if mc < 100_000:
        return "50-100k"
    if mc < 500_000:
        return "100-500k"
    return ">500k"


def pct(n, d):
    return 0.0 if not d else 100.0 * n / d


def qtile(xs, p):
    if not xs:
        return None
    ys = sorted(xs)
    i = int(round((len(ys) - 1) * p))
    return ys[max(0, min(len(ys) - 1, i))]


def token_info(addr):
    return cli("token", "info", "--chain", "robinhood", "--address", addr)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--pages", type=int, default=40)
    ap.add_argument("--token-info", type=int, default=60)
    args = ap.parse_args()
    ensure_out()

    acts = fetch_activity(SEED, max_pages=args.pages)
    log(f"events {len(acts)}")
    sessions, n_open = reconstruct(acts)
    buys = [a for a in acts if a.get("event_type") == "buy"]
    sells = [a for a in acts if a.get("event_type") == "sell"]
    ts = [a.get("timestamp") or 0 for a in acts if a.get("timestamp")]
    window_h = (max(ts) - min(ts)) / 3600 if len(ts) > 1 else 0

    holds = [s["hold_s"] for s in sessions]
    pnls = [s.get("pnl") or 0 for s in sessions]
    wins = [s for s in sessions if (s.get("pnl") or 0) > 0]
    losses = [s for s in sessions if (s.get("pnl") or 0) <= 0]
    clips = [s["first_buy_usd"] for s in sessions if s.get("first_buy_usd")]
    adds = [s for s in sessions if s["n_buys"] >= 2]
    quotes = Counter()
    for a in acts:
        q = ((a.get("quote_token") or {}).get("symbol") or "?").upper()
        quotes[q] += 1
    lps = Counter((a.get("launchpad_platform") or a.get("launchpad") or "(none)") for a in buys)
    hours = Counter(datetime.fromtimestamp(a["timestamp"], tz=timezone.utc).hour for a in buys if a.get("timestamp"))
    hold_bands = Counter(band_hold(s["hold_s"]) for s in sessions)
    roi = []
    for s in sessions:
        if s.get("buy_usd"):
            roi.append((s.get("pnl") or 0) / s["buy_usd"])

    # Partial sells: sell events that did not close.
    partials = sum(1 for a in sells if int(a.get("is_open_or_close") or 0) != 1)
    closes = sum(1 for a in sells if int(a.get("is_open_or_close") or 0) == 1)

    # Same-token reentry after a close in this window.
    reentries = 0
    by_tok = defaultdict(list)
    for s in sessions:
        by_tok[s["token"]].append(s)
    for evs in by_tok.values():
        if len(evs) > 1:
            reentries += len(evs) - 1

    unique_toks = []
    seen = set()
    for a in buys:
        t = ((a.get("token") or {}).get("address") or "").lower()
        if t and t not in seen:
            seen.add(t)
            unique_toks.append((t, a.get("timestamp") or 0, a.get("price_usd"), (a.get("token") or {}).get("total_supply")))

    infos = {}
    for i, (tok, _, _, _) in enumerate(unique_toks[: args.token_info]):
        d = token_info(tok)
        if d:
            infos[tok] = d
        if (i + 1) % 10 == 0:
            log(f"  token info {i+1}/{min(args.token_info, len(unique_toks))}")

    ages, mcs = [], []
    for tok, bts, price, supply in unique_toks:
        info = infos.get(tok) or {}
        created = info.get("creation_timestamp") or info.get("open_timestamp")
        if created:
            try:
                ages.append(max(0, bts - int(created)))
            except (TypeError, ValueError):
                pass
        px = price
        if px is None:
            px = info.get("price") or info.get("price_usd")
        sup = supply or info.get("total_supply") or info.get("max_supply")
        try:
            if px is not None and sup is not None:
                mcs.append(float(px) * float(sup))
        except (TypeError, ValueError):
            pass

    # Census funding (full 30d e492 tape).
    census = {}
    callers = OUT / "callers.json"
    if callers.is_file():
        blob = json.loads(callers.read_text())
        census = next((r for r in blob.get("callers") or [] if r.get("addr") == SEED), {}) or {}

    report = {
        "addr": SEED,
        "n_events": len(acts),
        "window_hours": round(window_h, 1),
        "n_buys": len(buys),
        "n_sells": len(sells),
        "n_sessions": len(sessions),
        "n_open": n_open,
        "partial_sells": partials,
        "full_closes": closes,
        "sessions_with_adds": len(adds),
        "reentries_in_window": reentries,
        "hold": {
            "p25": qtile(holds, 0.25),
            "median": qtile(holds, 0.5),
            "p75": qtile(holds, 0.75),
            "p90": qtile(holds, 0.9),
            "bands": dict(hold_bands),
            "pct_le_60s": pct(sum(1 for h in holds if h <= 60), len(holds)),
            "pct_le_300s": pct(sum(1 for h in holds if h <= 300), len(holds)),
        },
        "pnl": {
            "session_wr": pct(len(wins), len(sessions)),
            "win_med_usd": qtile([s["pnl"] for s in wins], 0.5) if wins else None,
            "loss_med_usd": qtile([s["pnl"] for s in losses], 0.5) if losses else None,
            "win_sum": round(sum(s["pnl"] for s in wins), 2),
            "loss_sum": round(sum(s["pnl"] for s in losses), 2),
            "med_roi": qtile(roi, 0.5),
            "p90_roi": qtile(roi, 0.9),
            "n_2x": sum(1 for x in roi if x >= 1.0),
        },
        "size": {
            "med_first_usd": qtile(clips, 0.5),
            "p25_first_usd": qtile(clips, 0.25),
            "p75_first_usd": qtile(clips, 0.75),
            "dust_lt_10": pct(sum(1 for c in clips if c < 10), len(clips)),
        },
        "quotes": quotes.most_common(),
        "launchpads": lps.most_common(),
        "utc_hour_buys": dict(sorted(hours.items())),
        "age_bands": dict(Counter(band_age(a) for a in ages)),
        "mc_bands": dict(Counter(band_mc(m) for m in mcs)),
        "n_age": len(ages),
        "n_mc": len(mcs),
        "census_30d": census,
    }
    dest = OUT / "seed_style.json"
    dest.write_text(json.dumps(report, indent=2, default=str))

    def line(label, xs, order):
        tot = sum(xs.get(k, 0) for k in order) or 1
        bits = "  ".join(f"{k} {pct(xs.get(k,0), tot):.0f}%" for k in order if xs.get(k))
        log(f"  {label}: {bits}")

    log(f"\nwindow {window_h:.1f}h  events={len(acts)}  sessions={len(sessions)} open={n_open}")
    log(
        f"holds  p25={report['hold']['p25']:.0f}s  med={report['hold']['median']:.0f}s  "
        f"p75={report['hold']['p75']:.0f}s  p90={report['hold']['p90']:.0f}s  "
        f"<=60s {report['hold']['pct_le_60s']:.0f}%  <=5m {report['hold']['pct_le_300s']:.0f}%"
    )
    line("hold bands", hold_bands, ["<1m", "1-5m", "5-15m", "15-60m", "1-6h", ">6h"])
    log(
        f"session WR {report['pnl']['session_wr']:.0f}%  "
        f"win med ${report['pnl']['win_med_usd']}  loss med ${report['pnl']['loss_med_usd']}  "
        f"win$ {report['pnl']['win_sum']}  loss$ {report['pnl']['loss_sum']}  "
        f"med ROI {100*(report['pnl']['med_roi'] or 0):.1f}%  2x-count {report['pnl']['n_2x']}"
    )
    log(
        f"clip p25/med/p75 ${report['size']['p25_first_usd']:.0f}/"
        f"${report['size']['med_first_usd']:.0f}/${report['size']['p75_first_usd']:.0f}  "
        f"dust<10 {report['size']['dust_lt_10']:.0f}%"
    )
    log(f"adds {len(adds)}/{len(sessions)} sessions  partial sells {partials}  full closes {closes}  reentries {reentries}")
    log(f"quotes {quotes.most_common(6)}")
    log(f"launchpads {lps.most_common(8)}")
    busy = hours.most_common(6)
    log(f"busiest UTC hours {busy}")
    line("token age", report["age_bands"], ["<1m", "1-5m", "5-15m", "15-60m", "1-6h", "6-24h", "1-7d", ">7d", "unknown"])
    line("entry MC", report["mc_bands"], ["<5k", "5-20k", "20-50k", "50-100k", "100-500k", ">500k", "unknown"])
    if census:
        log(
            f"e492 30d  {census.get('n')} swaps  {census.get('days_active')}d  "
            f"{census.get('swaps_per_day')}/day  "
            f"USDG {100*(census.get('usdg_share') or 0):.0f}%  "
            f"native {100*(census.get('native_share') or 0):.0f}%  "
            f"WETH {100*(census.get('weth_share') or 0):.0f}%"
        )
    log(f"wrote {dest}")


if __name__ == "__main__":
    main()
