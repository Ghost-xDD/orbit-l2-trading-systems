#!/usr/bin/env python3
"""Resolve deployer wallets for NEO/Yoda conviction tokens and find clustering.

Goal: identify deployer wallets that both NEO and Yoda repeatedly buy from.
If the same deployer appears 2+ times across leader conviction buys, that
deployer is a "taste signal" — monitoring their new deploys could let us
enter before any leader signal fires.

Uses: gmgn-cli token holders --tag dev  (returns the deployer wallet)

Usage:
    python3 resolve_deployers.py
    python3 resolve_deployers.py --min-conviction 0.03  # lower ETH threshold
"""
import argparse
import json
import os
import subprocess
import sys
import threading
import time
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor, as_completed

CHAIN = "robinhood"
HERE = os.path.dirname(os.path.abspath(__file__))
SNAP = os.path.join(HERE, "snapshots", "2026-07-31")
OUTPUT = os.path.join(HERE, "deployer_clusters.json")

MIN_INTERVAL_S = 0.85
_rate_lock = threading.Lock()
_next_ok_at = [0.0]


def _throttle():
    with _rate_lock:
        wait = _next_ok_at[0] - time.monotonic()
        if wait > 0:
            time.sleep(wait)
        _next_ok_at[0] = time.monotonic() + MIN_INTERVAL_S


def _backoff(seconds):
    with _rate_lock:
        _next_ok_at[0] = max(_next_ok_at[0], time.monotonic() + seconds)


def cli_token_dev(token_address, tries=3):
    """Get deployer wallet for a token via gmgn-cli token holders --tag dev."""
    import re
    for attempt in range(tries):
        _throttle()
        try:
            p = subprocess.run(
                ["gmgn-cli", "token", "holders", "--chain", CHAIN,
                 "--address", token_address, "--tag", "dev", "--limit", "1", "--raw"],
                capture_output=True, text=True, timeout=30,
            )
        except subprocess.TimeoutExpired:
            continue
        if p.returncode == 0 and p.stdout.strip():
            try:
                data = json.loads(p.stdout)
                holders = data.get("list") or []
                if holders:
                    return holders[0].get("address")
            except json.JSONDecodeError:
                pass
        err = (p.stderr or "")[:400]
        if "429" in err or "RATE_LIMIT" in err:
            m = re.search(r"~(\d+)s remaining", err)
            nap = int(m.group(1)) + 5 if m else 60
            print(f"  rate-limited, sleeping {nap}s", file=sys.stderr)
            _backoff(nap)
            continue
    return None


def cli_token_info(token_address, tries=3):
    """Get token metadata (creation_timestamp, launchpad, etc)."""
    import re
    for attempt in range(tries):
        _throttle()
        try:
            p = subprocess.run(
                ["gmgn-cli", "token", "info", "--chain", CHAIN,
                 "--address", token_address, "--raw"],
                capture_output=True, text=True, timeout=30,
            )
        except subprocess.TimeoutExpired:
            continue
        if p.returncode == 0 and p.stdout.strip():
            try:
                return json.loads(p.stdout)
            except json.JSONDecodeError:
                pass
        err = (p.stderr or "")[:400]
        if "429" in err or "RATE_LIMIT" in err:
            m = re.search(r"~(\d+)s remaining", err)
            nap = int(m.group(1)) + 5 if m else 60
            print(f"  rate-limited, sleeping {nap}s", file=sys.stderr)
            _backoff(nap)
            continue
    return None


def load_leader_buys(name):
    path = os.path.join(SNAP, f"{name}_buys_all.json")
    if not os.path.exists(path):
        return []
    data = json.load(open(path))
    if isinstance(data, dict):
        return data.get("activities", [])
    return data


