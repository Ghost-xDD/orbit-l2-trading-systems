#!/usr/bin/env python3
"""Mark vs launch at T+5/12/20 while hopper still holds.

Uses PoolManager.extsload slot0 (same slot as dafc/src/exec/v4.rs).
Instant is native/token: currency0 == 0 → invert sqrtPrice^2.

  python3 bid_proxy.py
  python3 bid_proxy.py --limit 8
  python3 bid_proxy.py --out out/bid_proxy.json
"""

from __future__ import annotations

import json
import subprocess
import threading
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

from measure_launches import (
    INSTANT_STRATEGY,
    OUT,
    POOL_MANAGER,
    TOKEN_LAUNCHED,
    log,
    rpc,
)

import shutil
CAST = shutil.which("cast") or "cast"
EXTSLOAD_SEL = "1e2eaeaf"
INITIALIZE = "0xdd466e674ea557f56295e2d0218a125ea4b4f0f6f3307b95f85e6110838d6438"
BLK_PER_S = 10
WINDOWS = (5, 12, 20)


def cls(r: dict) -> str:
    h = r.get("hold_s")
    m = r.get("multiple") or 0
    w = r.get("uniq_5m_after_dump")
    if h is None:
        return "NO_DUMP"
    if m >= 1.5 and h >= 30:
        return "WAIT_BID"
    if m >= 1.4 and h < 30:
        return "FAST_INTO_BID"
    if (w or 0) >= 50:
        return "DUMP_THEN_FLOW"
    return "SPRAY_DIE"


def topic_addr(topic: str) -> str:
    return ("0x" + topic[-40:]).lower()


def pool_slot(pool_id: str) -> str:
    out = subprocess.check_output(
        [CAST, "index", "bytes32", pool_id, "6"], text=True
    ).strip()
    if not out.startswith("0x"):
        raise RuntimeError(f"cast index failed: {out}")
    return out


def decode_sqrt(word: str) -> int:
    v = int(word, 16)
    return v & ((1 << 160) - 1)


def eth_per_token(sqrt_x96: int, native_is_c0: bool) -> float:
    if sqrt_x96 <= 0:
        return 0.0
    ratio = sqrt_x96 / (2**96)
    price = ratio * ratio
    if price <= 0 or price != price:
        return 0.0
    return (1.0 / price) if native_is_c0 else price


def receipt_pool(launch_tx: str) -> dict | None:
    rcpt = rpc("eth_getTransactionReceipt", [launch_tx])
    if not rcpt:
        return None
    pool_id = None
    native_is_c0 = None
    for lg in rcpt.get("logs") or []:
        topics = lg.get("topics") or []
        if not topics:
            continue
        t0 = topics[0].lower()
        if t0 == TOKEN_LAUNCHED and len(topics) >= 2:
            pool_id = topics[1]
        if t0 == INITIALIZE and len(topics) >= 4:
            c0 = topic_addr(topics[2])
            c1 = topic_addr(topics[3])
            native_is_c0 = c0 == "0x0000000000000000000000000000000000000000"
            if c1 == "0x0000000000000000000000000000000000000000":
                native_is_c0 = False
    if not pool_id:
        return None
    return {"pool_id": pool_id, "native_is_c0": bool(native_is_c0)}


def eth_call_slot0(slot: str, block: int) -> int | None:
    data = "0x" + EXTSLOAD_SEL + slot[2:].rjust(64, "0")
    try:
        raw = rpc(
            "eth_call",
            [{"to": POOL_MANAGER, "data": data}, hex(block)],
        )
    except Exception:
        return None
    if not raw or raw == "0x":
        return None
    return decode_sqrt(raw)


