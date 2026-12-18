#!/usr/bin/env python3
"""Cheap Instant ∩ dafc / 79fc hoppers.

Lists Instant TokenLaunched (0.05–0.80 ETH) whose tx.from called dafc,
received nativeDist / collectNative, or received a Base 79fc drip.

  python3 discover_hoppers.py --days 4
"""

from __future__ import annotations

import json
import time
import urllib.parse
import urllib.request
from collections import defaultdict
from datetime import datetime, timedelta, timezone
from pathlib import Path

from measure_launches import (
    BLOCKSCOUT,
    CHEAP_MAX_WEI,
    CHEAP_MIN_WEI,
    INSTANT_STRATEGY,
    NAMED,
    OUT,
    RPC,
    TOKEN_LAUNCHED,
    UA,
    log,
    rpc,
    wei_eth,
)

DAFC = "0xdafc3ca22992e08229885f59af0201c3dcfcc8f4"
X79 = "0x79fc35db9f8cf4a9d5b89ddf663f77eee3cdc33a"
BASE_BS = "https://base.blockscout.com/api/v2"
SEL_NATIVE_DIST = "b1902e28"
SEL_COLLECT_NATIVE = "a2a1cf85"


def http_get(url: str, retries: int = 6) -> dict:
    last: Exception | None = None
    for i in range(retries):
        try:
            req = urllib.request.Request(url, headers=UA)
            with urllib.request.urlopen(req, timeout=40) as r:
                return json.loads(r.read())
        except Exception as e:
            last = e
            time.sleep(0.6 * (i + 1))
    raise RuntimeError(f"GET {url} failed: {last}")


def paginate(base: str, path: str, since: datetime, max_pages: int = 200) -> list[dict]:
    url = f"{base}{path}"
    items: list[dict] = []
    for page in range(max_pages):
        data = http_get(url)
        batch = data.get("items") or []
        stop = False
        for t in batch:
            ts = t.get("timestamp") or ""
            try:
                dt = datetime.fromisoformat(ts.replace("Z", "+00:00"))
            except Exception:
                dt = None
            if dt is not None and dt < since:
                stop = True
                break
            items.append(t)
        log(f"    page {page + 1}: +{len(batch)} keep={len(items)} oldest={(batch[-1].get('timestamp') if batch else None)}")
        if stop or not batch:
            break
        nxt = data.get("next_page_params")
        if not nxt:
            break
        url = f"{base}{path}"
        url += ("&" if "?" in path else "?") + urllib.parse.urlencode(nxt)
        time.sleep(0.12)
    return items


def words(data_hex: str) -> list[str]:
    h = data_hex.lower().replace("0x", "")
    if len(h) % 64:
        h += "0" * (64 - len(h) % 64)
    return [h[i : i + 64] for i in range(0, len(h), 64)] if h else []


def decode_address_word(word: str) -> str:
    return "0x" + word.lower().replace("0x", "").rjust(64, "0")[-40:]


def decode_uint(word: str) -> int:
    return int(word.lower().replace("0x", "").rjust(64, "0"), 16)


def decode_address_uint_arrays(data_hex: str) -> tuple[list[str], list[int]]:
    ws = words(data_hex)
    if len(ws) < 2:
        return [], []
    off1 = decode_uint(ws[0]) // 32
    off2 = decode_uint(ws[1]) // 32
    if off1 >= len(ws) or off2 >= len(ws):
        return [], []
    n1 = decode_uint(ws[off1])
    n2 = decode_uint(ws[off2])
    addrs = [decode_address_word(ws[off1 + 1 + i]) for i in range(n1) if off1 + 1 + i < len(ws)]
    amts = [decode_uint(ws[off2 + 1 + i]) for i in range(n2) if off2 + 1 + i < len(ws)]
    return addrs, amts


def counterparties(txs: list[dict], contract: str) -> dict[str, set[str]]:
    callers: set[str] = set()
    recips: set[str] = set()
    dests: set[str] = set()
    for t in txs:
        frm = ((t.get("from") or {}).get("hash") or "").lower()
        if frm:
            callers.add(frm)
        raw = (t.get("raw_input") or "").lower()
        sel = raw[2:10] if raw.startswith("0x") and len(raw) >= 10 else ""
        data = raw[10:] if raw.startswith("0x") else raw[8:]
        if sel == SEL_NATIVE_DIST:
            addrs, _ = decode_address_uint_arrays(data)
            recips.update(addrs)
        elif sel == SEL_COLLECT_NATIVE:
            ws = words(data)
            if ws:
                dests.add(decode_address_word(ws[0]))
    recips.discard(contract)
    dests.discard(contract)
    callers.discard(contract)
    return {"callers": callers, "recips": recips, "dests": dests}


