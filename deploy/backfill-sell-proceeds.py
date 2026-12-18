#!/usr/bin/env python3
"""Backfill historical sell proceeds from ACTUAL on-chain amounts (docs/BUGS.md #6).

`execute_sell` used to record the pre-send *mark estimate* as a sell's WETH
proceeds instead of what the swap actually delivered. At the widest exit-ladder
rung (`min_out = 0`) a sell into a drained/rugged pool succeeds while
transferring ~nothing, so the estimate booked phantom WETH that never arrived —
fabricating realized profit and hiding real losses.

This script recomputes each live position's realized proceeds from the WETH
`Transfer` logs its sell transactions actually emitted (pool -> swapper), and
corrects `orders.weth_amount` and `positions.weth_out` to match reality.

Ground truth is on-chain, so this is idempotent: re-running converges to the
same result. It is DRY-RUN by default and only writes with `--commit`.

Run on the box (needs the `db` compose service, `curl`, and network to the RPC):
    python3 deploy/backfill-sell-proceeds.py                 # dry run, prints diff
    python3 deploy/backfill-sell-proceeds.py --commit        # apply in one txn

Take a DB snapshot first (deploy/backup-db.sh) before --commit.
"""
import argparse
import json
import subprocess
import sys
from collections import defaultdict
from decimal import Decimal, getcontext

getcontext().prec = 60

RPC = "https://rpc.mainnet.chain.robinhood.com"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
# keccak256("Transfer(address,address,uint256)")
TRANSFER = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"
WEI = Decimal(10) ** 18


def psql(sql, tuples_only=True, stdin=None):
    cmd = ["docker", "compose", "exec", "-T", "db", "psql", "-U", "radar", "-d", "radar",
           "-v", "ON_ERROR_STOP=1"]
    if tuples_only:
        cmd += ["-t", "-A", "-F", "\t"]
    cmd += ["-c", sql] if stdin is None else ["-f", "-"]
    return subprocess.run(cmd, input=stdin if stdin is not None else None,
                          capture_output=True, text=True, check=True).stdout


def swapper_address():
    out = subprocess.run(
        ["docker", "compose", "exec", "-T", "core", "printenv", "SWAPPER_ADDRESS"],
        capture_output=True, text=True, check=True).stdout.strip()
    if not out:
        sys.exit("SWAPPER_ADDRESS not set in the core container")
    return out


def receipt(tx):
    p = subprocess.run(
        ["curl", "-s", "-X", "POST", RPC, "-H", "content-type: application/json", "-d",
         json.dumps({"jsonrpc": "2.0", "id": 1,
                     "method": "eth_getTransactionReceipt", "params": [tx]})],
        capture_output=True, text=True, check=True)
    try:
        return json.loads(p.stdout).get("result")
    except json.JSONDecodeError:
        return None


def weth_credited_wei(rc, swapper):
    """Total WETH (wei) credited to `swapper` by Transfer logs in this receipt.
    Returns None if the receipt is missing (unknown -> caller must skip, never
    treat as zero, or we'd fabricate a loss)."""
    if not rc:
        return None
    sw = swapper.lower().replace("0x", "")
    total = 0
    for lg in rc.get("logs", []):
        if (lg["address"].lower() == WETH
                and lg["topics"][0].lower() == TRANSFER
                and lg["topics"][2][-40:].lower() == sw):
            total += int(lg["data"], 16)
    return total


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--commit", action="store_true", help="apply changes (default: dry run)")
    args = ap.parse_args()

    swapper = swapper_address()
    rows = psql(
        "SELECT id, position_id, COALESCE(weth_amount,0), tx_hash "
        "FROM orders WHERE mode='live' AND side='sell' AND status='filled' "
        "AND tx_hash IS NOT NULL ORDER BY id;")
    orders = [r.split("\t") for r in rows.splitlines() if r.strip()]
    print(f"swapper={swapper}  live filled sells with tx_hash: {len(orders)}")

    updates = []          # (order_id, actual_weth_decimal)
    skipped = 0
    total_old = Decimal(0)
    total_new = Decimal(0)
    per_pos_delta = defaultdict(Decimal)
    for oid, pid, old_str, tx in orders:
        wei = weth_credited_wei(receipt(tx), swapper)
        if wei is None:
            skipped += 1
            print(f"  order {oid} (pos {pid}): receipt unavailable — SKIPPED")
            continue
        actual = Decimal(wei) / WEI
        old = Decimal(old_str)
        total_old += old
        total_new += actual
        per_pos_delta[pid] += (actual - old)
        if abs(actual - old) > Decimal("0.0000005"):
            updates.append((oid, actual))
            print(f"  order {oid} (pos {pid}): {old:.6f} -> {actual:.6f}  (Δ {actual-old:+.6f})")

    print("-" * 60)
    print(f"orders needing correction: {len(updates)} (skipped {skipped})")
    print(f"recorded sell proceeds total: {total_old:.5f} WETH")
    print(f"actual   sell proceeds total: {total_new:.5f} WETH")
    print(f"phantom removed:              {total_old - total_new:.5f} WETH")
    affected = [pid for pid, d in per_pos_delta.items() if abs(d) > Decimal("0.0000005")]
    print(f"positions whose weth_out changes: {len(affected)}")

    if not args.commit:
        print("\nDRY RUN — no changes written. Re-run with --commit to apply.")
        return
    if not updates:
        print("\nNothing to correct.")
        return

    # One transaction: correct each order to its on-chain actual, then recompute
    # every affected position's weth_out as the sum of its (now-correct) sells.
    stmts = ["BEGIN;"]
    for oid, actual in updates:
        stmts.append(f"UPDATE orders SET weth_amount = {actual:.18f} WHERE id = {oid};")
    ids = ",".join(str(p) for p in affected)
    stmts.append(
        "UPDATE positions p SET weth_out = COALESCE("
        "(SELECT SUM(weth_amount) FROM orders o "
        "WHERE o.position_id = p.id AND o.side='sell' AND o.status='filled'),0) "
        f"WHERE p.id IN ({ids});")
    stmts.append("COMMIT;")
    psql("", tuples_only=False, stdin="\n".join(stmts) + "\n")
    print(f"\nCOMMITTED: {len(updates)} orders corrected, {len(affected)} positions recomputed.")


if __name__ == "__main__":
    main()
