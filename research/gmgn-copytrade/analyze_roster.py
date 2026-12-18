#!/usr/bin/env python3
"""Merge GMGN Robinhood-chain 1d/7d/30d wallet leaderboard snapshots into a
deduped, persistence-scored copy-trade roster.

Usage:
    python3 analyze_roster.py lb_1d.json lb_7d.json lb_30d.json [--top N]

Input files are the reassembled JSON bodies from the leaderboard endpoint (see
FETCH_RUNBOOK.md) — each shaped like {"code":0,"data":{"rank":[...]}}.

What this does (all offline, no network calls except the clone-detection step,
which calls the *official* `gmgn-cli` — API-key auth, no Cloudflare involved):

1. Merge the 3 ranked lists by wallet address.
2. Persistence filter: keep wallets present in the top-100 of ALL THREE periods.
   A wallet that's #1 today but absent from the 7d/30d boards is a hot streak,
   not a durable edge (see docs/EDGE-ANALYSIS.md's whole "beware Simpson's
   paradox / small-sample luck" discipline, applied here to wallet selection).
3. Lumpiness: from daily_profit_7d, the fraction of the week's positive PnL that
   landed on a single best day. High lumpiness = one lucky trade dressed as a
   week-long record.
4. Clone detection: pulls each surviving wallet's last-10-buys via `gmgn-cli`
   and unions wallets that share >=3 identical (token_address, timestamp) pairs.
   These are not independent signals (same operator / mirrored wallet) and must
   be collapsed to one signal before counting "N wallets agree" as conviction.
"""
import argparse
import json
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor


def load_rank(path):
    with open(path) as f:
        d = json.load(f)
    return d["data"]["rank"]


def build_ranks(rank_list):
    return {w["address"]: i + 1 for i, w in enumerate(rank_list)}


def lumpiness(daily_profit):
    if not daily_profit:
        return None
    profits = [float(d["profit"]) for d in daily_profit]
    positive_sum = sum(p for p in profits if p > 0)
    if positive_sum <= 0:
        return None
    return max(profits) / positive_sum


def merge(j1, j7, j30):
    rank1, rank7, rank30 = build_ranks(j1), build_ranks(j7), build_ranks(j30)
    by_addr = {}
    for lst in (j7, j1, j30):
        for w in lst:
            by_addr.setdefault(w["address"], w)

    rows = []
    for addr in set(rank1) | set(rank7) | set(rank30):
        w = by_addr.get(addr, {})
        rows.append(dict(
            addr=addr,
            r1=rank1.get(addr), r7=rank7.get(addr), r30=rank30.get(addr),
            pnl1=float(w.get("pnl_1d", 0) or 0),
            pnl7=float(w.get("pnl_7d", 0) or 0),
            pnl30=float(w.get("pnl_30d", 0) or 0),
            wr7=float(w.get("winrate_7d", 0) or 0),
            hold7_h=float(w.get("avg_holding_period_7d", 0) or 0) / 3600.0,
            tags=w.get("tags", []),
            lumpy=lumpiness(w.get("daily_profit_7d", [])),
            handle=w.get("twitter_username") or w.get("name") or "",
        ))
    return rows


def fetch_buy_signature(addr, limit=10, tries=3):
    for attempt in range(tries):
        try:
            out = subprocess.run(
                ["gmgn-cli", "portfolio", "activity", "--chain", "robinhood",
                 "--wallet", addr, "--type", "buy", "--limit", str(limit), "--raw"],
                capture_output=True, text=True, timeout=20,
            ).stdout
            d = json.loads(out)
            acts = d.get("activities", [])
            return addr, {((a.get("token") or {}).get("address", ""), a.get("timestamp", 0)) for a in acts}
        except Exception:
            time.sleep(1 + attempt)
    return addr, None