def extract_conviction_tokens(buys, min_quote_eth):
    """Group by token, return tokens where max single buy >= threshold."""
    token_map = defaultdict(lambda: {"buys": [], "max_quote": 0, "total_quote": 0, "symbol": ""})
    for b in buys:
        addr = b["token"]["address"]
        quote = float(b.get("quote_amount") or 0)
        token_map[addr]["buys"].append(b)
        token_map[addr]["max_quote"] = max(token_map[addr]["max_quote"], quote)
        token_map[addr]["total_quote"] += quote
        token_map[addr]["symbol"] = b["token"]["symbol"]

    conviction = {}
    for addr, info in token_map.items():
        if info["max_quote"] >= min_quote_eth:
            conviction[addr] = info
    return conviction


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--min-conviction", type=float, default=0.04,
                        help="Min single-buy ETH to count as conviction (default 0.04)")
    parser.add_argument("--workers", type=int, default=2,
                        help="Concurrent API workers (keep low to avoid rate limits)")
    parser.add_argument("--leaders", nargs="+", default=["neo", "yoda"],
                        help="Leaders to analyze")
    args = parser.parse_args()

    # 1. Load buys and extract conviction tokens per leader
    leader_conviction = {}
    all_conviction_addrs = set()

    for name in args.leaders:
        buys = load_leader_buys(name)
        if not buys:
            print(f"  [{name}] no data found, skipping", file=sys.stderr)
            continue
        conv = extract_conviction_tokens(buys, args.min_conviction)
        leader_conviction[name] = conv
        all_conviction_addrs.update(conv.keys())
        print(f"  [{name}] {len(buys)} buys -> {len(conv)} conviction tokens (>= {args.min_conviction} ETH)")

    print(f"\n  Total unique conviction tokens to resolve: {len(all_conviction_addrs)}")
    print()

    # 2. Resolve deployer for each conviction token
    deployer_map = {}  # token_addr -> deployer_addr
    token_meta = {}    # token_addr -> {symbol, launchpad, creation_ts, ...}

    def resolve_one(token_addr):
        deployer = cli_token_dev(token_addr)
        info = cli_token_info(token_addr)
        return token_addr, deployer, info

    resolved = 0
    with ThreadPoolExecutor(max_workers=args.workers) as pool:
        futures = {pool.submit(resolve_one, addr): addr for addr in all_conviction_addrs}
        for fut in as_completed(futures):
            token_addr, deployer, info = fut.result()
            resolved += 1
            sym = "?"
            for name, conv in leader_conviction.items():
                if token_addr in conv:
                    sym = conv[token_addr]["symbol"]
                    break

            deployer_map[token_addr] = deployer
            if info:
                token_meta[token_addr] = {
                    "symbol": info.get("symbol", sym),
                    "launchpad": info.get("launchpad") or info.get("launchpad_platform") or "",
                    "creation_timestamp": info.get("creation_timestamp"),
                    "open_timestamp": info.get("open_timestamp"),
                    "og": info.get("og", False),
                }
            else:
                token_meta[token_addr] = {"symbol": sym}

            status = f"  [{resolved}/{len(all_conviction_addrs)}] {sym:12s} -> deployer={deployer or '?'}"
            if info:
                lp = info.get("launchpad") or "none"
                status += f"  launchpad={lp}"
            print(status)

    # 3. Cluster by deployer
    deployer_tokens = defaultdict(list)  # deployer -> list of {token_addr, symbol, leaders_who_bought}
    for token_addr, deployer in deployer_map.items():
        if not deployer:
            continue
        leaders_bought = []
        for name, conv in leader_conviction.items():
            if token_addr in conv:
                leaders_bought.append(name)
        meta = token_meta.get(token_addr, {})
        deployer_tokens[deployer].append({
            "token": token_addr,
            "symbol": meta.get("symbol", "?"),
            "launchpad": meta.get("launchpad", ""),
            "leaders": leaders_bought,
        })

    # 4. Report clusters (deployers with 2+ tokens bought by leaders)
    print("\n" + "=" * 70)
    print("DEPLOYER CLUSTERS (same deployer, multiple tokens bought by leaders)")
    print("=" * 70)

    clusters = {d: tokens for d, tokens in deployer_tokens.items() if len(tokens) >= 2}
    clusters_sorted = sorted(clusters.items(), key=lambda x: -len(x[1]))

    if not clusters_sorted:
        print("\n  No deployer appears more than once in conviction buys.")
        print("  This means leader 'taste' is not deployer-driven in this window.")
    else:
        for deployer, tokens in clusters_sorted:
            both = sum(1 for t in tokens if len(t["leaders"]) > 1)
            print(f"\n  Deployer: {deployer}")
            print(f"  Tokens deployed ({len(tokens)}), bought by both leaders: {both}")
            for t in tokens:
                print(f"    {t['symbol']:12s} {t['token'][:10]}...  leaders={t['leaders']}  lp={t['launchpad'] or 'none'}")

    # 5. Also report: which deployers do BOTH leaders buy from (even if 1 token each)?
    print("\n" + "=" * 70)
    print("DEPLOYERS BOUGHT BY MULTIPLE LEADERS (even single token)")
    print("=" * 70)

    deployer_leaders = defaultdict(set)
    for deployer, tokens in deployer_tokens.items():
        for t in tokens:
            for l in t["leaders"]:
                deployer_leaders[deployer].add(l)

    multi_leader_deployers = {d: leaders for d, leaders in deployer_leaders.items() if len(leaders) > 1}
    for deployer in sorted(multi_leader_deployers, key=lambda d: -len(deployer_tokens[d])):
        tokens = deployer_tokens[deployer]
        leaders = multi_leader_deployers[deployer]
        print(f"\n  {deployer}  (leaders: {sorted(leaders)})")
        for t in tokens:
            print(f"    {t['symbol']:12s} -> {t['leaders']}")

    # 6. Save results
    output = {
        "params": {"min_conviction_eth": args.min_conviction, "leaders": args.leaders},
        "deployer_map": deployer_map,
        "token_meta": token_meta,
        "clusters": {d: tokens for d, tokens in clusters_sorted},
        "multi_leader_deployers": {
            d: {"leaders": sorted(deployer_leaders[d]), "tokens": deployer_tokens[d]}
            for d in multi_leader_deployers
        },
        "stats": {
            "total_conviction_tokens": len(all_conviction_addrs),
            "resolved_deployers": sum(1 for v in deployer_map.values() if v),
            "unique_deployers": len(deployer_tokens),
            "cluster_deployers_2plus_tokens": len(clusters),
            "multi_leader_deployers": len(multi_leader_deployers),
        }
    }
    with open(OUTPUT, "w") as f:
        json.dump(output, f, indent=2)
    print(f"\n  Results saved to {OUTPUT}")
    print(f"\n  Stats: {json.dumps(output['stats'], indent=4)}")


if __name__ == "__main__":
    main()