def med(xs: list[float]) -> float | None:
    xs = sorted(x for x in xs if x is not None)
    if not xs:
        return None
    return xs[len(xs) // 2]


def load_rows() -> list[dict]:
    rows = []
    for name in ("launches.json", "new_launches.json"):
        p = OUT / name
        if p.exists():
            rows.extend(json.loads(p.read_text()).get("launches") or [])
    return rows


def main() -> None:
    import argparse

    ap = argparse.ArgumentParser()
    ap.add_argument("--limit", type=int, default=0)
    ap.add_argument("--workers", type=int, default=12)
    ap.add_argument("--out", type=Path, default=OUT / "bid_proxy.json")
    args = ap.parse_args()

    rows = load_rows()
    if args.limit:
        # keep all wait-bid plus a slice of others so the smoke test is useful
        wb = [r for r in rows if cls(r) == "WAIT_BID"]
        rest = [r for r in rows if cls(r) != "WAIT_BID"]
        rows = wb[: max(3, args.limit // 2)] + rest[: args.limit]
    log(f"bid-proxy n={len(rows)}")

    slot_cache: dict[str, str] = {}
    slot_lock = threading.Lock()
    done = {"n": 0}
    done_lock = threading.Lock()

    def slot_for(pid: str) -> str:
        with slot_lock:
            if pid not in slot_cache:
                slot_cache[pid] = pool_slot(pid)
            return slot_cache[pid]

    def one(i: int, r: dict) -> dict | None:
        launch_tx = r.get("launch_tx")
        launch_block = r.get("block")
        dump_block = r.get("dump_block")
        if not launch_tx or not launch_block:
            return None
        try:
            meta = receipt_pool(launch_tx)
        except Exception as e:
            log(f"  [{i}] receipt fail {launch_tx[:12]} {e}")
            return None
        if not meta:
            log(f"  [{i}] no pool {r.get('label')} {r.get('name')}")
            return None
        pid = meta["pool_id"]
        slot = slot_for(pid)
        native_is_c0 = meta["native_is_c0"]

        mark_launch = eth_call_slot0(slot, launch_block)
        marks = {"launch": eth_per_token(mark_launch, native_is_c0) if mark_launch else None}
        still = {}
        for n in WINDOWS:
            target = launch_block + n * BLK_PER_S
            in_before_dump = dump_block is None or target < dump_block
            still[str(n)] = bool(in_before_dump)
            if not in_before_dump:
                marks[f"t{n}"] = None
                continue
            sqrt = eth_call_slot0(slot, target)
            marks[f"t{n}"] = eth_per_token(sqrt, native_is_c0) if sqrt else None

        ratios = {}
        base = marks.get("launch") or 0
        for n in WINDOWS:
            m = marks.get(f"t{n}")
            ratios[f"t{n}"] = round(m / base, 4) if m and base else None

        with done_lock:
            done["n"] += 1
            n_done = done["n"]
        if n_done % 20 == 0 or n_done == len(rows):
            log(
                f"[{n_done}/{len(rows)}] {r.get('label')} {cls(r)} hold={r.get('hold_s')} "
                f"r12={ratios.get('t12')} {(r.get('name') or '')[:24]}"
            )
        return {
            "label": r.get("label"),
            "name": r.get("name"),
            "token": r.get("token"),
            "mode": cls(r),
            "hold_s": r.get("hold_s"),
            "multiple": r.get("multiple"),
            "uniq_5m": r.get("uniq_5m_after_dump"),
            "pool_id": pid,
            "native_is_c0": native_is_c0,
            "mark": marks,
            "ratio": ratios,
            "still_in": still,
        }

    out_rows = []
    with ThreadPoolExecutor(max_workers=args.workers) as ex:
        futs = [ex.submit(one, i, r) for i, r in enumerate(rows, 1)]
        for fut in as_completed(futs):
            row = fut.result()
            if row:
                out_rows.append(row)

    summary = summarize(out_rows)
    payload = {"n": len(out_rows), "summary": summary, "launches": out_rows}
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(payload, indent=2))
    log(f"wrote {args.out}")
    print_summary(summary)


def summarize(rows: list[dict]) -> dict:
    out: dict = {}
    for n in WINDOWS:
        by_mode = defaultdict(list)
        for r in rows:
            if not r["still_in"].get(str(n)):
                continue
            ratio = r["ratio"].get(f"t{n}")
            if ratio is None:
                continue
            by_mode[r["mode"]].append(ratio)
        block = {}
        for mode, xs in by_mode.items():
            xs_s = sorted(xs)
            block[mode] = {
                "n": len(xs),
                "p10": round(xs_s[max(0, len(xs_s) // 10)] if xs_s else 0, 4),
                "p50": round(med(xs) or 0, 4),
                "p90": round(xs_s[min(len(xs_s) - 1, (9 * len(xs_s)) // 10)] if xs_s else 0, 4),
                "gt_1_05": sum(1 for x in xs if x >= 1.05),
                "gt_1_15": sum(1 for x in xs if x >= 1.15),
                "gt_1_30": sum(1 for x in xs if x >= 1.30),
                "gt_1_50": sum(1 for x in xs if x >= 1.50),
            }
        # gate: still-in at N and ratio >= X → who do we buy
        gates = []
        for x in (1.05, 1.10, 1.15, 1.20, 1.30, 1.50):
            bought = [r for r in rows if r["still_in"].get(str(n)) and (r["ratio"].get(f"t{n}") or 0) >= x]
            c = defaultdict(int)
            for r in bought:
                c[r["mode"]] += 1
            gates.append({"ratio>=": x, "bought": dict(c), "n": len(bought)})
        out[f"t{n}"] = {"by_mode": block, "gates": gates}
    return out


def print_summary(summary: dict) -> None:
    for n in WINDOWS:
        print(f"\n=== T+{n}s still-in mark / launch ===")
        by = summary[f"t{n}"]["by_mode"]
        for mode in ("WAIT_BID", "DUMP_THEN_FLOW", "FAST_INTO_BID", "SPRAY_DIE"):
            if mode not in by:
                continue
            b = by[mode]
            print(
                f"  {mode:<16} n={b['n']:<3} p10={b['p10']:.3f} p50={b['p50']:.3f} "
                f"p90={b['p90']:.3f}  >=1.15 {b['gt_1_15']}/{b['n']}  >=1.30 {b['gt_1_30']}/{b['n']}"
            )
        print("  gates (buy if still-in and mark>=X):")
        for g in summary[f"t{n}"]["gates"]:
            b = g["bought"]
            print(
                f"    X={g['ratio>=']:.2f}  n={g['n']:<3}  "
                f"WB={b.get('WAIT_BID',0)} DTF={b.get('DUMP_THEN_FLOW',0)} "
                f"FIB={b.get('FAST_INTO_BID',0)} DIE={b.get('SPRAY_DIE',0)}"
            )


if __name__ == "__main__":
    main()
