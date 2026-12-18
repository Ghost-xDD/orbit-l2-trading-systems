#!/usr/bin/env python3
"""Score e492 callers against the seed grinder profile.

On-chain gates first (days-active, swap count, funding mix), then GMGN
session reconstruction. `avg_holding_period` is ignored — it is contaminated
by unsold bags.

    python3 score.py
    python3 score.py --min-days 18 --min-swaps 80 --top 60
"""
from __future__ import annotations

import argparse
import json
import math
import os
import re
import statistics as st
import subprocess
import threading
import time
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor

from pathlib import Path

from common import HERE, OUT, SEED, log

CHAIN = "robinhood"
MIN_INTERVAL_S = 0.8
_rate_lock = threading.Lock()
_next_ok_at = [0.0]


def _throttle() -> None:
    with _rate_lock:
        wait = _next_ok_at[0] - time.monotonic()
        if wait > 0:
            time.sleep(wait)
        _next_ok_at[0] = time.monotonic() + MIN_INTERVAL_S


def _backoff(seconds: float) -> None:
    with _rate_lock:
        _next_ok_at[0] = max(_next_ok_at[0], time.monotonic() + seconds)


def cli(*args, timeout=60, tries=4):
    for attempt in range(tries):
        _throttle()
        try:
            p = subprocess.run(
                ["gmgn-cli", *args, "--raw"],
                capture_output=True,
                text=True,
                timeout=timeout,
            )
        except subprocess.TimeoutExpired:
            continue
        if p.returncode == 0 and p.stdout.strip():
            try:
                return json.loads(p.stdout)
            except json.JSONDecodeError:
                return None
        err = (p.stderr or "")[:400]
        if "429" in err or "RATE_LIMIT" in err:
            m = re.search(r"~(\d+)s remaining", err)
            nap = int(m.group(1)) + 5 if m else 60
            log(f"  rate-limited, sleeping {nap}s")
            _backoff(nap)
            continue
        if attempt == tries - 1:
            log(f"  failed: {' '.join(args[:3])}: {err.strip()[:160]}")
    return None


def g(obj, *path, default=0.0):
    cur = obj or {}
    for k in path:
        cur = (cur or {}).get(k)
        if cur is None:
            return default
    try:
        return float(cur)
    except (TypeError, ValueError):
        return cur


def stats(wallet: str, period: str):
    return cli("portfolio", "stats", "--chain", CHAIN, "--wallet", wallet, "--period", period)


def fetch_activity(wallet: str, max_pages: int, page_size: int = 20, kind=None):
    acts, cursor = [], None
    types = kind or ["buy", "sell"]
    for _ in range(max_pages):
        args = ["portfolio", "activity", "--chain", CHAIN, "--wallet", wallet, "--limit", str(page_size)]
        for t in types:
            args += ["--type", t]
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


def reconstruct(acts):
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
            quote = float(e.get("quote_amount") or 0) if e.get("quote_amount") not in (None, "") else 0.0
            usd = float(e.get("cost_usd") or 0) if e.get("cost_usd") not in (None, "") else 0.0
            qsym = ((e.get("quote_token") or {}).get("symbol") or "?").upper()
            if kind == "buy":
                if cur is None:
                    cur = dict(
                        token=tok,
                        open_ts=ts,
                        buy_quote=0.0,
                        sell_quote=0.0,
                        buy_usd=0.0,
                        sell_usd=0.0,
                        n_buys=0,
                        buy_ts=[],
                        quote_syms=set(),
                        launchpad=e.get("launchpad_platform") or e.get("launchpad") or "",
                        first_buy_usd=usd,
                    )
                cur["buy_quote"] += quote
                cur["buy_usd"] += usd
                cur["n_buys"] += 1
                cur["buy_ts"].append(ts)
                cur["quote_syms"].add(qsym)
            elif kind == "sell" and cur is not None:
                cur["sell_quote"] += quote
                sell_usd = float(e.get("cost_usd") or 0) if e.get("cost_usd") not in (None, "") else 0.0
                cur["sell_usd"] += sell_usd
                cur["quote_syms"].add(qsym)
                if int(e.get("is_open_or_close") or 0) == 1:
                    cur["close_ts"] = ts
                    cur["hold_s"] = max(0, ts - cur["open_ts"])
                    # Prefer USD; quote units mix WETH/USDG/RDDT.
                    if cur["buy_usd"] > 0 or cur["sell_usd"] > 0:
                        cur["pnl"] = cur["sell_usd"] - cur["buy_usd"]
                    else:
                        cur["pnl"] = cur["sell_quote"] - cur["buy_quote"]
                    sessions.append(cur)
                    cur = None
        if cur is not None:
            n_open += 1
    return sessions, n_open


