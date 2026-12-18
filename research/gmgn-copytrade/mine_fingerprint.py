#!/usr/bin/env python3
"""Mine the entry fingerprint from roster_buys_raw.json.

Reports, across the roster's ~2000 buys:
  - launchpad distribution (where do winners actually buy)
  - entry MC band distribution (log-scale buckets)
  - token age at entry distribution (how fresh do they buy)
  - cross-tab: launchpad x MC band, launchpad x age band
  - per-wallet consistency: does each wallet have a *personal* fingerprint,
    or is the roster-level pattern just an average of very different styles?
"""
import json
from collections import Counter, defaultdict

d = json.load(open("roster_buys_raw.json"))
n = len(d)

def mc_band(mc):
    if mc is None:
        return "unknown"
    if mc < 5_000:
        return "<5k"
    if mc < 20_000:
        return "5k-20k"
    if mc < 50_000:
        return "20k-50k"
    if mc < 100_000:
        return "50k-100k"
    if mc < 500_000:
        return "100k-500k"
    if mc < 2_000_000:
        return "500k-2M"
    return ">2M"

def age_band(age):
    if age is None:
        return "unknown"
    if age < 60:
        return "<1min"
    if age < 300:
        return "1-5min"
    if age < 900:
        return "5-15min"
    if age < 3600:
        return "15-60min"
    if age < 6 * 3600:
        return "1-6h"
    if age < 24 * 3600:
        return "6-24h"
    if age < 7 * 24 * 3600:
        return "1-7d"
    return ">7d"

MC_ORDER = ["<5k", "5k-20k", "20k-50k", "50k-100k", "100k-500k", "500k-2M", ">2M", "unknown"]
AGE_ORDER = ["<1min", "1-5min", "5-15min", "15-60min", "1-6h", "6-24h", "1-7d", ">7d", "unknown"]

for r in d:
    r["_mc_band"] = mc_band(r["entry_mc_usd"])
    r["_age_band"] = age_band(r["token_age_at_entry_s"])

print(f"=== ROSTER-LEVEL FINGERPRINT (n={n} buys, {len(set(r['wallet'] for r in d))} wallets) ===\n")

print("-- Launchpad distribution --")
lp_counts = Counter(r["launchpad"] or "unknown" for r in d)
for lp, c in lp_counts.most_common():
    print(f"  {lp:<12} {c:>5}  {100*c/n:5.1f}%")

print("\n-- Entry MC band distribution --")
mc_counts = Counter(r["_mc_band"] for r in d)
for b in MC_ORDER:
    c = mc_counts.get(b, 0)
    if c:
        print(f"  {b:<12} {c:>5}  {100*c/n:5.1f}%")

print("\n-- Token age at entry distribution --")
age_counts = Counter(r["_age_band"] for r in d)
for b in AGE_ORDER:
    c = age_counts.get(b, 0)
    if c:
        print(f"  {b:<12} {c:>5}  {100*c/n:5.1f}%")

print("\n-- Launchpad x MC band (row = launchpad, top 5 launchpads) --")
top_lps = [lp for lp, _ in lp_counts.most_common(6) if lp != "unknown"]
for lp in top_lps:
    sub = [r for r in d if r["launchpad"] == lp]
    counts = Counter(r["_mc_band"] for r in sub)
    row = "  ".join(f"{b}={counts.get(b,0)}" for b in MC_ORDER if counts.get(b, 0))
    print(f"  {lp:<10} (n={len(sub):>4}): {row}")

print("\n-- Launchpad x age band (row = launchpad) --")
for lp in top_lps:
    sub = [r for r in d if r["launchpad"] == lp]
    counts = Counter(r["_age_band"] for r in sub)
    row = "  ".join(f"{b}={counts.get(b,0)}" for b in AGE_ORDER if counts.get(b, 0))
    print(f"  {lp:<10} (n={len(sub):>4}): {row}")

print("\n=== PER-WALLET FINGERPRINT (is the pattern personal or roster-average?) ===\n")
by_wallet = defaultdict(list)
for r in d:
    by_wallet[r["wallet"]].append(r)

for w, rows in by_wallet.items():
    handle = rows[0]["handle"] or w[:10]
    lp_c = Counter(r["launchpad"] or "unknown" for r in rows)
    mc_c = Counter(r["_mc_band"] for r in rows)
    age_c = Counter(r["_age_band"] for r in rows)
    top_lp = lp_c.most_common(1)[0]
    top_mc = mc_c.most_common(1)[0]
    top_age = age_c.most_common(1)[0]
    print(f"{handle:<20} n={len(rows):>3}  top_lp={top_lp[0]}({top_lp[1]})  top_mc={top_mc[0]}({top_mc[1]})  top_age={top_age[0]}({top_age[1]})")
