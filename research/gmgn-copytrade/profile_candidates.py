#!/usr/bin/env python3
"""Stage 2: profile shortlisted Robinhood wallets for *copyability by our bot*.

Why this exists separately from `discover_robinhood_traders.py`: GMGN's
`pnl_stat.avg_holding_period` is an average over tokens including bags never
sold, so it is useless for latency screening. It reports 122h for NEO
(`0xe28601398a...`), whose reconstructed median hold is 13.5s. Any decision
based on that field would be exactly backwards.

So we reconstruct round-trip sessions from the raw activity log, using the same
rules as the exit-mode analysis
(docs/superpowers/revisit/2026-07-29-exit-mode-leader-analysis-handoff.md):

  - open on the first buy while flat
  - close on a sell with `is_open_or_close == 1` (GMGN's full-close flag)
  - hold_secs = close_ts - open_ts
  - pnl_quote = sum(sell quote_amount) - sum(buy quote_amount), per quote token

The metrics that decide whether we can profit from copying a wallet:

  med_hold_s / pct_le_60s  Our entry lands ~0.7-1.1s after the leader
                           (`ws_to_position_ms`). A wallet whose median hold is
                           seconds cannot be mirrored -- we buy their exit.
  long_pnl vs short_pnl    Where their money is actually made. Edge concentrated
                           in >300s holds is edge we can still reach.
  avg_open_quote           Dust sprayers (NEO/Yoda at 0.00033 ETH) need a
                           `min_buy_weth` floor or they generate junk copies.
  launchpad mix            Gated launchpads revert through RadarSwapperV4 (see
                           docs/superpowers/v4-execution/2026-07-29-launchpad-entrypoint-execution-design.md).
                           A great wallet trading only gated venues is not
                           executable for us today.

Usage:
    python3 profile_candidates.py                # shortlist from candidates file
    python3 profile_candidates.py --top 24
"""
import argparse
import json
import os
import statistics as st
import sys
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor

from discover_robinhood_traders import CHAIN, cli

HERE = os.path.dirname(os.path.abspath(__file__))

# Our current roster (addresses per core/src/config.rs + the exit-mode handoff),
# always profiled so new candidates are read against a known baseline rather
# than in the abstract.
BASELINES = {
    "0x7a2363a401b2340c7941dd2eeff0196a5078d2e6": "OURS: HunterOnlyETH (mirror)",
    "0x3391a39a1b508e54a361924a26056c01c1c2c07d": "OURS: Reljoo (follow_leader)",
    "0x371903abb32f5f69b536b77495e92adedfea25da": "OURS: Yoda (backstop_only)",
    "0xe28601398a5448d1147e6e8b0e0c6d686f0d216d": "OURS: NEO (backstop_only)",
}


def fetch_activity(wallet, max_pages=4, page_size=20):
    """Paginate a wallet's buy+sell log.

    Upstream silently caps page size at 20 regardless of `--limit`, so depth
    comes from `max_pages` only: 10 pages == ~200 events, not 1000.
    """
    acts, cursor = [], None
    for _ in range(max_pages):
        args = ["portfolio", "activity", "--chain", CHAIN, "--wallet", wallet,
                "--type", "buy", "--type", "sell", "--limit", str(page_size)]
        if cursor:
            args += ["--cursor", cursor]
        d = cli(*args)
        if not d:
            break
        page = d.get("activities") or []
        if not page:
            break
        acts.extend(page)
        cursor = d.get("next")
        if not cursor:
            break
    return acts


def f(x, default=0.0):
    try:
        return float(x)
    except (TypeError, ValueError):
        return default


def reconstruct(acts):
    """Group activity into per-token round-trip sessions."""
    by_token = defaultdict(list)
    for a in acts:
        tok = (a.get("token") or {}).get("address")
        if tok:
            by_token[tok].append(a)

    sessions, n_open = [], 0
    for tok, evs in by_token.items():
        evs.sort(key=lambda e: e.get("timestamp") or 0)
        cur = None
        for e in evs:
            kind = e.get("event_type")
            ts = e.get("timestamp") or 0
            quote = f(e.get("quote_amount"))
            qsym = ((e.get("quote_token") or {}).get("symbol") or "?").upper()
            if kind == "buy":
                if cur is None:
                    cur = dict(token=tok, open_ts=ts, buy_quote=0.0, sell_quote=0.0,
                               n_buys=0, buy_ts=[], quote_syms=set(),
                               launchpad=e.get("launchpad_platform") or e.get("launchpad") or "",
                               first_buy_quote=quote)
                cur["buy_quote"] += quote
                cur["n_buys"] += 1
                cur["buy_ts"].append(ts)
                cur["quote_syms"].add(qsym)
            elif kind == "sell" and cur is not None:
                cur["sell_quote"] += quote
                cur["quote_syms"].add(qsym)
                if int(e.get("is_open_or_close") or 0) == 1:
                    cur["close_ts"] = ts
                    cur["hold_s"] = max(0, ts - cur["open_ts"])
                    cur["pnl_quote"] = cur["sell_quote"] - cur["buy_quote"]
                    sessions.append(cur)
                    cur = None
        if cur is not None:
            n_open += 1
    return sessions, n_open