def buy_sig(acts) -> set:
    return {
        ((a.get("token") or {}).get("address") or "", a.get("timestamp") or 0)
        for a in acts
        if a.get("event_type") == "buy"
    }


def share(pred, pool):
    return (sum(1 for s in pool if pred(s)) / len(pool)) if pool else None


def funding_vec(row: dict) -> list[float]:
    return [row.get("native_share") or 0, row.get("weth_share") or 0, row.get("usdg_share") or 0, row.get("other_share") or 0]


def l1(a, b) -> float:
    return sum(abs(x - y) for x, y in zip(a, b))


def shortlist_onchain(callers: list[dict], args) -> list[dict]:
    seed = next((r for r in callers if r["addr"] == SEED), None)
    seed_fund = funding_vec(seed) if seed else [0.0, 0.0, 1.0, 0.0]
    kept = []
    for r in callers:
        if r["days_active"] < args.min_days:
            continue
        if r["n"] < args.min_swaps:
            continue
        # Drop ETH-spray bots. Seed in the current window is USDG-quote.
        dist = l1(funding_vec(r), seed_fund)
        r = dict(r)
        r["fund_l1"] = round(dist, 4)
        if dist > args.max_fund_l1:
            continue
        kept.append(r)
    # >= 2 disables the mix gate; keep caller order (cadence / seed-neighbor).
    if args.max_fund_l1 < 2:
        kept.sort(key=lambda r: (r["fund_l1"], -r["days_active"], -r["n"]))
    if seed and not any(r["addr"] == SEED for r in kept):
        extra = dict(seed)
        extra["fund_l1"] = 0.0
        kept.insert(0, extra)
    return kept[: args.top]


def profile_one(item):
    row, pages = item
    addr = row["addr"]
    s7, s30 = stats(addr, "7d"), stats(addr, "30d")
    acts = fetch_activity(addr, max_pages=pages)
    sessions, n_open = reconstruct(acts)
    holds = [s["hold_s"] for s in sessions]
    wins = [s for s in sessions if s.get("pnl", 0) > 0]
    buys = [a for a in acts if a.get("event_type") == "buy"]
    ev_ts = [a.get("timestamp") or 0 for a in acts if a.get("timestamp")]
    lp = Counter(s["launchpad"] or "(none)" for s in sessions)
    tokens30 = int(g(s30, "pnl_stat", "token_num") or 0)
    moon = (g(s30, "pnl_stat", "pnl_2x_5x_num") + g(s30, "pnl_stat", "pnl_gt_5x_num")) / max(1.0, tokens30)
    daily = (s7 or {}).get("daily_profit_7d") or (s30 or {}).get("daily_profit_7d") or []
    profits = [float(d.get("profit") or 0) for d in daily] if isinstance(daily, list) else []
    pos = [p for p in profits if p > 0]
    lumpy = (max(pos) / sum(pos)) if pos else None

    return dict(
        addr=addr,
        is_seed=row.get("is_seed", addr == SEED),
        n_e492=row.get("n") or row.get("n_e492") or 0,
        days_active=row.get("days_active") or 0,
        swaps_per_day=row.get("swaps_per_day") or 0,
        native_share=row.get("native_share") or 0,
        weth_share=row.get("weth_share") or 0,
        usdg_share=row.get("usdg_share") or 0,
        other_share=row.get("other_share") or 0,
        token_hits=row.get("token_hits") or 0,
        handle=((s30 or s7 or {}).get("common") or {}).get("twitter_username")
        or ((s30 or s7 or {}).get("common") or {}).get("name")
        or "",
        tags=((s30 or s7 or {}).get("common") or {}).get("tags") or [],
        wr7=g(s7, "pnl_stat", "winrate"),
        wr30=g(s30, "pnl_stat", "winrate"),
        profit7_usd=g(s7, "realized_profit"),
        profit30_usd=g(s30, "realized_profit"),
        roi30=g(s30, "realized_profit_pnl"),
        buys30=int(g(s30, "buy") or 0),
        tokens30=tokens30,
        moon_share30=moon,
        rug_share30=g(s30, "pnl_stat", "pnl_lt_nd5_num") / max(1.0, tokens30),
        lumpy7=lumpy,
        n_events=len(acts),
        n_sessions=len(sessions),
        n_open_bags=n_open,
        med_hold_s=st.median(holds) if holds else None,
        p25_hold_s=st.quantiles(holds, n=4)[0] if len(holds) >= 4 else (min(holds) if holds else None),
        pct_le_60s=share(lambda s: s["hold_s"] <= 60, sessions),
        pct_le_300s=share(lambda s: s["hold_s"] <= 300, sessions),
        session_wr=share(lambda s: s.get("pnl", 0) > 0, sessions),
        session_pnl_usd=round(sum(s.get("pnl") or 0 for s in sessions), 2) if sessions else None,
        med_buy_usd=round(st.median([s["first_buy_usd"] for s in sessions if s.get("first_buy_usd")]), 2)
        if any(s.get("first_buy_usd") for s in sessions)
        else None,
        dust_share=share(lambda s: (s.get("first_buy_usd") or 0) < 5, sessions),
        launchpads=lp.most_common(4),
        buy_sig=buy_sig(buys),
        window_hours=round((max(ev_ts) - min(ev_ts)) / 3600.0, 1) if len(ev_ts) > 1 else None,
    )


