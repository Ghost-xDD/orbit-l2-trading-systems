#!/usr/bin/env python3
"""Mode mix + hold histogram for a launches.json."""

from __future__ import annotations

import json
import sys
from collections import Counter, defaultdict
from pathlib import Path


def classify(r: dict) -> str:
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


def main() -> None:
    paths = [Path(p) for p in sys.argv[1:]] or [Path("out/new_launches.json")]
    rows = []
    for p in paths:
        d = json.loads(p.read_text())
        rows.extend(d.get("launches") or [])
    print(f"n={len(rows)} files={paths}")
    modes = Counter(classify(r) for r in rows)
    for k in ("WAIT_BID", "FAST_INTO_BID", "DUMP_THEN_FLOW", "SPRAY_DIE", "NO_DUMP"):
        print(f"  {k:<16} {modes[k]:4d}  {100 * modes[k] / max(len(rows),1):5.1f}%")

    dumped = [r for r in rows if r.get("hold_s") is not None]
    holds = sorted(r["hold_s"] for r in dumped)
    if holds:
        print(f"holds n={len(holds)} min={holds[0]} p50={holds[len(holds)//2]} max={holds[-1]}")
        buckets = [(0, 8), (8, 12), (12, 20), (20, 30), (30, 45), (45, 99), (99, 10_000)]
        for a, b in buckets:
            xs = [h for h in holds if a <= h < b]
            print(f"  [{a},{b}): {len(xs)}")

    print("\nWAIT_BID:")
    for r in rows:
        if classify(r) == "WAIT_BID":
            print(
                f"  {r.get('label')} hold={r.get('hold_s')} {r.get('multiple')}x "
                f"5m={r.get('uniq_5m_after_dump')} {(r.get('name') or '')[:32]} {r.get('token','')[:10]}"
            )
    print("DUMP_THEN_FLOW:")
    for r in rows:
        if classify(r) == "DUMP_THEN_FLOW":
            print(
                f"  {r.get('label')} hold={r.get('hold_s')} {r.get('multiple')}x "
                f"5m={r.get('uniq_5m_after_dump')} {(r.get('name') or '')[:32]}"
            )

    print("\nper-hopper mode mix (hoppers with >=3 Instant):")
    by = defaultdict(list)
    for r in rows:
        by[r.get("label") or r.get("hopper", "")[:6]].append(r)
    for lab, rs in sorted(by.items(), key=lambda kv: -len(kv[1])):
        if len(rs) < 3:
            continue
        c = Counter(classify(r) for r in rs)
        print(f"  {lab:<6} n={len(rs):<3} " + " ".join(f"{k}={c[k]}" for k in c if c[k]))


if __name__ == "__main__":
    main()