def rpc_host_label(url: str) -> str:
    if "alchemy.com" in url and "/v2/" in url:
        return url.split("/v2/")[0] + "/v2/<redacted>"
    return url


def find_block_at_or_before(target: datetime) -> int:
    latest = int(rpc("eth_blockNumber", []), 16)
    approx = max(0, latest - int((datetime.now(timezone.utc) - target).total_seconds() * 10))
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
                        "topics": [TOKEN_LAUNCHED],
                    }
                ],
            )
        except Exception as e:
            if chunk > 2_000:
                log(f"  eth_getLogs {cur}-{end} failed ({e}); shrinking")
                chunk = max(2_000, chunk // 2)
                continue
            raise
        for lg in logs or []:
            topics = lg.get("topics") or []
            if len(topics) < 3:
                continue
            yield {
                "launch_tx": lg.get("transactionHash"),
                "block": int(lg.get("blockNumber"), 16),
                "token": ("0x" + topics[2][-40:]).lower(),
            }
        log(f"  …blocks {cur}-{end}: {len(logs or [])} TokenLaunched")
        cur = end + 1
        time.sleep(0.02)


def rpc_batch(calls: list[tuple[str, list]], retries: int = 8) -> list:
    payload = [{"jsonrpc": "2.0", "id": i, "method": m, "params": p} for i, (m, p) in enumerate(calls)]
    body = json.dumps(payload)
    last: Exception | None = None
    for attempt in range(retries):
        try:
            req = urllib.request.Request(
                RPC,
                data=body.encode(),
                headers={"Content-Type": "application/json", **UA},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=120) as resp:
                data = json.loads(resp.read())
            if not isinstance(data, list):
                raise RuntimeError(f"unexpected batch type {type(data)}")
            by_id = {item.get("id"): item for item in data}
            out = []
            for i in range(len(calls)):
                item = by_id.get(i) or {}
                out.append(None if item.get("error") else item.get("result"))
            return out
        except Exception as e:
            last = e
            time.sleep((2.0 if getattr(e, "code", 0) == 429 else 0.6) * (attempt + 1))
    raise RuntimeError(f"RPC batch failed: {last}")


def resolve_txs(tx_hashes: list[str], batch_size: int = 40) -> dict[str, dict]:
    out: dict[str, dict] = {}
    total = len(tx_hashes)
    for i in range(0, total, batch_size):
        chunk = tx_hashes[i : i + batch_size]
        try:
            results = rpc_batch([("eth_getTransactionByHash", [h]) for h in chunk])
        except Exception as e:
            log(f"  batch fail @ {i}: {e}")
            results = []
            for h in chunk:
                try:
                    results.append(rpc("eth_getTransactionByHash", [h]))
                except Exception:
                    results.append(None)
        for h, tx in zip(chunk, results):
            if not tx:
                continue
            out[h] = {
                "deployer": (tx.get("from") or "").lower(),
                "value_wei": int(tx.get("value") or "0x0", 16),
            }
        done = min(i + batch_size, total)
        if done % 400 < batch_size or done == total:
            log(f"  …{done}/{total} txs")
        time.sleep(0.04)
    return out


def named_label(addr: str) -> str:
    rev = {v: k for k, v in NAMED.items()}
    return rev.get(addr, addr[2:6])


def main() -> None:
    import argparse

    ap = argparse.ArgumentParser()
    ap.add_argument("--days", type=float, default=4.0)
    args = ap.parse_args()
    OUT.mkdir(parents=True, exist_ok=True)
    since = datetime.now(timezone.utc) - timedelta(days=args.days)
    log(f"census since {since.isoformat()} rpc={rpc_host_label(RPC)}")

    log("dafc txs (RH)…")
    dafc_txs = paginate(BLOCKSCOUT, f"/addresses/{DAFC}/transactions", since)
    dafc_cp = counterparties(dafc_txs, DAFC)
    log(
        f"  dafc txs={len(dafc_txs)} callers={len(dafc_cp['callers'])} "
        f"recips={len(dafc_cp['recips'])} dests={len(dafc_cp['dests'])}"
    )

    log("79fc txs (Base)…")
    x79_txs = paginate(BASE_BS, f"/addresses/{X79}/transactions", since)
    x79_cp = counterparties(x79_txs, X79)
    log(
        f"  79fc txs={len(x79_txs)} callers={len(x79_cp['callers'])} "
        f"recips={len(x79_cp['recips'])} dests={len(x79_cp['dests'])}"
    )

    rail = set()
    for cp in (dafc_cp, x79_cp):
        rail |= cp["callers"] | cp["recips"] | cp["dests"]
    how: dict[str, list[str]] = defaultdict(list)
    for a in dafc_cp["callers"]:
        how[a].append("dafc_caller")
    for a in dafc_cp["recips"]:
        how[a].append("dafc_recip")
    for a in dafc_cp["dests"]:
        how[a].append("dafc_dest")
    for a in x79_cp["callers"]:
        how[a].append("79fc_caller")
    for a in x79_cp["recips"]:
        how[a].append("79fc_recip")
    for a in x79_cp["dests"]:
        how[a].append("79fc_dest")
    log(f"  rail unique={len(rail)}")

    log("Instant TokenLaunched…")
    latest = int(rpc("eth_blockNumber", []), 16)
    from_block = find_block_at_or_before(since)
    events = list(iter_token_launched(from_block, latest))
    log(f"  events={len(events)} blocks {from_block}-{latest}")

    txs = resolve_txs([e["launch_tx"] for e in events])
    cheap = []
    for e in events:
        tx = txs.get(e["launch_tx"]) or {}
        wei = tx.get("value_wei") or 0
        if wei < CHEAP_MIN_WEI or wei > CHEAP_MAX_WEI:
            continue
        dep = tx.get("deployer") or ""
        row = {
            **e,
            "hopper": dep,
            "label": named_label(dep),
            "buy_in_wei": wei,
            "buy_in_eth": round(wei_eth(wei), 6),
            "on_rail": dep in rail,
            "rail": how.get(dep, []),
        }
        cheap.append(row)
    log(f"  cheap Instant={len(cheap)} deployers={len({r['hopper'] for r in cheap})}")

    hit = [r for r in cheap if r["on_rail"]]
    named_set = set(NAMED.values())
    new = [r for r in hit if r["hopper"] not in named_set]
    named_hit = [r for r in hit if r["hopper"] in named_set]
    log(
        f"  ∩ rail={len(hit)} launches / {len({r['hopper'] for r in hit})} hoppers  "
        f"named={len({r['hopper'] for r in named_hit})} new={len({r['hopper'] for r in new})}"
    )

    by_hopper: dict[str, list] = defaultdict(list)
    for r in hit:
        by_hopper[r["hopper"]].append(r)

    census = {
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "since": since.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "days": args.days,
        "from_block": from_block,
        "to_block": latest,
        "dafc_txs": len(dafc_txs),
        "x79_txs": len(x79_txs),
        "rail_unique": len(rail),
        "instant_events": len(events),
        "cheap_instant": len(cheap),
        "cheap_deployers": len({r["hopper"] for r in cheap}),
        "intersect_launches": len(hit),
        "intersect_hoppers": sorted(by_hopper),
        "named_in_window": sorted({r["hopper"] for r in named_hit}),
        "new_hoppers": sorted({r["hopper"] for r in new}),
        "per_hopper": {
            h: {
                "n": len(rows),
                "label": rows[0]["label"],
                "rail": rows[0]["rail"],
                "named": h in named_set,
            }
            for h, rows in by_hopper.items()
        },
    }
    (OUT / "census.json").write_text(json.dumps(census, indent=2))
    (OUT / "new_launch_list.json").write_text(json.dumps(new, indent=2))
    (OUT / "intersect_launch_list.json").write_text(json.dumps(hit, indent=2))
    log(f"wrote {OUT / 'census.json'} new launches={len(new)}")
    for h, meta in sorted(census["per_hopper"].items(), key=lambda kv: (-kv[1]["n"], kv[0])):
        tag = "NAMED" if meta["named"] else "new"
        log(f"  {meta['label']:<6} n={meta['n']:<3} {tag} {h} {meta['rail']}")


if __name__ == "__main__":
    main()