def verdict(r: dict, args) -> str:
    if r.get("is_seed"):
        return "SEED"
    if r["n_sessions"] < args.min_sessions:
        return "thin-sample"
    if (r.get("clone_overlap") or 0) >= args.clone_min:
        return "clone-of-seed"
    wr_ok = (r.get("wr30") or 0) >= args.min_wr30
    wr_near = (r.get("wr30") or 0) >= args.near_wr30
    if (r.get("profit30_usd") or 0) <= 0:
        return "unprofitable"
    if (r.get("lumpy7") or 0) >= args.max_lumpy:
        return "lumpy"
    if (r.get("moon_share30") or 0) >= args.max_moon:
        return "moon-dependent"
    med, p60 = r.get("med_hold_s"), r.get("pct_le_60s") or 0
    if med is None:
        return "thin-sample"
    if med <= 60 or p60 >= 0.5:
        return "scalper"
    if p60 > args.max_pct_60s or med < args.min_med_hold:
        return "too-fast"
    if (r.get("dust_share") or 0) >= 0.5:
        return "dust-sprayer"
    if wr_ok:
        return "fit"
    if wr_near:
        return "near-fit"
    return "low-wr"


def style_distance(r: dict, seed: dict) -> float:
    fund = l1(funding_vec(r), funding_vec(seed))
    day = abs((r["days_active"] / 30) - (seed["days_active"] / 30))
    spd_r = math.log1p(r.get("swaps_per_day") or 0)
    spd_s = math.log1p(seed.get("swaps_per_day") or 0)
    cadence = abs(spd_r - spd_s) / max(1.0, spd_s)
    hold_r = math.log1p(r.get("med_hold_s") or 1)
    hold_s = math.log1p(seed.get("med_hold_s") or 1)
    hold = abs(hold_r - hold_s) / max(1.0, hold_s)
    wr = abs((r.get("wr30") or 0) - (seed.get("wr30") or 0))
    return round(1.4 * fund + 0.8 * day + 0.6 * cadence + 0.8 * hold + 1.2 * wr, 4)


def fmt_pct(v):
    return "-" if v is None else f"{100 * v:.0f}%"


