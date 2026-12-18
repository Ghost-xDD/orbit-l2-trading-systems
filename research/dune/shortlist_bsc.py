#!/usr/bin/env python3
"""BSC Gate 3 shortlist: dollars + 2a16-shape, not a WR sort.

    python3 shortlist_bsc.py
    python3 shortlist_bsc.py --csv out/bsc_features.csv --out out/bsc_shortlist.json

Not a roster. Dune session_pnl is not 2a16's edge (routed_share 0.76).
GMGN BSC is the judge. A $400 / 80% wallet is a reject there, not here.
"""
from __future__ import annotations

import argparse
import csv
import json
import random
from pathlib import Path

from common import HERE, OUT

REF = "0x2a16e2aaa49774d4446b1b5732872cf932396b00"
ZERO_TAPE_REFS = (
    "0xe90c0a6c84125e82b1f8f5f3167953e73338f964",
    "0x547dd6e4b0296446837d15776e1d9318ba20824f",
)
CONTROL_SEED = 7

# Clean dollar rail: real sample, not the $971k / 6-token farm, not 10k-tx bots.
DOLLAR = dict(min_pnl=20_000, min_n14=15, min_resolved=40,
              max_txs=4_000, max_le300=0.40, max_hours=168)
# Shape rail from Gate 1 (2a16 clip $117, hold ~17 min, 1776 txs, le60 0.09).
SHAPE = dict(min_clip=40, max_clip=200, min_hold=600, max_hold=3600,
             min_txs=200, max_txs=3_000, min_n14=12, max_le60=0.20,
             max_hours=48)
# Routed rail: 2a16 on this tape (routed 0.76, clip $117, hold 1039s, n_to 5).
# GMGN BSC WR for the seed is ~65% — not a gate. Dune pnl/WR are not keys.
REF_SHAPE = dict(routed_share=0.758, med_buy_usd=117.46, med_hold_s=1039.0,
                 n_to=5.0, other_share=0.5705, pct_le_60s=0.0892)
ROUTED = dict(min_routed=0.45, min_clip=40, max_clip=200,
              min_hold=600, max_hold=3600, min_txs=200, max_txs=3000,
              min_n_to=2, max_n_to=15, min_n14=10, max_le60=0.25,
              max_hours=48)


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
    return str(row.get("wallet") or row.get("addr") or "").lower()


def _is_ref_row(row: dict) -> bool:
    w = _wallet(row)
    flag = _f(row, "is_ref")
    return w == REF or flag is True


def dollar_ok(row: dict) -> bool:
    if _wallet(row) in ZERO_TAPE_REFS or _wallet(row) == REF:
        return False
    pnl = _f(row, "session_pnl_usd")
    n14 = _f(row, "n_token_pos_14")
    nxt = _f(row, "n_resolved")
    txs = _f(row, "n_txs")
    le300 = _f(row, "pct_le_300s")
    hours = _f(row, "hours_since_last")
    if None in (pnl, n14, nxt, txs, le300, hours):
        return False
    return (
        pnl >= DOLLAR["min_pnl"]
        and n14 >= DOLLAR["min_n14"]
        and nxt >= DOLLAR["min_resolved"]
        and txs <= DOLLAR["max_txs"]
        and le300 <= DOLLAR["max_le300"]
        and hours <= DOLLAR["max_hours"]
    )


def shape_ok(row: dict) -> bool:
    if _wallet(row) in ZERO_TAPE_REFS or _wallet(row) == REF:
        return False
    clip = _f(row, "med_buy_usd")
    hold = _f(row, "med_hold_s")
    txs = _f(row, "n_txs")
    n14 = _f(row, "n_token_pos_14")
    le60 = _f(row, "pct_le_60s")
    hours = _f(row, "hours_since_last")
    if None in (clip, hold, txs, n14, le60, hours):
        return False
    return (
        SHAPE["min_clip"] <= clip <= SHAPE["max_clip"]
        and SHAPE["min_hold"] <= hold <= SHAPE["max_hold"]
        and SHAPE["min_txs"] <= txs <= SHAPE["max_txs"]
        and n14 >= SHAPE["min_n14"]
        and le60 <= SHAPE["max_le60"]
        and hours <= SHAPE["max_hours"]
    )


