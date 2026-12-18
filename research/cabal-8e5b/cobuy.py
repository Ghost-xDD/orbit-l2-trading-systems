#!/usr/bin/env python3
"""Find wallets that buy the same tokens as the desk in the same block window.

Funding-independent: for every token with >=2 known member buys, list every
recipient of that token in [first_member_block - PRE, first_member_block + POST]
and score unknown wallets by how many tokens they co-bought on.
Never prints RPC URLs or keys.
"""
from __future__ import annotations
import json, sys
from collections import defaultdict
from pathlib import Path
import expand as e

OUT = Path(__file__).resolve().parent / "out"
PRE, POST = 30, 400
MIN_MEMBERS = 2
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
EXTRA = {  # tokens newer than scout_buys.json: token -> first member buy block
    "0x938c33755ea370764c6b17abb2160436f196392b": 80480480,
}


def token_recipients(token: str, lo: int, hi: int):
    rows, page = [], None
    for _ in range(5):
        p = {
            "contractAddresses": [token], "category": ["erc20"], "order": "asc",
            "maxCount": "0x3e8", "fromBlock": hex(lo), "toBlock": hex(hi),
            "withMetadata": False,
        }
        if page:
            p["pageKey"] = page
        res = e.rpc("alchemy_getAssetTransfers", [p]) or {}
        rows += res.get("transfers") or []
        page = res.get("pageKey")
        if not page:
            break
    return rows


def main():
    members = {r["address"].lower() for r in json.loads((OUT / "roster.json").read_text())}
    buys = json.loads((OUT / "scout_buys.json").read_text())
    jobs = {}
    for tok, evs in buys.items():
        ms = {m for _, m, _, _ in evs}
        if len(ms) >= MIN_MEMBERS:
            jobs[tok] = min(b for b, *_ in evs)
    jobs.update(EXTRA)
    print(f"tokens to sweep: {len(jobs)}", flush=True)

    hits = defaultdict(dict)  # wallet -> token -> block
    for i, (tok, b0) in enumerate(jobs.items(), 1):
        for r in token_recipients(tok, max(0, b0 - PRE), b0 + POST):
            to = (r.get("to") or "").lower()
            if to and to not in members:
                hits[to].setdefault(tok, int(r["blockNum"], 16) - b0)
        if i % 10 == 0:
            print(f"  {i}/{len(jobs)}", flush=True)

    cands = {w: t for w, t in hits.items() if len(t) >= 2}
    codes = e.is_contract_batch(list(cands))
    cands = {w: t for w, t in cands.items() if not codes.get(w)}
    ranked = sorted(cands.items(), key=lambda x: -len(x[1]))
    res = []
    for w, t in ranked:
        res.append({"address": w, "tokens": len(t), "rel_blocks": sorted(t.values())})
    (OUT / "cobuy_candidates.json").write_text(json.dumps(res, indent=1))
    print(f"\ncandidates (>=2 shared tokens, EOA): {len(res)}")
    for r in res[:40]:
        med = sorted(r["rel_blocks"])[len(r["rel_blocks"]) // 2]
        print(f"{r['address']} tokens={r['tokens']:2} median_rel_block={med}")


if __name__ == "__main__":
    main()
