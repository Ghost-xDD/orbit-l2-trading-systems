#!/usr/bin/env python3
"""What is each copy gate costing us, measured against the leader's realised PnL?

Follow-on from measure_missed_entries.py. That script established that detection
is *not* the problem: we record 95% of leader buys, and the few we miss lost
money in aggregate. The winners were all seen — and then declined by a gate.

This script attributes outcomes to the gate that blocked them. For every leader
buy we recorded, it takes the `gate_reason` we stamped on it and pairs it with
what that token actually went on to do, using GMGN for ground truth.

Reading the output honestly:

- The PnL columns are the **leader's**, not ours. They measure the quality of the
  flow a gate is rejecting, not dollars we would have banked — our fill would be
  sized at `leaders.size_weth`, far smaller. Treat ROI, not the dollar column, as
  the transferable signal.
- A gate firing on a losing token is the gate doing its job. What matters is a
  gate that is *consistently* rejecting profitable flow.
- Tokens still open are excluded from PnL, so a gate protecting us from a
  currently-underwater bag will look better here than it deserves.

Usage: python3 gate_opportunity_cost.py [--json measured.json]
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SSM_PSQL = REPO / "deploy" / "ssm-psql.sh"

GATES_SQL = """\\pset format unaligned
\\pset fieldsep '|'
\\pset tuples_only on
SELECT lower(t.token), coalesce(t.gate_reason,'(none - copied)'), count(*)
FROM leader_trades t
JOIN leaders l ON lower(l.address)=lower(t.leader)
WHERE t.side='buy' AND l.enabled
GROUP BY 1,2;
"""


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--json", default="/tmp/missed2.json",
                    help="output of measure_missed_entries.py --json")
    args = ap.parse_args()

    measured = json.loads(Path(args.json).read_text())
    by_token = {d["token"].lower(): d for d in measured["detail"]}

    out = subprocess.run(["bash", str(SSM_PSQL)], input=GATES_SQL,
                         capture_output=True, text=True, check=True).stdout
    rows = [l.split("|") for l in out.splitlines() if l.startswith("0x") and "|" in l]
    if not rows:
        sys.exit(f"no gate rows parsed; psql said: {out[:300]}")

    # A token can carry several gate reasons across its buys (e.g. first buy
    # copied, later ones reentry_blocked). Attribute the token to the gate that
    # blocked the most of its buys, and keep the full breakdown for context.
    per_token: dict[str, dict[str, int]] = defaultdict(dict)
    for token, reason, n in rows:
        per_token[token][reason] = int(n)

    agg: dict[str, dict] = defaultdict(
        lambda: {"tokens": 0, "buys": 0, "closed": 0, "deployed": 0.0, "pnl": 0.0, "wins": 0})
    for token, reasons in per_token.items():
        d = by_token.get(token)
        dominant = max(reasons.items(), key=lambda kv: kv[1])[0]
        a = agg[dominant]
        a["tokens"] += 1
        a["buys"] += sum(reasons.values())
        if d and d["closed"]:
            a["closed"] += 1
            a["deployed"] += d["buys_usd"]
            a["pnl"] += d["pnl_usd"]
            a["wins"] += 1 if d["pnl_usd"] > 0 else 0

    print("=" * 86)
    print("WHAT EACH GATE BLOCKED  (leader's realised PnL on closed round trips)")
    print("=" * 86)
    print(f"{'gate_reason':<30} {'tokens':>6} {'buys':>5} {'closed':>6} "
          f"{'deployed':>11} {'pnl':>11} {'roi':>8} {'win':>7}")
    for reason, a in sorted(agg.items(), key=lambda kv: -kv[1]["pnl"]):
        roi = f"{100*a['pnl']/a['deployed']:+.0f}%" if a["deployed"] else "-"
        win = f"{a['wins']}/{a['closed']}" if a["closed"] else "-"
        print(f"{reason:<30} {a['tokens']:>6} {a['buys']:>5} {a['closed']:>6} "
              f"${a['deployed']:>10,.0f} ${a['pnl']:>+10,.0f} {roi:>8} {win:>7}")

    print("\n" + "-" * 86)
    print("BIGGEST INDIVIDUAL OPPORTUNITIES BLOCKED")
    print("-" * 86)
    print(f"{'token':<12} {'launchpad':<10} {'gate(s) on its buys':<44} {'pnl':>10}")
    blocked = []
    for token, reasons in per_token.items():
        d = by_token.get(token)
        if not d or not d["closed"]:
            continue
        if set(reasons) == {"(none - copied)"}:
            continue
        blocked.append((d, reasons))
    for d, reasons in sorted(blocked, key=lambda x: -x[0]["pnl_usd"])[:12]:
        desc = ", ".join(f"{k}x{v}" for k, v in sorted(reasons.items(), key=lambda kv: -kv[1]))
        print(f"{d['symbol'][:10]:<12} {(d['launchpad'] or '-'):<10} {desc[:43]:<44} "
              f"${d['pnl_usd']:>+9,.0f}")


if __name__ == "__main__":
    main()
