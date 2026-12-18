#!/usr/bin/env python3
"""Quantify the leader entries the copytrade watcher never saw, and what they cost us.

Motivation (2026-07-27): NEO's PENGUZILLA buy was a `circus` launchpad
bonding-curve purchase — native ETH in, tokens out, no V2/V3/V4 `Swap` log — so
`copytrade::watcher::classify_leader_tx`'s `has_swap_evidence` guard dropped it
silently, while its post-graduation V3 sells were recorded normally. That raised
the question of whether we are systematically blind to the *best* entries. This
script answers it with data rather than assuming it.

Method, and why each choice matters:

- **Transaction-level matching.** Every buy GMGN reports for a leader is looked
  up against `leader_trades.tx_hash`. A buy we have no row for is a miss, with no
  inference involved. Matching on (leader, token) pairs instead would miss the
  worst case entirely: a token we recorded *nothing* for never appears in our own
  data, so it can only be found by enumerating the leader's activity from
  outside.
- **Window starts at `leaders.added_at`.** Not at our first recorded trade for
  that leader — that would define away the bug, since a leader we watched for 18h
  while recording nothing would score zero misses. (HunterOnlyETH really does
  have an 18h gap between the two.)
- **USD, not quote units.** These leaders trade against ETH, WETH, SPY and AAPL.
  Only `cost_usd` is comparable across them.
- **Closed round trips only for PnL.** Open positions have unrealised PnL this
  script cannot mark, so they are listed but excluded from totals.

Usage:  python3 measure_missed_entries.py [--all-leaders] [--json out.json]
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
from collections import defaultdict
from dataclasses import dataclass, field
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SSM_PSQL = REPO / "deploy" / "ssm-psql.sh"
CHAIN = "robinhood"
PAGE_LIMIT = 50
MAX_PAGES = 60

PSQL_HEAD = "\\pset format unaligned\n\\pset fieldsep '|'\n\\pset tuples_only on\n"

WINDOW_SQL = PSQL_HEAD + """
SELECT lower(l.address), l.handle, l.enabled,
       extract(epoch FROM l.added_at)::bigint,
       CASE WHEN l.enabled THEN extract(epoch FROM now())::bigint
            ELSE extract(epoch FROM coalesce(
                 (SELECT max(created_at) FROM leader_trades t
                   WHERE lower(t.leader)=lower(l.address)), l.added_at))::bigint
       END
