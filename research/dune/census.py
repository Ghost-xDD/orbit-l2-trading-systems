#!/usr/bin/env python3
"""Census every EOA that called the e492 router over a trailing window.

Source: Swap logs on 0xe492…ce2B. topic1 = token_in, topic2 = tx.from.
No per-tx RPC. Does not print RPC URLs.

    python3 census.py --days 30
    python3 census.py --days 30   # resumes out/census_checkpoint.json
"""
from __future__ import annotations

import argparse
import json
import time

from common import (
    BLOCKS_PER_DAY,
    E492_ROUTER,
    OUT,
    SEED,
    SWAP_TOPIC0,
    ZERO,
    ensure_out,
    funding_bucket,
    log,
    rpc,
    rpc_host_label,
    load_rpc_url,
    topic_addr,
)


def empty_row() -> dict:
    return {
        "n": 0,
        "days": {},
        "native": 0,
        "weth": 0,
        "usdg": 0,
        "other": 0,
        "first_block": None,
        "last_block": None,
    }


def apply_log(callers: dict, lg: dict) -> None:
    topics = lg.get("topics") or []
    if len(topics) < 3:
        return
    trader = topic_addr(topics[2])
    if trader == ZERO:
        return
    token_in = topic_addr(topics[1])
    block = int(lg.get("blockNumber"), 16)
    day = str(block // BLOCKS_PER_DAY)
    row = callers.get(trader)
    if row is None:
        row = empty_row()
        callers[trader] = row
    row["n"] += 1
    row["days"][day] = row["days"].get(day, 0) + 1
    row[funding_bucket(token_in)] += 1
    if row["first_block"] is None or block < row["first_block"]:
        row["first_block"] = block
    if row["last_block"] is None or block > row["last_block"]:
        row["last_block"] = block


def save_checkpoint(path, state: dict) -> None:
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(state))
    tmp.replace(path)


def summarize(callers: dict, window_days: int, from_block: int, to_block: int) -> list[dict]:
    rows = []
    for addr, r in callers.items():
        n = r["n"]
        days = len(r["days"])
        rows.append(
            {
                "addr": addr,
                "n": n,
                "days_active": days,
                "swaps_per_day": round(n / max(1, days), 2),
                "native": r["native"],
                "weth": r["weth"],
                "usdg": r["usdg"],
                "other": r["other"],
                "native_share": round(r["native"] / n, 4) if n else 0,
                "weth_share": round(r["weth"] / n, 4) if n else 0,
                "usdg_share": round(r["usdg"] / n, 4) if n else 0,
                "other_share": round(r["other"] / n, 4) if n else 0,
                "first_block": r["first_block"],
                "last_block": r["last_block"],
                "is_seed": addr == SEED,
            }
        )
    rows.sort(key=lambda x: (-x["days_active"], -x["n"]))
    return rows


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--days", type=int, default=30)
    ap.add_argument("--chunk", type=int, default=16_000)
    ap.add_argument("--min-chunk", type=int, default=500)
    ap.add_argument("--resume", action="store_true", default=True)
    ap.add_argument("--no-resume", action="store_false", dest="resume")
    args = ap.parse_args()

    ensure_out()
    url = load_rpc_url()
    latest = int(rpc(url, "eth_blockNumber", []), 16)
    from_block = max(0, latest - args.days * BLOCKS_PER_DAY)
    ck_path = OUT / "census_checkpoint.json"
    dest = OUT / "callers.json"
    callers: dict = {}
    # Newest-first so a mid-run snapshot is "who is active now."
    cursor = latest
    swaps = 0
    pages = 0

    if args.resume and ck_path.is_file():
        ck = json.loads(ck_path.read_text())
        if ck.get("days") == args.days and ck.get("direction") == "desc":
            callers = ck.get("callers") or {}
            cursor = int(ck.get("cursor") if ck.get("cursor") is not None else latest)
            swaps = int(ck.get("swaps") or 0)
            from_block = int(ck.get("from_block") or from_block)
            log(f"resume descending at {cursor} ({len(callers)} callers, {swaps} swaps)")
        else:
            log("checkpoint window/direction mismatch; starting fresh")

    log(
        f"e492 census {args.days}d blocks {from_block}-{latest} newest-first "
        f"via {rpc_host_label(url)} chunk={args.chunk}"
    )
    chunk = args.chunk
    t0 = time.monotonic()
    last_save = t0
    total = latest - from_block + 1

    def persist(done_cursor: int) -> None:
        save_checkpoint(
            ck_path,
            {
                "days": args.days,
                "direction": "desc",
                "from_block": from_block,
                "latest": latest,
                "cursor": done_cursor,
                "swaps": swaps,
                "callers": callers,
            },
        )
        rows = summarize(callers, args.days, from_block, latest)
        dest.write_text(
            json.dumps(
                {
                    "seed": SEED,
                    "router": E492_ROUTER,
                    "days": args.days,
                    "partial": done_cursor >= from_block,
                    "from_block": from_block,
                    "to_block": latest,
                    "cursor": done_cursor,
                    "swaps": swaps,
                    "n_callers": len(rows),
                    "callers": rows,
                },
                indent=2,
            )
        )

    while cursor >= from_block:
        lo = max(from_block, cursor - chunk + 1)
        hi = cursor
        try:
            logs = rpc(
                url,
                "eth_getLogs",
                [
                    {
                        "address": E492_ROUTER,
                        "fromBlock": hex(lo),
                        "toBlock": hex(hi),
                        "topics": [SWAP_TOPIC0],
                    }
                ],
            )
        except Exception as e:
            if chunk > args.min_chunk:
                chunk = max(args.min_chunk, chunk // 2)
                log(f"  getLogs {lo}-{hi} failed ({type(e).__name__}); chunk={chunk}")
                continue
            raise
        for lg in logs or []:
            apply_log(callers, lg)
        swaps += len(logs or [])
        pages += 1
        scanned = latest - lo + 1
        if pages % 6 == 1 or lo == from_block:
            pct = 100.0 * scanned / total
            elapsed = time.monotonic() - t0
            log(
                f"  {pct:5.1f}% blocks {lo}-{hi} +{len(logs or [])} "
                f"swaps={swaps} callers={len(callers)} {elapsed:.0f}s"
            )
        cursor = lo - 1
        if time.monotonic() - last_save > 20:
            persist(cursor)
            last_save = time.monotonic()
        time.sleep(0.02)

    persist(from_block - 1)
    rows = summarize(callers, args.days, from_block, latest)

    seed_row = next((r for r in rows if r["is_seed"]), None)
    log(f"\n{swaps} swaps, {len(rows)} callers -> {dest}")
    if seed_row:
        log(
            f"seed {SEED[:10]}… n={seed_row['n']} days={seed_row['days_active']} "
            f"weth={seed_row['weth_share']:.0%} usdg={seed_row['usdg_share']:.0%} "
            f"native={seed_row['native_share']:.0%} other={seed_row['other_share']:.0%}"
        )
    log("top 15 by days-active:")
    for r in rows[:15]:
        mark = " SEED" if r["is_seed"] else ""
        log(
            f"  {r['days_active']:2d}d {r['n']:5d}tx  "
            f"weth {r['weth_share']:.0%} usdg {r['usdg_share']:.0%} "
            f"nat {r['native_share']:.0%} oth {r['other_share']:.0%}  "
            f"{r['addr']}{mark}"
        )


if __name__ == "__main__":
    main()
