#!/usr/bin/env python3
"""Discover and screen Robinhood-chain trader wallets via the official `gmgn-cli`.

Motivation: the wallet *leaderboard* endpoint used in 2026-07-15 (see README /
FETCH_RUNBOOK) is an unofficial Cloudflare-gated endpoint that needs a live
browser. This script reaches a comparable candidate pool using only official,
API-key-authenticated CLI calls, so it can be re-run unattended.

Two candidate sources, unioned:

  1. Seed roster from the 2026-07-15 leaderboard snapshot (`roster_final.json`),
     so a known-good cohort is always re-screened.
  2. Bottom-up: recent high-volume Robinhood tokens (`market trending`) ->
     their most profitable smart-money traders (`token traders`). This finds
     wallets that never appeared on the July snapshot.

Then every candidate is screened with `portfolio stats` for 7d and 30d.

Screening is deliberately *not* "who made the most money". Our copy path enters
~0.7-1.1s after the leader (`ws_to_position_ms`), so a leader whose edge decays
inside that window is unprofitable for us no matter how good their own PnL is
(see docs/superpowers/revisit/2026-07-29-exit-mode-leader-analysis-handoff.md).
Latency tolerance is therefore a first-class filter, not a tiebreak.

Usage:
    python3 discover_robinhood_traders.py                 # full run
    python3 discover_robinhood_traders.py --no-discovery  # re-screen seed only
"""
import argparse
import json
import os
import re
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor

CHAIN = "robinhood"
HERE = os.path.dirname(os.path.abspath(__file__))

# GMGN rate-limits hard and escalates to a temporary IP ban that *extends* on
# further requests, so the throttle is global and every 429 is slept out in full
# rather than retried. Learned the hard way: 6 concurrent workers with blind
# retries earned a 5-minute ban mid-run.
MIN_INTERVAL_S = 0.8
_rate_lock = threading.Lock()
_next_ok_at = [0.0]


def _throttle():
    with _rate_lock:
        wait = _next_ok_at[0] - time.monotonic()
        if wait > 0:
            time.sleep(wait)
        _next_ok_at[0] = time.monotonic() + MIN_INTERVAL_S


def _backoff(seconds):
    """Push the global gate out so all threads stall together."""
    with _rate_lock:
        _next_ok_at[0] = max(_next_ok_at[0], time.monotonic() + seconds)


