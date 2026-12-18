#!/usr/bin/env python3
"""Full Aug 14 external ≥3 ETH into caf681. One desc pagination, ge3 only."""
from __future__ import annotations

import json
import os
import time
import urllib.request
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = HERE / "out" / "parallel-v3"
OUT.mkdir(parents=True, exist_ok=True)
UA = "degen-parallel-v3-day/1.0"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
EXACT = "0x04e45aaf"
MIN = 3.0
START = datetime(2026, 8, 14, 0, 0, tzinfo=timezone.utc)
START_BLOCK = 35804561  # proven 2026-08-14T00:00:00Z


def log(msg: str) -> None:
    print(msg, flush=True)


def load_rpc() -> str:
    for env_path in (ROOT / "pump" / ".env", ROOT / "core" / ".env"):
        if not env_path.exists():
            continue
        for line in env_path.read_text().splitlines():
            if line.startswith("ALCHEMY_RPC="):
                return line.split("=", 1)[1].strip().strip('"').strip("'")
    raise SystemExit("no ALCHEMY_RPC")


RPC = load_rpc()


def rpc(method: str, params: list, retries: int = 8):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                RPC, data=body, headers={"Content-Type": "application/json", "User-Agent": UA}, method="POST"
            )
            with urllib.request.urlopen(req, timeout=90) as resp:
                data = json.loads(resp.read())
            if data.get("error"):
                raise RuntimeError(data["error"])
            return data.get("result")
        except Exception as e:
            last = e
            time.sleep((2.0 if getattr(e, "code", None) == 429 else 0.4) * (i + 1))
    raise RuntimeError(f"{method}: {last}")


def rpc_batch(calls, retries: int = 6):
    payload = [{"jsonrpc": "2.0", "id": i, "method": m, "params": p} for i, (m, p) in enumerate(calls)]
    body = json.dumps(payload).encode()
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                RPC, data=body, headers={"Content-Type": "application/json", "User-Agent": UA}, method="POST"
            )
            with urllib.request.urlopen(req, timeout=90) as resp:
                data = json.loads(resp.read())
            by_id = {row.get("id"): row for row in data}
            return [by_id.get(i, {}) for i in range(len(calls))]
        except Exception as e:
            last = e
            time.sleep(0.6 * (i + 1))
    raise RuntimeError(last)


def parse_ts(ts: str | None):
    if not ts:
        return None
    try:
        return datetime.fromisoformat(ts.replace("Z", "+00:00"))
    except Exception:
        return None


def main():
    now = datetime.now(timezone.utc)
    params = {
        "fromBlock": hex(START_BLOCK),
        "toBlock": "latest",
        "toAddress": CAF,
        "category": ["external"],
        "excludeZeroValue": True,
        "order": "desc",
        "maxCount": "0x3e8",
        "withMetadata": True,
    }
    fat = []
    scanned = 0
    page = 0
    cur = dict(params)
    oldest = None
    while page < 600:
        page += 1
        res = rpc("alchemy_getAssetTransfers", [cur]) or {}
        batch = res.get("transfers") or []
        scanned += len(batch)
        if not batch:
            log(f"page {page} empty, stop")
            break
        last_ts = (batch[-1].get("metadata") or {}).get("blockTimestamp")
        oldest = last_ts
        n_ge3 = 0
        for r in batch:
            eth = float(r.get("value") or 0)
            if eth < MIN:
                continue
            n_ge3 += 1
            fat.append(
                {
                    "from": (r.get("from") or "").lower(),
                    "eth": eth,
                    "hash": r.get("hash"),
                    "ts": (r.get("metadata") or {}).get("blockTimestamp"),
                    "block": r.get("blockNum"),
                }
            )
        if page % 10 == 0 or n_ge3:
            log(f"page {page} scanned={scanned} ge3={len(fat)} oldest={last_ts}")
        dt = parse_ts(last_ts)
        if dt and dt < START:
            log("hit window start, stop")
            break
        key = res.get("pageKey")
        if not key:
            log("no pageKey, exhausted")
            break
        cur = dict(params)
        cur["pageKey"] = key
        if page % 20 == 0:
            (OUT / "day_partial.json").write_text(
                json.dumps({"pages": page, "scanned": scanned, "n_ge3": len(fat), "oldest": oldest, "fat": fat}, indent=2)
            )
        time.sleep(0.03)

    fat = [r for r in fat if (parse_ts(r.get("ts")) or START) >= START]
    hashes = [r["hash"] for r in fat if r.get("hash")]
    for i in range(0, len(hashes), 25):
        chunk = hashes[i : i + 25]
        rows = rpc_batch([("eth_getTransactionByHash", [h]) for h in chunk])
        for h, row in zip(chunk, rows):
            tx = (row or {}).get("result") or {}
            inp = (tx.get("input") or "").lower()
            sel = inp[:10] if inp.startswith("0x") else ""
            for r in fat:
                if (r.get("hash") or "").lower() == h.lower():
                    r["selector"] = sel
                    r["is_eis"] = sel == EXACT
        time.sleep(0.03)

    by = defaultdict(list)
    for r in fat:
        by[r["from"]].append(r)
    senders = []
    for frm, txs in sorted(by.items(), key=lambda kv: (-sum(1 for t in kv[1] if t.get("is_eis")), -len(kv[1]))):
        eis = [t for t in txs if t.get("is_eis")]
        senders.append(
            {
                "from": frm,
                "n": len(txs),
                "n_eis": len(eis),
                "eth_min": round(min(t["eth"] for t in txs), 4),
                "eth_max": round(max(t["eth"] for t in txs), 4),
                "first": min(t.get("ts") or "" for t in txs),
                "last": max(t.get("ts") or "" for t in txs),
            }
        )
        log(
            f"  {frm} n={len(txs):3} eis={len(eis):3} {senders[-1]['eth_min']:.2f}-{senders[-1]['eth_max']:.2f} {senders[-1]['last']}"
        )

    out = {
        "as_of": now.isoformat(),
        "pages": page,
        "scanned": scanned,
        "oldest": oldest,
        "n_ge3": len(fat),
        "senders": senders,
        "fat": fat,
    }
    path = OUT / "day_census.json"
    path.write_text(json.dumps(out, indent=2))
    log(f"wrote {path} senders={len(senders)} ge3={len(fat)} pages={page} scanned={scanned}")


if __name__ == "__main__":
    main()
