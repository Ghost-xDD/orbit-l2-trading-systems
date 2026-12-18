#!/usr/bin/env python3
"""Verify a sample of 'missed' buys and diagnose *why* the watcher dropped them.

Companion to measure_missed_entries.py. That script says which buy transactions
have no `leader_trades` row; this one confirms that independently and then dumps
each receipt's log shape so the drop reason is visible rather than guessed:

  no swap log at all      -> launchpad bonding curve; classify_leader_tx's
                             `has_swap_evidence` guard rejects it
  swap log present        -> we should have caught it; look at WS delivery,
                             min_buy_weth, or a classifier bug instead
  non-WETH quote          -> pipeline assumes a WETH/native quote

Usage: python3 verify_missed.py TOKEN_ADDR [TOKEN_ADDR ...] --leader 0x...
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SSM_PSQL = REPO / "deploy" / "ssm-psql.sh"

SWAP_TOPICS = {
    "0xd78ad95fa46c994b6551d0da85fc275fe613ce37657fb8d5e3d130840159d822": "V2 Swap",
    "0xc42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67": "V3 Swap",
    "0x40e9cecb9f5f1f1c5b9c97dec2917b7ee92e57ba5563708daca94dd84ad7112f": "V4 Swap",
}
TRANSFER = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"


def rpc_url() -> str:
    return subprocess.run(
        ["aws", "ssm", "get-parameter", "--region", "us-east-1", "--with-decryption",
         "--name", "/radar/prod/ALCHEMY_RPC", "--query", "Parameter.Value", "--output", "text"],
        capture_output=True, text=True, check=True,
    ).stdout.strip()


def rpc(url: str, method: str, params: list):
    req = urllib.request.Request(
        url, data=json.dumps({"jsonrpc": "2.0", "id": 1, "method": method,
                              "params": params}).encode(),
        headers={"content-type": "application/json"})
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.load(r).get("result")


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("tokens", nargs="+")
    ap.add_argument("--leader", required=True)
    args = ap.parse_args()
    url = rpc_url()

    for token in args.tokens:
        acts = json.loads(subprocess.run(
            ["gmgn-cli", "portfolio", "activity", "--chain", "robinhood",
             "--wallet", args.leader, "--token", token, "--limit", "50", "--raw"],
            capture_output=True, text=True).stdout).get("activities", [])
        buys = [a for a in acts if a["event_type"] == "buy"]
        if not buys:
            print(f"{token}: no buys from gmgn\n")
            continue
        sym = buys[0]["token"].get("symbol", "?")
        print("=" * 74)
        print(f"{sym}  {token}   launchpad={buys[0].get('launchpad')!r}  {len(buys)} buy txs")
        print("=" * 74)

        hashes = sorted({b["tx_hash"].lower() for b in buys})
        inlist = ",".join(f"'{h}'" for h in hashes)
        rows = subprocess.run(
            ["bash", str(SSM_PSQL)],
            input="\\pset format unaligned\n\\pset fieldsep '|'\n\\pset tuples_only on\n"
                  f"SELECT lower(tx_hash), side, gate_reason FROM leader_trades "
                  f"WHERE lower(tx_hash) IN ({inlist});",
            capture_output=True, text=True).stdout
        recorded = {}
        for line in rows.splitlines():
            if "|" in line and line.startswith("0x"):
                p = line.strip().split("|")
                recorded[p[0]] = (p[1], p[2])

        for b in sorted(buys, key=lambda x: x["timestamp"]):
            h = b["tx_hash"].lower()
            rec = rpc(url, "eth_getTransactionReceipt", [h])
            venues, transfers, weth_seen = [], 0, False
            for lg in (rec or {}).get("logs", []):
                t0 = (lg["topics"][0].lower() if lg["topics"] else "")
                if t0 in SWAP_TOPICS:
                    venues.append(SWAP_TOPICS[t0])
                if t0 == TRANSFER:
                    transfers += 1
                    if lg["address"].lower() == WETH:
                        weth_seen = True
            db = recorded.get(h)
            status = f"IN DB ({db[0]}, gate={db[1] or '-'})" if db else "NOT IN DB"
            print(f"  {h[:18]}  ${float(b['cost_usd'] or 0):>9,.0f}  "
                  f"quote={b['quote_token']['symbol']:<7} "
                  f"logs={len(rec.get('logs', [])) if rec else 0:>2} "
                  f"swaps={','.join(sorted(set(venues))) or 'NONE':<12} "
                  f"weth={'y' if weth_seen else 'n'}  {status}")
        print()


if __name__ == "__main__":
    main()
