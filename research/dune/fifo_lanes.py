#!/usr/bin/env python3
"""Keep iff FIFO N+1 beats session; split Exact majority (P) vs rest (X).

    python3 fifo_lanes.py
    python3 fifo_lanes.py --in out/fifo_replay.json

Not a roster. Unknown to stays on Lane X.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path

from common import OUT

SEED = "0x1c66ae54d5e4ee86980c90edbc55ddb29161b4ea"
PACKED_MAX = 0.10
MIN_CLOSED = 40

EXACT_TOS = frozenset({
    "0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc",
    "0xe492912f37c2a4eca45d42dc67548f4c6cd7ce2b",
    "0xe33e9e479df8802cb0866d5d05258bec4cf62948",
    "0x3711cea4feade896c913c68f01eda97cb06d1a42",
    "0x8876789976decbfcbbbe364623c63652db8c0904",
    "0x53bf6b0684ec7ef91e1387da3d1a1769bc5a6f77",
    "0x4a86009a36fcec5aa341ffceb3205a911fcf6f60",
    "0x9689992f5b5c09447f15906d8d11214944488341",
    "0xcaf681a66d020601342297493863e78c959e5cb2",
    "0x56b2e2ee0487223663b458cf3492bccbe04536f2",
    "0x89e5db8b5aa49aa85ac63f691524311aeb649eba",
})
EXACT_LP = frozenset({"pons", "pons_v2", "pools_trade_instant"})


def is_exact(to: str, lp: str) -> bool:
    t = (to or "").lower()
    p = (lp or "").lower().strip()
    if t in EXACT_TOS:
        return True
    if p in EXACT_LP or p.startswith("pons"):
        return True
    if "axiom" in p:
        return True
    return False


def lane_for(hops: list[dict]) -> str:
    if not hops:
        return "x"
    n_exact = sum(1 for h in hops if is_exact(h.get("to") or "", h.get("lp") or ""))
    if n_exact * 2 > len(hops):
        return "p"
    return "x"


def keep_fifo(report: dict) -> tuple[bool, str]:
    n = (report.get("fifo_n1") or {}).get("n") or 0
    if n < MIN_CLOSED:
        return False, "thin"
    packed = (report.get("timing") or {}).get("pct_sell_le_5s")
    if packed is None or packed > PACKED_MAX:
        return False, "packed"
    fn = report["fifo_n1"]
    sm = report["leader_session"]
    if fn.get("wr") is None or sm.get("wr") is None:
        return False, "no_edge"
    if fn.get("med") is None or sm.get("med") is None:
        return False, "no_edge"
    if fn["wr"] <= sm["wr"] or fn["med"] <= sm["med"]:
        return False, "no_edge"
    return True, "keep"


def split_reports(rows: list[dict]) -> tuple[list[dict], list[dict]]:
    p, x = [], []
    for row in rows:
        ok, why = keep_fifo(row)
        if not ok:
            continue
        item = dict(row)
        item["reject"] = why
        if lane_for(item.get("hops") or []) == "p":
            p.append(item)
        else:
            x.append(item)
    return p, x


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--in", dest="src", default=str(OUT / "fifo_replay.json"))
    args = ap.parse_args()
    blob = json.loads(Path(args.src).read_text())
    rows = blob["wallets"] if isinstance(blob, dict) and "wallets" in blob else blob
    p, x = split_reports(rows)
    rejects = {}
    for row in rows:
        ok, why = keep_fifo(row)
        if not ok:
            rejects[why] = rejects.get(why, 0) + 1
    (OUT / "fifo_lane_p.json").write_text(json.dumps({"n": len(p), "wallets": p}, indent=2))
    (OUT / "fifo_lane_x.json").write_text(json.dumps({"n": len(x), "wallets": x}, indent=2))
    print(f"lane_p {len(p)} lane_x {len(x)} reject {rejects}")


if __name__ == "__main__":
    main()