def routed_ok(row: dict) -> bool:
    if _wallet(row) in ZERO_TAPE_REFS or _wallet(row) == REF:
        return False
    routed = _f(row, "routed_share")
    clip = _f(row, "med_buy_usd")
    hold = _f(row, "med_hold_s")
    txs = _f(row, "n_txs")
    n_to = _f(row, "n_to")
    n14 = _f(row, "n_token_pos_14")
    le60 = _f(row, "pct_le_60s")
    hours = _f(row, "hours_since_last")
    if None in (routed, clip, hold, txs, n_to, n14, le60, hours):
        return False
    if n_to < ROUTED["min_n_to"] or routed < ROUTED["min_routed"]:
        return False
    return (
        ROUTED["min_clip"] <= clip <= ROUTED["max_clip"]
        and ROUTED["min_hold"] <= hold <= ROUTED["max_hold"]
        and ROUTED["min_txs"] <= txs <= ROUTED["max_txs"]
        and n_to <= ROUTED["max_n_to"]
        and n14 >= ROUTED["min_n14"]
        and le60 <= ROUTED["max_le60"]
        and hours <= ROUTED["max_hours"]
    )


def shape_distance(row: dict) -> float:
    """L1 distance to 2a16's BSC shape. No pnl. No WR."""
    parts = (
        abs((_f(row, "routed_share") or 0) - REF_SHAPE["routed_share"]) / 0.30,
        abs((_f(row, "med_buy_usd") or 0) - REF_SHAPE["med_buy_usd"]) / 80.0,
        abs((_f(row, "med_hold_s") or 0) - REF_SHAPE["med_hold_s"]) / 2000.0,
        abs((_f(row, "n_to") or 0) - REF_SHAPE["n_to"]) / 5.0,
        abs((_f(row, "other_share") or 0) - REF_SHAPE["other_share"]) / 0.40,
        abs((_f(row, "pct_le_60s") or 0) - REF_SHAPE["pct_le_60s"]) / 0.20,
    )
    return sum(parts)


def _carry(row: dict, lane: str) -> dict:
    keys = (
        "n_txs", "days_active", "hours_since_last", "n_to", "n_tokens",
        "med_buy_usd", "med_hold_s", "pct_le_60s", "pct_le_300s",
        "session_pnl_usd", "n_resolved", "n_token_pos_14", "wr_session",
        "wr_last14", "routed_share", "other_share",
    )
    out = {"wallet": _wallet(row), "lane": lane}
    for k in keys:
        out[k] = _f(row, k)
    return out


def mix(
    rows: list[dict],
    *,
    n_dollar: int = 15,
    n_shape: int = 20,
    n_control: int = 4,
    control_seed: int = CONTROL_SEED,
) -> list[dict]:
    """Build ≤ 1+n_dollar+n_shape+n_control names. Dollars first, not WR."""
    picked: list[dict] = []
    seen: set[str] = set()

    ref = next((r for r in rows if _wallet(r) == REF), None)
    if ref is not None:
        picked.append(_carry(ref, "ref"))
        seen.add(REF)

    dollar_pool = [r for r in rows if dollar_ok(r)]
    dollar_pool.sort(key=lambda r: (-float(_f(r, "session_pnl_usd")), _wallet(r)))
    for r in dollar_pool:
        if len([p for p in picked if p["lane"] == "dollar"]) >= n_dollar:
            break
        w = _wallet(r)
        if w in seen:
            continue
        picked.append(_carry(r, "dollar"))
        seen.add(w)

    shape_pool = [r for r in rows if shape_ok(r)]
    shape_pool.sort(key=lambda r: (-float(_f(r, "session_pnl_usd")), _wallet(r)))
    for r in shape_pool:
        if len([p for p in picked if p["lane"] == "shape"]) >= n_shape:
            break
        w = _wallet(r)
        if w in seen:
            continue
        picked.append(_carry(r, "shape"))
        seen.add(w)

    # Controls: live enough to open, not already picked, not zero-tape golds.
    rest = []
    for r in rows:
        w = _wallet(r)
        if w in seen or w in ZERO_TAPE_REFS:
            continue
        hours = _f(r, "hours_since_last")
        txs = _f(r, "n_txs")
        if hours is None or txs is None or txs <= 0:
            continue
        if hours > 168:
            continue
        rest.append(r)
    rest.sort(key=_wallet)
    rng = random.Random(control_seed)
    drawn = rng.sample(rest, min(n_control, len(rest))) if n_control else []
    for r in drawn:
        picked.append(_carry(r, "control"))
        seen.add(_wallet(r))

    cap = 1 + n_dollar + n_shape + n_control
    return picked[:cap]


