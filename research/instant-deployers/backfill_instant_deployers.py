#!/usr/bin/env python3
"""Backfill Instant (pools.trade) deployers from Robinhood RPC — no GMGN.

Source of truth: InstantLaunchStrategy TokenLaunched logs via eth_getLogs.
Deployer EOA = outer tx.from (finalPositionRecipient is often a fixed locker, NOT the deployer).

RPC: ALCHEMY_RPC env (or core/.env), else PUBLIC_RPC / default public.

Usage:
  python3 backfill_instant_deployers.py --days 7
  ALCHEMY_RPC=... python3 backfill_instant_deployers.py --days 3
"""

from __future__ import annotations

import argparse
import json
import os
import statistics
import subprocess
import time
import urllib.error
import urllib.request
from collections import defaultdict
from datetime import datetime, timedelta, timezone
from pathlib import Path


def log(msg: str) -> None:
    print(msg, flush=True)


LIQUIDITY_LAUNCHER = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
INSTANT_STRATEGY = "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
UERC20_FACTORY = "0x000000e200088d55c39a11f609e5f667729ad49b"
POOL_MANAGER = "0x8366a39cc670b4001a1121b8f6a443a643e40951"

TOKEN_LAUNCHED_TOPIC0 = (
    "0x3b3d2bafdcae274a232217e1f80ee4305d3af6aa25c8b14b1681bd68d18042a4"
)

DEFAULT_PUBLIC = "https://rpc.mainnet.chain.robinhood.com"


def load_rpc_url() -> str:
    for key in ("ALCHEMY_RPC", "PUBLIC_RPC", "RPC_URL"):
        v = os.environ.get(key, "").strip()
        if v and "REPLACE" not in v:
            return v
    # Fall back to core/.env without printing secrets
    env_path = Path(__file__).resolve().parents[2] / "core" / ".env"
    if env_path.exists():
        for line in env_path.read_text().splitlines():
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, v = line.split("=", 1)
            if k in ("ALCHEMY_RPC", "PUBLIC_RPC") and v.strip() and "REPLACE" not in v:
                return v.strip()
    return DEFAULT_PUBLIC


RPC = load_rpc_url()


def rpc_host_label(url: str) -> str:
    if "alchemy.com" in url and "/v2/" in url:
        return url.split("/v2/")[0] + "/v2/<redacted>"
    return url


def rpc(method: str, params: list, retries: int = 8):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    last_err: Exception | None = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                RPC,
                data=body.encode(),
                headers={
                    "Content-Type": "application/json",
                    "User-Agent": "degen-instant-backfill/1.1",
                },
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=90) as resp:
                data = json.loads(resp.read())
            if "error" in data and data["error"]:
                raise RuntimeError(f"{method} error: {data['error']}")
            return data.get("result")
        except urllib.error.HTTPError as e:
            last_err = e
            # Back off harder on rate limits
            wait = (2.0 if e.code == 429 else 0.6) * (i + 1)
            time.sleep(wait)
        except Exception as e:
            last_err = e
            time.sleep(0.5 * (i + 1))
    raise RuntimeError(f"RPC {method} failed: {last_err}")


def rpc_batch(calls: list[tuple[str, list]], retries: int = 8) -> list:
    """JSON-RPC batch. calls = [(method, params), ...]. Returns results aligned."""
    payload = [
        {"jsonrpc": "2.0", "id": i, "method": m, "params": p}
        for i, (m, p) in enumerate(calls)
    ]
    body = json.dumps(payload)
    last_err: Exception | None = None
    for attempt in range(retries):
        try:
            req = urllib.request.Request(
                RPC,
                data=body.encode(),
                headers={
                    "Content-Type": "application/json",
                    "User-Agent": "degen-instant-backfill/1.1",
                },
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=120) as resp:
                data = json.loads(resp.read())
            if not isinstance(data, list):
                # Some providers reject batch — fall back to serial
                if isinstance(data, dict) and data.get("error"):
                    raise RuntimeError(data["error"])
                raise RuntimeError(f"unexpected batch response type: {type(data)}")
            by_id = {item.get("id"): item for item in data}
            out = []
            for i in range(len(calls)):
                item = by_id.get(i) or {}
                if item.get("error"):
                    out.append(None)
                else:
                    out.append(item.get("result"))
            return out
        except urllib.error.HTTPError as e:
            last_err = e
            time.sleep((2.5 if e.code == 429 else 0.8) * (attempt + 1))
        except Exception as e:
            last_err = e
            time.sleep(0.6 * (attempt + 1))
    raise RuntimeError(f"RPC batch failed: {last_err}")