def profile(item):
    wallet, meta, pages = item
    acts = fetch_activity(wallet, max_pages=pages)
    if not acts:
        return None
    sessions, n_open = reconstruct(acts)

    # Only single-quote-token WETH sessions get PnL attribution -- mixing a TSLA
    # or native-ETH quote into a WETH sum produces meaningless numbers.
    weth = [s for s in sessions if s["quote_syms"] == {"WETH"}]
    holds = [s["hold_s"] for s in sessions]

    def share(pred, pool):
        return (sum(1 for s in pool if pred(s)) / len(pool)) if pool else None

    short = [s for s in weth if s["hold_s"] <= 60]
    long_ = [s for s in weth if s["hold_s"] > 300]
    lp = Counter(s["launchpad"] or "(none)" for s in sessions)
    ev_ts = [a.get("timestamp") or 0 for a in acts if a.get("timestamp")]

    return dict(
        addr=wallet,
        label=meta.get("label", ""),
        handle=meta.get("handle", ""),
        n_events=len(acts),
        # Sampled window -- PnL below only covers this span, NOT the 30d stage-1
        # numbers, and excludes bags still open (n_open_bags).
        window_start=min(ev_ts) if ev_ts else None,
        window_end=max(ev_ts) if ev_ts else None,
        window_hours=round((max(ev_ts) - min(ev_ts)) / 3600.0, 1) if len(ev_ts) > 1 else None,
        n_open_bags=n_open,
        n_sessions=len(sessions),
        n_weth_sessions=len(weth),
        med_hold_s=st.median(holds) if holds else None,
        p90_hold_s=(st.quantiles(holds, n=10)[-1] if len(holds) >= 10
                    else (max(holds) if holds else None)),
        pct_le_5s=share(lambda s: s["hold_s"] <= 5, sessions),
        pct_le_60s=share(lambda s: s["hold_s"] <= 60, sessions),
        pct_le_300s=share(lambda s: s["hold_s"] <= 300, sessions),
        short_n=len(short),
        short_pnl=round(sum(s["pnl_quote"] for s in short), 6),
        short_wr=share(lambda s: s["pnl_quote"] > 0, short),
        long_n=len(long_),
        long_pnl=round(sum(s["pnl_quote"] for s in long_), 6),
        long_wr=share(lambda s: s["pnl_quote"] > 0, long_),
        total_pnl_weth=round(sum(s["pnl_quote"] for s in weth), 6),
        med_open_quote=round(st.median([s["first_buy_quote"] for s in weth]), 6) if weth else None,
        dust_open_share=share(lambda s: s["first_buy_quote"] < 0.01, weth),
        multi_tx_open_share=share(
            lambda s: sum(1 for t in s["buy_ts"] if t - s["open_ts"] <= 10) >= 3, sessions),
        launchpads=lp.most_common(4),
        # carried from stage 1 for the final table
        profit30_usd=meta.get("profit30_usd"),
        wr30=meta.get("wr30"),
        buys30=meta.get("buys30"),
        avg_buy_usd=meta.get("avg_buy_usd"),
    )


