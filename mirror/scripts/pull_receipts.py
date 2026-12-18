#!/usr/bin/env python3
"""Receipts for tape rows → testdata/receipts/<tag>.jsonl. Never prints RPC URLs or keys.

Usage: python3 scripts/pull_receipts.py <tag> <tape.jsonl> [more tags/tapes as pairs]
Each output line: {"tx_hash","status","block","logs":[{"address","topics"}]}  (no `data`; small, greppable).
Incremental: hashes already present in the output file are not re-fetched.
"""
from __future__ import annotations

import json
import re
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from pull_tapes import _post, load_rpc  # noqa: E402

OUT = Path(__file__).resolve().parents[1] / "testdata" / "receipts"
BATCH = 50


def batch_receipts(url: str, hashes: list[str]) -> list[dict | None]:
    payload = [
        {"jsonrpc": "2.0", "id": i, "method": "eth_getTransactionReceipt", "params": [h]}
        for i, h in enumerate(hashes)
    ]
    data = _post(url, payload)
    if isinstance(data, dict) and data.get("error"):
        raise RuntimeError(data["error"])
    by_id = {d.get("id"): d for d in data if isinstance(d, dict)}
    out = []
    for i in range(len(hashes)):
        item = by_id.get(i) or {}
        if item.get("error"):
            raise RuntimeError(item["error"])
        out.append(item.get("result"))
    return out


def slim(r: dict) -> dict:
    return {
        "tx_hash": r["transactionHash"].lower(),
        "status": int(r.get("status", "0x0"), 16) == 1,
        # Fork tests (Task 20) pin `block - 1`; keep it in the committed receipt.
        "block": int(r["blockNumber"], 16),
        "logs": [
            {"address": lg["address"].lower(), "topics": [t.lower() for t in lg["topics"]]}
            for lg in r.get("logs", [])
        ],
    }


def _have(dest: Path) -> set[str]:
    have: set[str] = set()
    if dest.is_file():
        for line in dest.read_text().splitlines():
            if not line.strip():
                continue
            try:
                have.add(json.loads(line)["tx_hash"])
            except json.JSONDecodeError:
                continue  # truncated trailing line; refetch on next run
    return have


def pull(url: str, tag: str, tape: Path) -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    dest = OUT / f"{tag}.jsonl"
    have = _have(dest)
    want = []
    for line in tape.read_text().splitlines():
        if not line.strip():
            continue
        row = json.loads(line)
        if row.get("class", "swap") != "swap":
            continue
        h = row["tx_hash"].lower()
        if h not in have:
            want.append(h)
    print(f"{tag}: have={len(have)} fetch={len(want)}", flush=True)
    with dest.open("a") as f:
        for i in range(0, len(want), BATCH):
            chunk = want[i : i + BATCH]
            res = None
            last = None
            for attempt in range(6):
                try:
                    res = batch_receipts(url, chunk)
                    break
                except Exception as e:
                    last = e
                    time.sleep(0.5 * (attempt + 1))
            if res is None:
                msg = re.sub(r"https?://\S+", "<rpc>", str(last))
                raise SystemExit(
                    f"{tag}: receipts batch failed at {i}: {type(last).__name__}: {msg}"
                )
            for r in res:
                if r:
                    f.write(json.dumps(slim(r), separators=(",", ":")) + "\n")
            print(f"{tag}: {min(i + BATCH, len(want))}/{len(want)}", flush=True)
            time.sleep(0.05)


def main() -> None:
    args = sys.argv[1:]
    if len(args) < 2 or len(args) % 2:
        raise SystemExit(__doc__)
    url = load_rpc()
    for tag, tape in zip(args[::2], args[1::2]):
        pull(url, tag, Path(tape))


if __name__ == "__main__":
    main()