def cli(*args, timeout=60, tries=4):
    """Run gmgn-cli with --raw and parse JSON, respecting a global rate gate."""
    for attempt in range(tries):
        _throttle()
        try:
            p = subprocess.run(
                ["gmgn-cli", *args, "--raw"],
                capture_output=True, text=True, timeout=timeout,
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
            print(f"  rate-limited, sleeping {nap}s", file=sys.stderr)
            _backoff(nap)
            continue
        if attempt == tries - 1:
            print(f"  failed: {' '.join(args[:3])}: {err.strip()[:160]}", file=sys.stderr)
    return None


# ---------------------------------------------------------------- discovery

def trending_tokens(interval, limit=100, min_smart_degen=3):
    d = cli("market", "trending", "--chain", CHAIN, "--interval", interval,
            "--order-by", "volume", "--direction", "desc", "--limit", str(limit),
            "--min-smart-degen-count", str(min_smart_degen))
    if not d:
        return []
    return (d.get("data") or {}).get("rank") or []


def top_traders(token_address, limit=25):
    """Most profitable smart-money traders of one token."""
    d = cli("token", "traders", "--chain", CHAIN, "--address", token_address,
            "--limit", str(limit), "--order-by", "profit", "--direction", "desc",
            "--tag", "smart_degen")
    if not d:
        return []
    rows = d.get("list") or (d.get("data") or {}).get("list") or []
    return [r.get("address") for r in rows if r.get("address")]


def discover(intervals=("24h", "6h"), max_tokens=40, workers=2):
    tokens, seen = [], set()
    for iv in intervals:
        for t in trending_tokens(iv):
            addr = t.get("address")
            if addr and addr not in seen:
                seen.add(addr)
                tokens.append(t)

    # Prefer tokens that actually ran -- their top traders are the ones who
    # captured a real move, not just wallets active on high-volume chop.
    tokens.sort(key=lambda t: t.get("history_highest_market_cap") or 0, reverse=True)
    tokens = tokens[:max_tokens]
    print(f"discovery: {len(tokens)} candidate tokens", file=sys.stderr)

    wallets = set()
    with ThreadPoolExecutor(max_workers=workers) as ex:
        for addrs in ex.map(lambda t: top_traders(t["address"]), tokens):
            wallets.update(addrs)
    print(f"discovery: {len(wallets)} distinct smart-money wallets", file=sys.stderr)
    return wallets


# ---------------------------------------------------------------- screening

def stats(wallet, period):
    return cli("portfolio", "stats", "--chain", CHAIN, "--wallet", wallet,
               "--period", period)


def screen_one(wallet):
    s7, s30 = stats(wallet, "7d"), stats(wallet, "30d")
    if not s30 and not s7:
        return None

    def g(s, *path, default=0.0):
        cur = s or {}
        for k in path:
            cur = (cur or {}).get(k)
            if cur is None:
                return default
        try:
            return float(cur)
        except (TypeError, ValueError):
            return cur

    base = s30 or s7
    common = (base or {}).get("common") or {}
    buys30 = int(g(s30, "buy") or 0)

    return dict(
        addr=wallet,
        handle=common.get("twitter_username") or common.get("name") or "",
        tags=common.get("tags") or [],
        # 7d
        pnl7=g(s7, "realized_profit_pnl"),
        profit7_usd=g(s7, "realized_profit"),
        wr7=g(s7, "pnl_stat", "winrate"),
        hold7_h=g(s7, "pnl_stat", "avg_holding_period") / 3600.0,
        tokens7=int(g(s7, "pnl_stat", "token_num") or 0),
        buys7=int(g(s7, "buy") or 0),
        # 30d
        pnl30=g(s30, "realized_profit_pnl"),
        profit30_usd=g(s30, "realized_profit"),
        wr30=g(s30, "pnl_stat", "winrate"),
        hold30_h=g(s30, "pnl_stat", "avg_holding_period") / 3600.0,
        tokens30=int(g(s30, "pnl_stat", "token_num") or 0),
        buys30=buys30,
        # derived
        avg_buy_usd=(g(s30, "bought_cost") / buys30) if buys30 else 0.0,
        rug_share30=(g(s30, "pnl_stat", "pnl_lt_nd5_num")
                     / max(1.0, g(s30, "pnl_stat", "token_num"))),
        moon_share30=((g(s30, "pnl_stat", "pnl_2x_5x_num")
                       + g(s30, "pnl_stat", "pnl_gt_5x_num"))
                      / max(1.0, g(s30, "pnl_stat", "token_num"))),
        last_ts=int(g(s30, "last_timestamp") or 0),
    )


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--no-discovery", action="store_true",
                    help="screen the seed roster only, skip trending/token-traders crawl")
    ap.add_argument("--max-wallets", type=int, default=200)
    ap.add_argument("--workers", type=int, default=3)
    ap.add_argument("--out", default=os.path.join(HERE, "robinhood_candidates.json"))
    args = ap.parse_args()

    candidates = set()
    seed_path = os.path.join(HERE, "roster_final.json")
    if os.path.exists(seed_path):
        seed = {r["addr"] for r in json.load(open(seed_path))}
        candidates |= seed
        print(f"seed roster: {len(seed)} wallets", file=sys.stderr)

    # Cache the crawl: the trending -> token-traders walk costs ~90 calls and its
    # output is stable enough day-to-day that re-screening shouldn't re-pay it.
    cache_path = os.path.join(HERE, "robinhood_discovered_wallets.json")
    if not args.no_discovery:
        if os.path.exists(cache_path):
            cached = set(json.load(open(cache_path)))
            print(f"discovery cache: {len(cached)} wallets", file=sys.stderr)
            candidates |= cached
        else:
            found = discover()
            json.dump(sorted(found), open(cache_path, "w"), indent=2)
            candidates |= found

    candidates = sorted(candidates)[: args.max_wallets]
    print(f"screening {len(candidates)} wallets...", file=sys.stderr)

    rows = []
    with ThreadPoolExecutor(max_workers=args.workers) as ex:
        for i, r in enumerate(ex.map(screen_one, candidates), 1):
            if r:
                rows.append(r)
            if i % 25 == 0:
                print(f"  {i}/{len(candidates)}", file=sys.stderr)

    json.dump(rows, open(args.out, "w"), indent=2)
    print(f"\n{len(rows)} screened -> {args.out}", file=sys.stderr)


if __name__ == "__main__":
    main()