def fmt_hold(v):
    if v is None:
        return "-"
    if v < 90:
        return f"{v:.0f}s"
    if v < 3600:
        return f"{v / 60:.0f}m"
    return f"{v / 3600:.1f}h"


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--callers", default=str(OUT / "callers.json"))
    ap.add_argument("--out", default=str(OUT / "scored.json"))
    ap.add_argument("--min-days", type=int, default=18)
    ap.add_argument("--min-swaps", type=int, default=80)
    ap.add_argument("--max-fund-l1", type=float, default=0.6)
    ap.add_argument("--top", type=int, default=60)
    ap.add_argument("--pages", type=int, default=12)
    ap.add_argument("--workers", type=int, default=3)
    ap.add_argument("--min-wr30", type=float, default=0.75)
    ap.add_argument("--near-wr30", type=float, default=0.55)
    ap.add_argument("--min-sessions", type=int, default=12)
    ap.add_argument("--min-med-hold", type=float, default=180)
    ap.add_argument("--max-pct-60s", type=float, default=0.25)
    ap.add_argument("--max-lumpy", type=float, default=0.55)
    ap.add_argument("--max-moon", type=float, default=0.15)
    ap.add_argument("--clone-min", type=int, default=3)
    ap.add_argument("--rejudge", default="", help="Re-run clone+verdict on an existing scored.json")
    args = ap.parse_args()

    if args.rejudge:
        profiles = json.loads(open(args.rejudge).read())
        log(f"rejudge {len(profiles)} rows from {args.rejudge}")
        sigs = {}
        with ThreadPoolExecutor(max_workers=args.workers) as ex:
            addrs = [r["addr"] for r in profiles]
            for i, (addr, acts) in enumerate(zip(addrs, ex.map(lambda a: fetch_activity(a, 4, kind=["buy"]), addrs)), 1):
                sigs[addr] = buy_sig(acts)
                log(f"  buys {i}/{len(addrs)}")
        seed_sig = sigs.get(SEED) or set()
        for r in profiles:
            r["clone_overlap"] = len((sigs.get(r["addr"]) or set()) & seed_sig) if r["addr"] != SEED else 0
            r["verdict"] = verdict(r, args)
            r.pop("buy_sig", None)
        seed = next((r for r in profiles if r["addr"] == SEED), None)
        for r in profiles:
            r["style_l1"] = style_distance(r, seed) if seed and r["addr"] != SEED else 0.0
    else:
        src = json.loads(open(args.callers).read())
        callers = src["callers"]
        picked = shortlist_onchain(callers, args)
        log(
            f"{len(callers)} callers -> {len(picked)} on-chain shortlist "
            f"(days>={args.min_days}, swaps>={args.min_swaps})"
        )

        jobs = [(row, args.pages) for row in picked]
        profiles = []
        with ThreadPoolExecutor(max_workers=args.workers) as ex:
            for i, r in enumerate(ex.map(profile_one, jobs), 1):
                if r:
                    profiles.append(r)
                log(f"  profiled {i}/{len(jobs)}")

        seed = next((r for r in profiles if r["addr"] == SEED), None)
        seed_sig = (seed or {}).get("buy_sig") or set()
        for r in profiles:
            r["clone_overlap"] = (
                len((r.get("buy_sig") or set()) & seed_sig) if r["addr"] != SEED else 0
            )
            r["verdict"] = verdict(r, args)
            r["style_l1"] = style_distance(r, seed) if seed and r["addr"] != SEED else 0.0
            r.pop("buy_sig", None)

    order = {
        "SEED": 0,
        "fit": 1,
        "near-fit": 2,
        "too-fast": 3,
        "thin-sample": 3,
        "low-wr": 4,
        "lumpy": 5,
        "moon-dependent": 6,
        "dust-sprayer": 7,
        "unprofitable": 8,
        "scalper": 9,
        "clone-of-seed": 10,
    }
    profiles.sort(key=lambda r: (order.get(r["verdict"], 20), r.get("style_l1") or 9, -(r.get("wr30") or 0)))

    dest = Path(args.out)
    dest.write_text(json.dumps(profiles, indent=2))

    fits = [r for r in profiles if r["verdict"] == "fit"]
    near = [r for r in profiles if r["verdict"] == "near-fit"]
    log(f"\n{len(fits)} fit, {len(near)} near-fit / {len(profiles)} -> {dest}\n")
    hdr = (
        f"{'addr':<14}{'verdict':<16}{'d':>3}{'e492':>6}{'wr30':>6}{'pnl30':>8}"
        f"{'medH':>6}{'<60s':>5}{'sess':>5}{'moon':>5}{'dist':>6}  fund / handle"
    )
    print(hdr)
    for r in profiles:
        fund = f"W{r['weth_share']:.0%}/U{r['usdg_share']:.0%}/N{r['native_share']:.0%}"
        print(
            f"{r['addr'][:12]:<14}{r['verdict']:<16}{r['days_active']:>3}{r['n_e492']:>6}"
            f"{fmt_pct(r.get('wr30')):>6}{(r.get('profit30_usd') or 0):>8.0f}"
            f"{fmt_hold(r.get('med_hold_s')):>6}{fmt_pct(r.get('pct_le_60s')):>5}"
            f"{r.get('n_sessions') or 0:>5}{fmt_pct(r.get('moon_share30')):>5}"
            f"{r.get('style_l1') or 0:>6.2f}  {fund} {r.get('handle') or ''}"
        )

    shown = fits + near
    if shown:
        print("\nfits / near-fits:")
        for r in shown:
            mix = ", ".join(f"{k} {v}" for k, v in (r.get("launchpads") or [])[:3])
            print(
                f"  {r['verdict']:<8} {r['addr']}  wr30={fmt_pct(r['wr30'])}  "
                f"medHold={fmt_hold(r['med_hold_s'])}  clone={r.get('clone_overlap')}  "
                f"dist={r['style_l1']:.2f}  {mix}"
            )


if __name__ == "__main__":
    os.chdir(HERE)
    main()
