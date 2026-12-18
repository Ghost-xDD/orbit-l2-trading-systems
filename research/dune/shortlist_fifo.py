#!/usr/bin/env python3
"""FIFO hunt shortlist: cadence × tokens × first-sell envelope, not WR.

    python3 shortlist_fifo.py
    python3 shortlist_fifo.py --csv out/dune_fifo_universe.csv --out out/fifo_shortlist.json

Not a roster. Do not use the 80% hunter scorer.
"""
from __future__ import annotations

import argparse
import csv
import json
from pathlib import Path

from common import OUT

SEED = "0x1c66ae54d5e4ee86980c90edbc55ddb29161b4ea"
SHORTLIST_N = 80
MED_DT_SELL_LO = 30.0
MED_DT_SELL_HI = 1800.0
# Dune 1c66 is 0.1116. 0.10 would drop the class. GMGN replay packed
# reject stays 0.10 on the activity tape.
PACKED_MAX = 0.20


def _f(row: dict, key: str):
    v = row.get(key)
    if v is None or v == "":
        return None
    if isinstance(v, bool):
        return v
    if isinstance(v, (int, float)):
        return float(v)
    s = str(v).strip()
    if s == "":
        return None
    if s.lower() in ("true", "false"):
        return s.lower() == "true"
    try:
        return float(s)
    except ValueError:
        return s


def _wallet(row: dict) -> str:
    return str(row.get("wallet") or "").lower()


def envelope_ok(row: dict) -> bool:
    dt = _f(row, "med_dt_first_sell")
    packed = _f(row, "pct_first_sell_le_5s")
    toks = _f(row, "n_tokens")
    txs = _f(row, "n_txs")
    if None in (dt, packed, toks, txs):
        return False
    return (
        MED_DT_SELL_LO <= dt <= MED_DT_SELL_HI
        and packed <= PACKED_MAX
        and toks >= 15
        and txs >= 400
    )


def mix(rows: list[dict], n: int = SHORTLIST_N) -> list[dict]:
    seed_row = None
    env = []
    for raw in rows:
        w = _wallet(raw)
        if not w:
            continue
        row = dict(raw)
        row["wallet"] = w
        is_seed = (
            w == SEED
            or row.get("is_seed") is True
            or str(row.get("is_seed")).lower() == "true"
        )
        if is_seed:
            seed_row = dict(row)
            seed_row["lane"] = "seed"
            continue
        if envelope_ok(row):
            item = dict(row)
            item["lane"] = "envelope"
            env.append(item)
    env.sort(
        key=lambda r: (
            -(_f(r, "days_active") or 0),
            -(_f(r, "n_tokens") or 0),
            -(_f(r, "n_txs") or 0),
        )
    )
    out = []
    if seed_row is not None:
        out.append(seed_row)
    out.extend(env[:n])
    return out


def load_csv(path: Path) -> list[dict]:
    with path.open(newline="") as fh:
        return list(csv.DictReader(fh))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--csv", default=str(OUT / "dune_fifo_universe.csv"))
    ap.add_argument("--out", default=str(OUT / "fifo_shortlist.json"))
    ap.add_argument("-n", type=int, default=SHORTLIST_N)
    args = ap.parse_args()
    src = Path(args.csv)
    rows = load_csv(src)
    picked = mix(rows, n=args.n)
    dest = Path(args.out)
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(json.dumps({"n": len(picked), "wallets": picked}, indent=2))
    print(f"wrote {len(picked)} -> {dest}")


if __name__ == "__main__":
    main()