def dedup_clones(addrs, min_overlap=3, workers=4, quiet=False):
    """Union-find clustering: wallets sharing >= min_overlap identical
    (token, timestamp) buy pairs are treated as one signal."""
    sigs = {}
    with ThreadPoolExecutor(max_workers=workers) as ex:
        for addr, sig in ex.map(fetch_buy_signature, addrs):
            sigs[addr] = sig or set()
            if not quiet:
                print(f"  fetched {addr}: {len(sigs[addr])} buys", file=sys.stderr)

    parent = {a: a for a in addrs}

    def find(x):
        while parent[x] != x:
            x = parent[x]
        return x

    def union(a, b):
        ra, rb = find(a), find(b)
        if ra != rb:
            parent[ra] = rb

    for i, a in enumerate(addrs):
        for b in addrs[i + 1:]:
            if sigs[a] and sigs[b] and len(sigs[a] & sigs[b]) >= min_overlap:
                union(a, b)

    groups = {}
    for a in addrs:
        groups.setdefault(find(a), []).append(a)
    return list(groups.values())


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("lb_1d"); ap.add_argument("lb_7d"); ap.add_argument("lb_30d")
    ap.add_argument("--top", type=int, default=20, help="print top N by 7d rank")
    ap.add_argument("--max-lumpy", type=float, default=0.65,
                     help="drop wallets whose lumpiness exceeds this (default 0.65)")
    ap.add_argument("--skip-dedup", action="store_true",
                     help="skip the clone-detection network calls (faster, no gmgn-cli needed)")
    args = ap.parse_args()

    rows = merge(load_rank(args.lb_1d), load_rank(args.lb_7d), load_rank(args.lb_30d))
    persistent = [r for r in rows if r["r1"] and r["r7"] and r["r30"]]
    print(f"{len(rows)} unique wallets across the 3 lists -> {len(persistent)} persistent "
          f"(top-100 on all 3 periods)", file=sys.stderr)

    clean = [r for r in persistent if r["lumpy"] is None or r["lumpy"] <= args.max_lumpy]
    print(f"{len(clean)} survive the lumpiness filter (max_lumpy={args.max_lumpy})", file=sys.stderr)

    if not args.skip_dedup:
        addrs = [r["addr"] for r in clean]
        print(f"fetching buy signatures for {len(addrs)} wallets via gmgn-cli...", file=sys.stderr)
        groups = dedup_clones(addrs)
        by_addr = {r["addr"]: r for r in clean}
        clone_groups = [g for g in groups if len(g) > 1]
        if clone_groups:
            print(f"\n{len(clone_groups)} clone-group(s) found (collapsing to 1 signal each):", file=sys.stderr)
            for g in clone_groups:
                print(f"  {g}", file=sys.stderr)
        # keep the best-ranked (lowest r7) wallet per group as the group's representative
        reps = []
        for g in groups:
            best = min((by_addr[a] for a in g), key=lambda r: r["r7"])
            best["clone_group_size"] = len(g)
            reps.append(best)
        clean = reps
        print(f"-> {len(clean)} independent signal-groups\n", file=sys.stderr)

    clean.sort(key=lambda r: r["r7"])
    print(f"{'addr':<12}{'r1':>4}{'r7':>4}{'r30':>5}{'pnl1':>6}{'pnl7':>6}{'pnl30':>7}"
          f"{'wr7':>5}{'hold7h':>7}{'lumpy':>7}{'clones':>7}  handle")
    for r in clean[:args.top]:
        lumpy_str = f"{r['lumpy']*100:.0f}%" if r["lumpy"] is not None else "-"
        cg = r.get("clone_group_size", 1)
        print(f"{r['addr'][:10]:<12}{r['r1']:>4}{r['r7']:>4}{r['r30']:>5}"
              f"{r['pnl1']*100:>5.0f}%{r['pnl7']*100:>5.0f}%{r['pnl30']*100:>6.0f}%"
              f"{r['wr7']*100:>4.0f}%{r['hold7_h']:>6.1f}h{lumpy_str:>7}{cg:>7}  {r['handle']}")

    json.dump(clean, open("roster_final.json", "w"), indent=2)
    print("\nfull roster written to roster_final.json", file=sys.stderr)


if __name__ == "__main__":
    main()