FROM leaders l;
"""

TXHASH_SQL = PSQL_HEAD + """
SELECT lower(leader), lower(tx_hash), side
FROM leader_trades WHERE tx_hash IS NOT NULL;
"""


def psql(sql: str) -> list[list[str]]:
    out = subprocess.run(
        ["bash", str(SSM_PSQL)], input=sql, capture_output=True, text=True, check=True
    ).stdout
    rows = []
    for line in out.splitlines():
        line = line.strip()
        if not line or "|" not in line:
            continue
        if line.startswith(("Output format", "Field separator", "Tuples only")):
            continue
        rows.append(line.split("|"))
    return rows


def gmgn_page(wallet: str, cursor: str | None) -> tuple[list[dict], str]:
    cmd = ["gmgn-cli", "portfolio", "activity", "--chain", CHAIN,
           "--wallet", wallet, "--limit", str(PAGE_LIMIT), "--raw"]
    if cursor:
        cmd += ["--cursor", cursor]
    for attempt in range(3):
        proc = subprocess.run(cmd, capture_output=True, text=True)
        try:
            d = json.loads(proc.stdout)
            return d.get("activities", []) or [], d.get("next") or ""
        except Exception:
            if attempt == 2:
                print(f"  ! gmgn page failed for {wallet[:10]}: "
                      f"{(proc.stdout or proc.stderr)[:120]}", file=sys.stderr)
                return [], ""
            time.sleep(1.5)
    return [], ""


def fetch_activity(wallet: str, since: int) -> list[dict]:
    """All activity for `wallet` back to `since` (unix secs)."""
    acts, cursor = [], None
    for _ in range(MAX_PAGES):
        page, cursor = gmgn_page(wallet, cursor)
        if not page:
            break
        acts.extend(page)
        if min(a["timestamp"] for a in page) < since or not cursor:
            break
        time.sleep(0.15)
    return acts


@dataclass
class TokenRollup:
    token: str
    symbol: str = ""
    launchpad: str | None = None
    buys_usd: float = 0.0
    sells_usd: float = 0.0
    tokens_bought: float = 0.0
    tokens_sold: float = 0.0
    buy_txs: set[str] = field(default_factory=set)
    missed_buy_txs: set[str] = field(default_factory=set)
    quotes: set[str] = field(default_factory=set)
    first_buy_ts: int = 0

    @property
    def entry_missed(self) -> bool:
        return bool(self.missed_buy_txs)

    @property
    def entry_fully_missed(self) -> bool:
        return bool(self.buy_txs) and self.missed_buy_txs == self.buy_txs

    @property
    def closed(self) -> bool:
        return self.tokens_bought > 0 and self.tokens_sold >= 0.95 * self.tokens_bought

    @property
    def pnl_usd(self) -> float:
        return self.sells_usd - self.buys_usd


def summarise(label: str, group: list[TokenRollup]) -> dict:
    closed = [t for t in group if t.closed]
    spent = sum(t.buys_usd for t in closed)
    pnl = sum(t.pnl_usd for t in closed)
    wins = [t for t in closed if t.pnl_usd > 0]
    print(f"\n{label}")
    print(f"  tokens               {len(group)}  ({len(closed)} closed round trips)")
    stats = {"tokens": len(group), "closed": len(closed), "deployed_usd": spent,
             "pnl_usd": pnl, "wins": len(wins)}
    if not closed:
        return stats
    print(f"  capital deployed     ${spent:,.0f}")
    print(f"  realised PnL         ${pnl:+,.0f}")
    if spent:
        print(f"  return on capital    {100 * pnl / spent:+.1f}%")
    print(f"  win rate             {len(wins)}/{len(closed)} = {100*len(wins)/len(closed):.0f}%")
    best = max(closed, key=lambda t: t.pnl_usd)
    worst = min(closed, key=lambda t: t.pnl_usd)
    print(f"  best                 {best.symbol[:12]:<12} {(best.launchpad or 'amm'):<9} ${best.pnl_usd:+,.0f}")
    print(f"  worst                {worst.symbol[:12]:<12} {(worst.launchpad or 'amm'):<9} ${worst.pnl_usd:+,.0f}")
    return stats


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--all-leaders", action="store_true")
    ap.add_argument("--json", help="also write the rollup to this path")
    args = ap.parse_args()

    print("loading windows + recorded tx hashes from prod...", file=sys.stderr)
    leaders = []
    for addr, handle, enabled, lo, hi in psql(WINDOW_SQL):
        if enabled != "t" and not args.all_leaders:
            continue
        leaders.append((addr, handle, int(lo), int(hi)))

    our_buy_txs: dict[str, set[str]] = defaultdict(set)
    our_any_txs: dict[str, set[str]] = defaultdict(set)
    for leader, tx, side in psql(TXHASH_SQL):
        our_any_txs[leader].add(tx)
        if side == "buy":
            our_buy_txs[leader].add(tx)

    per_leader: dict[str, list[TokenRollup]] = {}
    for addr, handle, lo, hi in leaders:
        print(f"  {handle}: pulling activity since {time.strftime('%m-%d %H:%M', time.gmtime(lo))}...",
              file=sys.stderr)
        acts = fetch_activity(addr, lo)
        rollups: dict[str, TokenRollup] = {}
        for a in acts:
            tok = a["token"]["address"].lower()
            r = rollups.setdefault(tok, TokenRollup(tok))
            r.symbol = r.symbol or a["token"].get("symbol") or tok[:10]
            r.launchpad = r.launchpad or a.get("launchpad")
            r.quotes.add(a["quote_token"]["symbol"])
            usd = float(a.get("cost_usd") or 0)
            amt = float(a.get("token_amount") or 0)
            tx = (a.get("tx_hash") or "").lower()
            if a["event_type"] == "buy":
                r.buys_usd += usd
                r.tokens_bought += amt
                r.first_buy_ts = min(r.first_buy_ts or a["timestamp"], a["timestamp"])
                if lo <= a["timestamp"] <= hi:
                    r.buy_txs.add(tx)
                    if tx not in our_any_txs[addr]:
                        r.missed_buy_txs.add(tx)
            elif a["event_type"] == "sell":
                r.sells_usd += usd
                r.tokens_sold += amt
        # Only tokens the leader actually opened inside our watch window are in
        # scope; anything they were already holding is not something we could
        # have copied.
        per_leader[handle] = [r for r in rollups.values() if r.buy_txs]
        print(f"    {len(acts)} activities, {len(per_leader[handle])} tokens opened in-window, "
              f"{sum(len(r.missed_buy_txs) for r in per_leader[handle])} buy txs missed",
              file=sys.stderr)

    allt = [r for rs in per_leader.values() for r in rs]
    missed = [r for r in allt if r.entry_missed]
    caught = [r for r in allt if not r.entry_missed]

    scope = "all leaders" if args.all_leaders else "enabled leaders only"
    print("\n" + "=" * 74)
    print(f"ENTRIES WE MISSED vs ENTRIES WE CAUGHT  ({scope})")
    print("=" * 74)
    m = summarise("MISSED — leader bought in-window, no matching tx_hash in leader_trades", missed)
    c = summarise("CAUGHT — we have the buy tx", caught)

    total_buy_txs = sum(len(r.buy_txs) for r in allt)
    total_missed_txs = sum(len(r.missed_buy_txs) for r in allt)
    print(f"\n  buy transactions     {total_missed_txs} missed of {total_buy_txs} "
          f"({100*total_missed_txs/total_buy_txs:.0f}%)" if total_buy_txs else "")

    by_lp: dict[str, list[TokenRollup]] = defaultdict(list)
    for r in missed:
        by_lp[r.launchpad or "(plain amm)"].append(r)
    if by_lp:
        print("\n" + "-" * 74)
        print("MISSED ENTRIES BY LAUNCHPAD")
        print("-" * 74)
        print(f"{'launchpad':<18} {'tokens':>7} {'closed':>7} {'deployed':>12} {'realised':>12}")
        for lp, g in sorted(by_lp.items(), key=lambda kv: -len(kv[1])):
            cl = [t for t in g if t.closed]
            print(f"{lp:<18} {len(g):>7} {len(cl):>7} "
                  f"${sum(t.buys_usd for t in cl):>11,.0f} ${sum(t.pnl_usd for t in cl):>11,.0f}")

    print("\n" + "-" * 74)
    print("EVERY MISSED ENTRY")
    print("-" * 74)
    print(f"{'leader':<15} {'token':<12} {'launchpad':<10} {'quote':<10} "
          f"{'in':>9} {'out':>9} {'pnl':>10}")
    for handle, rs in per_leader.items():
        for r in sorted((x for x in rs if x.entry_missed), key=lambda x: -x.pnl_usd):
            flag = "" if r.closed else "  (open)"
            full = "" if r.entry_fully_missed else "  (partial)"
            print(f"{handle:<15} {r.symbol[:10]:<12} {(r.launchpad or '-'):<10} "
                  f"{'/'.join(sorted(r.quotes))[:9]:<10} "
                  f"${r.buys_usd:>8,.0f} ${r.sells_usd:>8,.0f} ${r.pnl_usd:>+9,.0f}{flag}{full}")

    if args.json:
        Path(args.json).write_text(json.dumps({
            "missed": m, "caught": c,
            "missed_buy_txs": total_missed_txs, "total_buy_txs": total_buy_txs,
            "detail": [{"leader": h, "token": r.token, "symbol": r.symbol,
                        "launchpad": r.launchpad, "missed": r.entry_missed,
                        "closed": r.closed, "buys_usd": r.buys_usd,
                        "sells_usd": r.sells_usd, "pnl_usd": r.pnl_usd}
                       for h, rs in per_leader.items() for r in rs],
        }, indent=2))
        print(f"\nwrote {args.json}")


if __name__ == "__main__":
    main()