def verdict(r):
    """Map a reconstructed profile onto our exit_mode decision sketch."""
    med, p60 = r["med_hold_s"], r["pct_le_60s"]
    if med is None or r["n_sessions"] < 8:
        return "insufficient-data"
    if med <= 60 or (p60 or 0) >= 0.5:
        return "uncopyable-scalper"
    if med >= 600 and (p60 or 0) <= 0.25:
        return "FOLLOW-viable"
    return "backstop-only"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--candidates", default=os.path.join(HERE, "robinhood_candidates.json"))
    ap.add_argument("--top", type=int, default=24)
    ap.add_argument("--pages", type=int, default=10,
                    help="activity pages (x20 events) per wallet; 4 pages was too "
                         "shallow and flipped verdicts vs 10 -- do not lower")
    ap.add_argument("--only", nargs="*", default=None,
                    help="profile just these addresses (plus baselines)")
    ap.add_argument("--min-avg-buy-usd", type=float, default=50.0)
    ap.add_argument("--min-wr30", type=float, default=0.42)
    ap.add_argument("--workers", type=int, default=3)
    ap.add_argument("--out", default=os.path.join(HERE, "robinhood_profiles.json"))
    args = ap.parse_args()

    rows = json.load(open(args.candidates))
    by_addr = {r["addr"]: r for r in rows}

    if args.only:
        want = {a.lower() for a in args.only}
        shortlist = [by_addr[a] for a in want if a in by_addr]
        print(f"profiling {len(shortlist)} requested wallet(s) + baselines "
              f"at {args.pages} pages", file=sys.stderr)
    else:
        elig = [r for r in rows
                if r["profit30_usd"] > 0
                and (r["wr30"] or 0) >= args.min_wr30
                and r["avg_buy_usd"] >= args.min_avg_buy_usd
                and 120 <= r["buys30"] <= 4000]
        elig.sort(key=lambda r: -r["profit30_usd"])
        shortlist = elig[: args.top]
        print(f"{len(rows)} screened -> {len(elig)} eligible -> profiling top "
              f"{len(shortlist)} at {args.pages} pages", file=sys.stderr)

    targets = {r["addr"]: dict(handle=r["handle"], profit30_usd=r["profit30_usd"],
                               wr30=r["wr30"], buys30=r["buys30"],
                               avg_buy_usd=r["avg_buy_usd"], label="")
               for r in shortlist}
    for addr, label in BASELINES.items():
        base = by_addr.get(addr, {})
        targets.setdefault(addr, dict(handle=base.get("handle", ""),
                                      profit30_usd=base.get("profit30_usd"),
                                      wr30=base.get("wr30"), buys30=base.get("buys30"),
                                      avg_buy_usd=base.get("avg_buy_usd"), label=""))
        targets[addr]["label"] = label

    jobs = [(addr, meta, args.pages) for addr, meta in targets.items()]
    out = []
    with ThreadPoolExecutor(max_workers=args.workers) as ex:
        for i, r in enumerate(ex.map(profile, jobs), 1):
            if r:
                r["verdict"] = verdict(r)
                out.append(r)
            print(f"  {i}/{len(targets)}", file=sys.stderr)

    order = {"FOLLOW-viable": 0, "backstop-only": 1, "uncopyable-scalper": 2,
             "insufficient-data": 3}
    out.sort(key=lambda r: (order[r["verdict"]], -(r["profit30_usd"] or 0)))
    json.dump(out, open(args.out, "w"), indent=2)

    def fmt(v, suffix="", nd=0):
        return "-" if v is None else f"{v*100:.{nd}f}%" if suffix == "%" else f"{v:.{nd}f}"

    def dur(v):
        if v is None:
            return "-"
        return f"{v:.0f}s" if v < 3600 else f"{v/3600:.1f}h"

    print(f"\n{'addr':<12}{'verdict':<20}{'sess':>5}{'open':>5}{'win_h':>7}{'medHold':>9}"
          f"{'p90':>8}{'<=60s':>7}{'shortPnL':>10}{'longPnL':>9}{'medBuy':>8}{'wr30':>6}"
          f"  handle / label")
    for r in out:
        print(f"{r['addr'][:10]:<12}{r['verdict']:<20}{r['n_sessions']:>5}"
              f"{r['n_open_bags']:>5}{(r['window_hours'] or 0):>7.0f}"
              f"{dur(r['med_hold_s']):>9}{dur(r['p90_hold_s']):>8}"
              f"{fmt(r['pct_le_60s'],'%'):>7}{r['short_pnl']:>10.3f}{r['long_pnl']:>9.3f}"
              f"{(r['med_open_quote'] or 0):>8.3f}{fmt(r['wr30'],'%'):>6}  "
              f"{r['handle'][:16]} {r['label']}")

    print("\nlaunchpad mix (executability -- gated venues revert via RadarSwapperV4):")
    for r in out:
        if r["verdict"] in ("FOLLOW-viable", "backstop-only"):
            mix = ", ".join(f"{k} {v}" for k, v in r["launchpads"])
            print(f"  {r['addr'][:10]}  {mix}")
    print(f"\nwrote {args.out}", file=sys.stderr)


if __name__ == "__main__":
    main()