def mix_routed(
    rows: list[dict],
    *,
    n: int = 20,
    exclude: set[str] | None = None,
) -> list[dict]:
    """Ref + wallets nearest 2a16 on routed/clip/hold. No Dune pnl, no WR."""
    banned = {a.lower() for a in (exclude or set())}
    banned.update(ZERO_TAPE_REFS)
    picked: list[dict] = []
    ref = next((r for r in rows if _wallet(r) == REF), None)
    if ref is not None:
        item = _carry(ref, "ref")
        item["shape_l1"] = 0.0
        picked.append(item)
    pool = []
    for r in rows:
        w = _wallet(r)
        if w in banned or w == REF:
            continue
        if not routed_ok(r):
            continue
        pool.append(r)
    pool.sort(key=lambda r: (shape_distance(r), _wallet(r)))
    for r in pool[:n]:
        item = _carry(r, "routed")
        item["shape_l1"] = round(shape_distance(r), 4)
        picked.append(item)
    return picked


def load_features(path: Path) -> list[dict]:
    with path.open(newline="") as fh:
        return list(csv.DictReader(fh))


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--csv", default=str(OUT / "bsc_features.csv"))
    ap.add_argument("--out", default="")
    ap.add_argument("--n-dollar", type=int, default=15)
    ap.add_argument("--n-shape", type=int, default=20)
    ap.add_argument("--n-control", type=int, default=4)
    ap.add_argument("--mode", choices=("dollar", "routed"), default="routed")
    ap.add_argument("--judged", default=str(OUT / "bsc_judged.json"))
    ap.add_argument("--n", type=int, default=20, help="routed-lane size (excludes ref)")
    args = ap.parse_args()
    if not args.out:
        args.out = str(OUT / (
            "bsc_shortlist_routed.json" if args.mode == "routed"
            else "bsc_shortlist.json"
        ))
    rows = load_features(Path(args.csv))
    if args.mode == "routed":
        exclude: set[str] = set()
        judged_path = Path(args.judged)
        if judged_path.is_file():
            judged = json.loads(judged_path.read_text())
            for v in judged.get("verdicts") or []:
                exclude.add(str(v.get("wallet") or "").lower())
        picked = mix_routed(rows, n=args.n, exclude=exclude)
        payload = {
            "chain": "bsc",
            "source": str(Path(args.csv)),
            "n": len(picked),
            "not_a_roster": True,
            "mode": "routed",
            "filters": {"routed": ROUTED, "ref_shape": REF_SHAPE, "n": args.n},
            "excluded_judged": sorted(exclude),
            "skipped_zero_tape_refs": list(ZERO_TAPE_REFS),
            "note": (
                "Nearest 2a16 on routed/clip/hold/n_to. No Dune pnl, no Dune WR. "
                "Seed GMGN BSC WR is ~65% — not a gate. Oracle is still GMGN."
            ),
            "wallets": picked,
        }
        out = Path(args.out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(payload, indent=2) + "\n")
        print(f"wrote {out} n={len(picked)}")
        for r in picked:
            print(f"  {r['lane']:7} {r['wallet']}  routed={r['routed_share']}  "
                  f"clip={r['med_buy_usd']}  hold={r['med_hold_s']}  "
                  f"n_to={r['n_to']}  l1={r.get('shape_l1')}  "
                  f"pnl={r['session_pnl_usd']}")
        return
    picked = mix(
        rows,
        n_dollar=args.n_dollar,
        n_shape=args.n_shape,
        n_control=args.n_control,
    )
    payload = {
        "chain": "bsc",
        "source": str(Path(args.csv)),
        "n": len(picked),
        "not_a_roster": True,
        "filters": {
            "dollar": DOLLAR,
            "shape": SHAPE,
            "n_dollar": args.n_dollar,
            "n_shape": args.n_shape,
            "n_control": args.n_control,
        },
        "skipped_zero_tape_refs": list(ZERO_TAPE_REFS),
        "note": (
            "DEAD LANE. Dollars first selected honeypots. Use --mode routed."
        ),
        "wallets": picked,
    }
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(payload, indent=2) + "\n")
    print(f"wrote {out} n={len(picked)}")
    for r in picked:
        print(f"  {r['lane']:7} {r['wallet']}  pnl={r['session_pnl_usd']}  "
              f"clip={r['med_buy_usd']}  hold={r['med_hold_s']}  "
              f"n14={r['n_token_pos_14']}")


if __name__ == "__main__":
    main()