def topic_addr(topic: str) -> str:
    return ("0x" + topic[-40:]).lower()


def find_block_at_or_before(target: datetime) -> int:
    latest = int(rpc("eth_blockNumber", []), 16)
    approx = max(
        0,
        latest
        - int((datetime.now(timezone.utc) - target).total_seconds() * 10),
    )
    lo = max(0, approx - 200_000)
    hi = min(latest, approx + 200_000)
    target_unix = int(target.timestamp())
    for _ in range(8):
        if int(rpc("eth_getBlockByNumber", [hex(lo), False])["timestamp"], 16) <= target_unix:
            break
        lo = max(0, lo - 500_000)
    for _ in range(8):
        if int(rpc("eth_getBlockByNumber", [hex(hi), False])["timestamp"], 16) >= target_unix:
            break
        hi = min(latest, hi + 500_000)
    while lo < hi:
        mid = (lo + hi + 1) // 2
        ts = int(rpc("eth_getBlockByNumber", [hex(mid), False])["timestamp"], 16)
        if ts <= target_unix:
            lo = mid
        else:
            hi = mid - 1
    return lo


def iter_token_launched(from_block: int, to_block: int, chunk: int = 50_000):
    cur = from_block
    while cur <= to_block:
        end = min(cur + chunk - 1, to_block)
        try:
            logs = rpc(
                "eth_getLogs",
                [
                    {
                        "address": INSTANT_STRATEGY,
                        "fromBlock": hex(cur),
                        "toBlock": hex(end),
                        "topics": [TOKEN_LAUNCHED_TOPIC0],
                    }
                ],
            )
        except Exception as e:
            if chunk > 2_000:
                log(f"  eth_getLogs {cur}-{end} failed ({e}); shrinking chunk")
                chunk = max(2_000, chunk // 2)
                continue
            raise
        for lg in logs or []:
            topics = lg.get("topics") or []
            if len(topics) < 4:
                continue
            yield {
                "transaction_hash": lg.get("transactionHash"),
                "block_number": int(lg.get("blockNumber"), 16),
                "pool_id": topics[1],
                "token": topic_addr(topics[2]),
                "final_position_recipient": topic_addr(topics[3]),
            }
        log(f"  …blocks {cur}-{end}: {len(logs or [])} logs")
        cur = end + 1
        time.sleep(0.02)


def resolve_txs_batched(tx_hashes: list[str], batch_size: int = 40) -> dict[str, dict]:
    out: dict[str, dict] = {}
    total = len(tx_hashes)
    for i in range(0, total, batch_size):
        chunk = tx_hashes[i : i + batch_size]
        calls = [("eth_getTransactionByHash", [h]) for h in chunk]
        try:
            results = rpc_batch(calls)
        except Exception as e:
            log(f"  batch fail @ {i}: {e}; falling back serial")
            results = []
            for h in chunk:
                try:
                    results.append(rpc("eth_getTransactionByHash", [h]))
                except Exception:
                    results.append(None)
                time.sleep(0.05)
        for h, tx in zip(chunk, results):
            if not tx:
                continue
            out[h] = {
                "deployer": (tx.get("from") or "").lower(),
                "tx_to": (tx.get("to") or "").lower() if tx.get("to") else None,
                "tx_value_wei": int(tx.get("value") or "0x0", 16),
            }
        done = min(i + batch_size, total)
        if done % 1000 < batch_size or done == total:
            log(f"  …{done}/{total} txs ({len(out)} ok)")
        time.sleep(0.05)
    return out


def block_timestamp_iso(block_number: int) -> str:
    blk = rpc("eth_getBlockByNumber", [hex(block_number), False])
    ts = int(blk["timestamp"], 16)
    return (
        datetime.fromtimestamp(ts, tz=timezone.utc).isoformat().replace("+00:00", "Z")
    )


def enrich_gmgn(token: str) -> dict:
    try:
        raw = subprocess.check_output(
            [
                "gmgn-cli",
                "token",
                "info",
                "--chain",
                "robinhood",
                "--address",
                token,
                "--raw",
            ],
            text=True,
            timeout=45,
        )
        d = json.loads(raw)
        return {
            "symbol": d.get("symbol"),
            "ath_mc": float(d.get("ath_mc") or d.get("token_ath_mc") or 0)
            if (d.get("ath_mc") or d.get("token_ath_mc"))
            else None,
            "market_cap": float(d.get("market_cap") or 0)
            if d.get("market_cap")
            else None,
            "launchpad_platform": d.get("launchpad_platform"),
        }
    except Exception as e:
        return {"gmgn_error": str(e)}


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--days", type=float, default=7.0)
    ap.add_argument(
        "--out",
        type=Path,
        default=Path(__file__).resolve().parent / "out" / "instant_deployers.json",
    )
    ap.add_argument("--events-cache", type=Path, default=None,
                    help="Optional JSON cache of pass-1 events to skip eth_getLogs")
    ap.add_argument("--enrich-gmgn", action="store_true")
    ap.add_argument("--min-launches", type=int, default=1)
    ap.add_argument("--chunk", type=int, default=50_000)
    ap.add_argument("--batch-size", type=int, default=40)
    ap.add_argument("--skip-launches-in-out", action="store_true",
                    help="Omit full launches array from output (smaller file)")
    args = ap.parse_args()

    since = datetime.now(timezone.utc) - timedelta(days=args.days)
    log(f"Scanning InstantLaunchStrategy TokenLaunched since {since.isoformat()}")
    log(f"  rpc={rpc_host_label(RPC)}")
    log(f"  strategy={INSTANT_STRATEGY}")

    events_cache = args.events_cache or (
        args.out.parent / f"events_{args.days:g}d.json"
    )
    events: list[dict] = []
    from_block = to_block = None

    if events_cache.exists():
        cached = json.loads(events_cache.read_text())
        events = cached.get("events") or []
        from_block = cached.get("from_block")
        to_block = cached.get("to_block")
        log(f"Loaded {len(events)} events from cache {events_cache}")
    else:
        log("Resolving from-block…")
        from_block = find_block_at_or_before(since)
        to_block = int(rpc("eth_blockNumber", []), 16)
        log(f"  from_block={from_block} to_block={to_block} span={to_block - from_block}")

        seen = set()
        for ev in iter_token_launched(from_block, to_block, chunk=args.chunk):
            key = (ev["transaction_hash"].lower(), ev["token"])
            if key in seen:
                continue
            seen.add(key)
            events.append(ev)
        events_cache.parent.mkdir(parents=True, exist_ok=True)
        events_cache.write_text(
            json.dumps(
                {
                    "since": since.isoformat(),
                    "from_block": from_block,
                    "to_block": to_block,
                    "events": events,
                }
            )
            + "\n"
        )
        log(f"Pass 1 done: {len(events)} Instant launches (cached → {events_cache})")

    unique_txs = sorted({e["transaction_hash"] for e in events})
    log(f"Pass 2: resolving {len(unique_txs)} unique txs (batch={args.batch_size})")
    tx_cache = resolve_txs_batched(unique_txs, batch_size=args.batch_size)

    launches = []
    for ev in events:
        meta = tx_cache.get(ev["transaction_hash"])
        if not meta:
            continue
        row = {
            "transaction_hash": ev["transaction_hash"],
            "block_number": ev["block_number"],
            "token": ev["token"],
            "pool_id": ev["pool_id"],
            "final_position_recipient": ev["final_position_recipient"],
            **meta,
            "tx_value_eth": meta["tx_value_wei"] / 1e18,
        }
        if args.enrich_gmgn:
            row.update(enrich_gmgn(row["token"]))
            time.sleep(0.08)
        launches.append(row)

    by_deployer: dict[str, list] = defaultdict(list)
    for row in launches:
        by_deployer[row["deployer"]].append(row)

    need_blocks: set[int] = set()
    for rows in by_deployer.values():
        blocks = [r["block_number"] for r in rows]
        need_blocks.add(min(blocks))
        need_blocks.add(max(blocks))
    log(f"Pass 3: resolving {len(need_blocks)} first/last block timestamps")
    ts_by_block: dict[int, str] = {}
    need_list = sorted(need_blocks)
    for i in range(0, len(need_list), args.batch_size):
        chunk = need_list[i : i + args.batch_size]
        calls = [("eth_getBlockByNumber", [hex(b), False]) for b in chunk]
        try:
            results = rpc_batch(calls)
        except Exception:
            results = [rpc("eth_getBlockByNumber", [hex(b), False]) for b in chunk]
        for b, blk in zip(chunk, results):
            if not blk:
                continue
            ts = int(blk["timestamp"], 16)
            ts_by_block[b] = (
                datetime.fromtimestamp(ts, tz=timezone.utc)
                .isoformat()
                .replace("+00:00", "Z")
            )
        log(f"  …{min(i + args.batch_size, len(need_list))}/{len(need_list)} blocks")
        time.sleep(0.05)

    ranked = []
    for dep, rows in by_deployer.items():
        rows_sorted = sorted(rows, key=lambda r: r["block_number"])
        values = [r["tx_value_eth"] for r in rows]
        aths = [r["ath_mc"] for r in rows if r.get("ath_mc") is not None]
        first_b = rows_sorted[0]["block_number"]
        last_b = rows_sorted[-1]["block_number"]
        ranked.append(
            {
                "deployer": dep,
                "instant_launches": len(rows),
                "unique_tokens": len({r["token"] for r in rows}),
                "first_block": first_b,
                "last_block": last_b,
                "first_ts": ts_by_block.get(first_b),
                "last_ts": ts_by_block.get(last_b),
                "median_buy_eth": statistics.median(values) if values else None,
                "mean_buy_eth": (sum(values) / len(values)) if values else None,
                "ath50_rate": (
                    sum(1 for a in aths if a >= 50_000) / len(aths) if aths else None
                ),
                "max_ath_mc": max(aths) if aths else None,
                "example_tokens": [r["token"] for r in rows_sorted[:5]],
                "example_txs": [r["transaction_hash"] for r in rows_sorted[:5]],
            }
        )

    ranked.sort(key=lambda r: (-r["instant_launches"], r["deployer"]))
    ranked = [r for r in ranked if r["instant_launches"] >= args.min_launches]

    out = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "since": since.isoformat(),
        "days": args.days,
        "from_block": from_block,
        "to_block": to_block,
        "contracts": {
            "liquidity_launcher": LIQUIDITY_LAUNCHER,
            "instant_launch_strategy": INSTANT_STRATEGY,
            "uerc20_factory": UERC20_FACTORY,
            "pool_manager": POOL_MANAGER,
        },
        "stats": {
            "launches": len(launches),
            "deployers": len(ranked),
            "txs_resolved": len(tx_cache),
            "enriched_gmgn": args.enrich_gmgn,
        },
        "deployers": ranked,
    }
    if not args.skip_launches_in_out:
        out["launches"] = launches

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(out, indent=2) + "\n")
    log(f"\nWrote {args.out}")
    log(f"launches={len(launches)} deployers={len(ranked)} txs_ok={len(tx_cache)}")
    log(f"\n{'deployer':42} {'n':>5} {'medETH':>7} {'first':>20} {'last':>20}")
    for r in ranked[:50]:
        med = f"{r['median_buy_eth']:.2f}" if r["median_buy_eth"] is not None else "-"
        log(
            f"{r['deployer']:42} {r['instant_launches']:5d} {med:>7} "
            f"{(r['first_ts'] or '')[:19]:>20} {(r['last_ts'] or '')[:19]:>20}"
        )


if __name__ == "__main__":
    main()
