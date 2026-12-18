#!/usr/bin/env python3
"""Pull paginated buy history for the deduped roster (roster_final.json) and
enrich each buy with entry-time features for fingerprint mining.

Usage: python3 pull_roster_history.py [--top N] [--max-pages P] [--page-size S]

Entry features captured per buy, all reconstructable from the trade log + one
extra call per unique token (no lookahead — everything is knowable at or
before the buy):
  - launchpad, wallet, token, timestamp, WETH size, cost_usd, price_usd
  - entry_mc_usd = price_usd * total_supply
  - token_age_at_entry_s = buy_ts - token.creation_timestamp (needs `token info`)

Output: roster_buys_raw.json (flat list of enriched buy records) +
        roster_buys_summary.txt (per-wallet counts, for sanity checking coverage)
"""
import argparse
import json
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor


def run_cli(args_list, timeout=20):
    for attempt in range(3):
        try:
            out = subprocess.run(["gmgn-cli"] + args_list, capture_output=True, text=True, timeout=timeout).stdout
            return json.loads(out)
        except Exception:
            time.sleep(1 + attempt)
    return None


def paginate_wallet_buys(addr, max_pages=5, page_size=20):
    all_acts = []
    cursor = None
    for _ in range(max_pages):
        cli_args = ["portfolio", "activity", "--chain", "robinhood", "--wallet", addr,
                    "--type", "buy", "--limit", str(page_size), "--raw"]
        if cursor:
            cli_args += ["--cursor", cursor]
        d = run_cli(cli_args)
        if not d:
            break
        acts = d.get("activities", [])
        if not acts:
            break
        all_acts.extend(acts)
        cursor = d.get("next")
        if not cursor:
            break
    return addr, all_acts


def fetch_token_creation_ts(token_addr, tries=3):
    for attempt in range(tries):
        try:
            out = subprocess.run(
                ["gmgn-cli", "token", "info", "--chain", "robinhood", "--address", token_addr, "--raw"],
                capture_output=True, text=True, timeout=15,
            ).stdout
            d = json.loads(out)
            t = d.get("data", d)
            return token_addr, t.get("creation_timestamp")
        except Exception:
            time.sleep(1 + attempt)
    return token_addr, None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--roster", default="roster_final.json")
    ap.add_argument("--top", type=int, default=20)
    ap.add_argument("--max-pages", type=int, default=5)
    ap.add_argument("--page-size", type=int, default=20)
    ap.add_argument("--workers", type=int, default=4)
    args = ap.parse_args()

    roster = json.load(open(args.roster))
    roster.sort(key=lambda r: r["r7"])
    targets = roster[:args.top]
    addrs = [r["addr"] for r in targets]
    handle_by_addr = {r["addr"]: r.get("handle", "") for r in targets}
    print(f"pulling up to {args.max_pages} pages x {args.page_size} buys for {len(addrs)} wallets...", file=sys.stderr)

    all_buys = []
    with ThreadPoolExecutor(max_workers=args.workers) as ex:
        futures = {ex.submit(paginate_wallet_buys, a, args.max_pages, args.page_size): a for a in addrs}
        for fut in futures:
            addr, acts = fut.result()
            for a in acts:
                a["_wallet"] = addr
                a["_handle"] = handle_by_addr.get(addr, "")
            all_buys.extend(acts)
            print(f"  {addr} ({handle_by_addr.get(addr,'')!r}): {len(acts)} buys", file=sys.stderr)

    print(f"\ntotal buys pulled: {len(all_buys)}", file=sys.stderr)

    unique_tokens = {(a.get("token") or {}).get("address") for a in all_buys}
    unique_tokens.discard(None)
    unique_tokens.discard("")
    print(f"unique tokens: {len(unique_tokens)} -- fetching creation_timestamp for each...", file=sys.stderr)

    creation_ts = {}
    with ThreadPoolExecutor(max_workers=args.workers) as ex:
        for tok, ts in ex.map(fetch_token_creation_ts, unique_tokens):
            creation_ts[tok] = ts

    n_missing = sum(1 for v in creation_ts.values() if v is None)
    print(f"creation_timestamp resolved for {len(creation_ts)-n_missing}/{len(creation_ts)} tokens", file=sys.stderr)

    enriched = []
    for a in all_buys:
        tok = a.get("token") or {}
        tok_addr = tok.get("address")
        try:
            supply = float(tok.get("total_supply") or 0)
            price = float(a.get("price_usd") or 0)
            entry_mc = price * supply if supply and price else None
        except Exception:
            entry_mc = None
        creation = creation_ts.get(tok_addr)
        age = (a.get("timestamp", 0) - creation) if creation else None
        enriched.append(dict(
            wallet=a["_wallet"], handle=a["_handle"],
            token=tok_addr, symbol=tok.get("symbol"),
            timestamp=a.get("timestamp"),
            launchpad=a.get("launchpad"),
            quote_amount_weth=a.get("quote_amount"),
            cost_usd=a.get("cost_usd"),
            price_usd=a.get("price_usd"),
            entry_mc_usd=entry_mc,
            token_age_at_entry_s=age,
        ))

    json.dump(enriched, open("roster_buys_raw.json", "w"), indent=2)

    with open("roster_buys_summary.txt", "w") as f:
        from collections import Counter
        wallet_counts = Counter(a["wallet"] for a in enriched)
        f.write(f"total buys: {len(enriched)}\nunique tokens: {len(unique_tokens)}\n\n")
        for addr, n in wallet_counts.most_common():
            f.write(f"{addr}  {handle_by_addr.get(addr,''):<20} {n} buys\n")

    print(f"\nwrote roster_buys_raw.json ({len(enriched)} records) and roster_buys_summary.txt", file=sys.stderr)


if __name__ == "__main__":
    main()
