#!/usr/bin/env python3
"""Compare our own historical entry MC / timing against the roster's
early-sniper fingerprint (see mine_fingerprint.py's early-cluster findings).

WETH has no native USD price feed on GMGN (it's the quote currency, price=0
in `token info`), so we can't convert our WETH-denominated MC to USD via an
oracle call. Instead we derive an implied WETH/USD rate from the roster's own
buy records (cost_usd / quote_amount_weth, ~2000 samples, tight distribution
around $1878 +-3% p10-p90) and use that single constant to translate the
fingerprint's USD MC bands into WETH terms, so everything is compared in one
unit (WETH) computed from data we actually have.
"""
import csv
import json
import statistics

WETH_USD = 1878.08  # median implied rate from roster_buys_raw.json, see README

# Durable copies live alongside this script; /tmp originals may be gone by the
# time this is re-run. Point at whichever exists.
import os
_POS = "/tmp/our_positions_full.csv" if os.path.exists("/tmp/our_positions_full.csv") else "our_positions_snapshot_2026-07-15.csv"
_SUP = "/tmp/our_token_supplies.json" if os.path.exists("/tmp/our_token_supplies.json") else "our_token_supplies_2026-07-15.json"

rows = [r for r in csv.reader(open(_POS)) if r][1:]
supplies = json.load(open(_SUP))

records = []
for r in rows:
    token, entry_price_weth, size_weth_in, weth_out, close_reason, opened_ts, launch_ts = r
    entry_price_weth = float(entry_price_weth)
    opened_ts = int(opened_ts)
    launch_ts = int(launch_ts)
    supply_info = supplies.get(token, {})
    supply = supply_info.get("total_supply")
    try:
        supply = float(supply) if supply else None
    except Exception:
        supply = None
    mc_weth = entry_price_weth * supply if supply else None
    age_s = opened_ts - launch_ts  # our own detection time, not GMGN's creation_timestamp
    records.append(dict(
        token=token, close_reason=close_reason, mc_weth=mc_weth,
        mc_usd_equiv=(mc_weth * WETH_USD if mc_weth else None),
        age_at_entry_s=age_s,
    ))

n = len(records)
n_mc = sum(1 for r in records if r["mc_weth"] is not None)
print(f"n={n} positions, mc resolved for {n_mc}\n")


def mc_band_usd(mc_usd):
    if mc_usd is None:
        return "unknown"
    if mc_usd < 5_000:
        return "<5k"
    if mc_usd < 20_000:
        return "5k-20k"
    if mc_usd < 50_000:
        return "20k-50k"
    if mc_usd < 100_000:
        return "50k-100k"
    if mc_usd < 500_000:
        return "100k-500k"
    return ">500k"


MC_ORDER = ["<5k", "5k-20k", "20k-50k", "50k-100k", "100k-500k", ">500k", "unknown"]

from collections import Counter
print("-- our entry MC-band distribution (USD-equivalent via implied WETH/USD) --")
bands = Counter(mc_band_usd(r["mc_usd_equiv"]) for r in records)
for b in MC_ORDER:
    c = bands.get(b, 0)
    if c:
        print(f"  {b:<12} {c:>4}  {100*c/n:5.1f}%")

roster_pct_under_20k = 74.0  # from mine_fingerprint.py early-cluster output
ours_under_20k = sum(bands.get(b, 0) for b in ["<5k", "5k-20k"])
print(f"\nRoster early-sniper cluster: ~74% of buys under 20k MC")
print(f"Us: {100*ours_under_20k/n:.1f}% of entries under 20k MC-equivalent")

print("\n-- our entry timing (age = our detection time -> our own buy time) --")
ages = sorted(r["age_at_entry_s"] for r in records)
print(f"  median={statistics.median(ages)}s mean={statistics.mean(ages):.0f}s "
      f"p10={ages[len(ages)//10]}s p25={ages[len(ages)//4]}s "
      f"p75={ages[3*len(ages)//4]}s p90={ages[9*len(ages)//10]}s")
print(f"  roster early-sniper cluster: median=68s p25=23s p75=184s")

print("\n-- MC band x close_reason (does MC band predict outcome for us?) --")
outcomes = sorted(set(r["close_reason"] for r in records))
band_outcome = Counter((mc_band_usd(r["mc_usd_equiv"]), r["close_reason"]) for r in records)
for b in MC_ORDER:
    total_b = bands.get(b, 0)
    if not total_b:
        continue
    parts = []
    for o in outcomes:
        c = band_outcome.get((b, o), 0)
        if c:
            parts.append(f"{o}={c}")
    print(f"  {b:<12} (n={total_b:>4}): " + "  ".join(parts))

# net WETH by MC band, to see if there's a profit gradient
print("\n-- net WETH pnl by MC band --")
for r, row in zip(records, rows):
    r["net_weth"] = float(row[3]) - float(row[2])
band_pnl = {}
for r in records:
    b = mc_band_usd(r["mc_usd_equiv"])
    band_pnl.setdefault(b, []).append(r["net_weth"])
for b in MC_ORDER:
    if b in band_pnl:
        vals = band_pnl[b]
        print(f"  {b:<12} n={len(vals):>4}  sum={sum(vals):+.4f} WETH  mean={sum(vals)/len(vals):+.5f}  win_rate={100*sum(1 for v in vals if v>0)/len(vals):.1f}%")
