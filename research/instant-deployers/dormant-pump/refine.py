#!/usr/bin/env python3
"""Fix pool decoding, reclassify parked vs pumped, trace second-print births + CC4."""
from __future__ import annotations

import json
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

import census as C

OUT = C.OUT
CENSUS = OUT / "census.json"

TRANSFER = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"
UNI_V3_SWAP = C.UNI_V3_SWAP
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
POS = "0x73991a25c818bf1f1128deaab1492d45638de0d3"  # shared in every Pons launch tx
LOCKER = "0x736d76699c26d0d966744cae304c000d471f7f35"
PONS_HELPER = "0x1f7d7550b1b028f7571e69a784071f0205fd2efa"
BASE_BS = "https://base.blockscout.com/api/v2"
ETH_BS = C.ETH_BLOCKSCOUT
RH_BS = C.BLOCKSCOUT

LAUNCH_INFRA = {
    C.PONS_FACTORY,
    PONS_HELPER,
    POS,
    LOCKER,
    WETH,
}

F208 = C.F208


def log(msg: str) -> None:
    print(msg, flush=True)


def extract_pool(receipt: dict, token: str) -> str | None:
    token = token.lower()
    addrs = []
    had_swap = None
    for lg in receipt.get("logs") or []:
        a = (lg.get("address") or "").lower()
        if a and a not in addrs:
            addrs.append(a)
        topics = lg.get("topics") or []
        if topics and topics[0].lower() == UNI_V3_SWAP:
            had_swap = a
    extras = [a for a in addrs if a != token and a not in LAUNCH_INFRA]
    pool = had_swap or (extras[0] if extras else None)
    return pool


def transfers_from_pool(token: str, pool: str, from_block: int, to_block: int) -> dict | None:
    cur = from_block
    chunk = 8_000_000
    while cur <= to_block:
        end = min(cur + chunk - 1, to_block)
        try:
            logs = C.rpc(
                "eth_getLogs",
                [
                    {
                        "address": token,
                        "fromBlock": hex(cur),
                        "toBlock": hex(end),
                        "topics": [TRANSFER, C.pad_addr(pool)],
                    }
                ],
            )
        except Exception as e:
            if chunk > 50_000:
                chunk = max(50_000, chunk // 4)
                continue
            return {"error": str(e)}
        if logs:
            lg = logs[0]
            topics = lg.get("topics") or []
            txh = (lg.get("transactionHash") or "").lower()
            tx = C.rpc("eth_getTransactionByHash", [txh]) or {}
            return {
                "block": int(lg.get("blockNumber"), 16),
                "tx": txh,
                "to": C.topic_addr(topics[2]) if len(topics) > 2 else None,
                "buyer": (tx.get("from") or "").lower(),
                "n_in_chunk": len(logs),
            }
        cur = end + 1
        time.sleep(0.02)
    return None


def first_in_internal(wallet: str) -> dict:
    info = C.http_json(f"{RH_BS}/addresses/{wallet}") or {}
    out = {
        "address": wallet,
        "coin_balance_eth": C.wei_eth(info.get("coin_balance")),
        "is_contract": info.get("is_contract"),
    }
    valued = []
    for t in C.bs_pages(RH_BS, f"/addresses/{wallet}/internal-transactions", 8):
        if C.addr_of(t.get("to")) != wallet:
            continue
        if C.wei_eth(t.get("value")) <= 0:
            continue
        valued.append(t)
    # pages are newest-first; last valued on these pages is oldest if we covered birth
    first = valued[-1] if valued else None
    if first:
        txh = first.get("transaction_hash") or first.get("hash")
        outer = C.rpc("eth_getTransactionByHash", [txh]) or {} if txh else {}
        frm = C.addr_of(first.get("from"))
        out.update(
            {
                "first_in_ts": first.get("timestamp"),
                "first_in_tx": txh,
                "first_in_from": frm,
                "first_in_eth": round(C.wei_eth(first.get("value")), 6),
                "first_in_type": first.get("type"),
                "relay_unwrap": frm == C.RELAY_ROUTER,
                "outer_from": (outer.get("from") or "").lower(),
                "outer_to": (outer.get("to") or "").lower(),
                "outer_method": None,
            }
        )
        out["bridger"] = out["outer_from"] if out["relay_unwrap"] else frm
    # native fallback
    if not first:
        ins = [
            t
            for t in C.bs_pages(RH_BS, f"/addresses/{wallet}/transactions", 6)
            if C.addr_of(t.get("to")) == wallet and C.wei_eth(t.get("value")) > 0
        ]
        tx = ins[-1] if ins else None
        if tx:
            frm = C.addr_of(tx.get("from"))
            out.update(
                {
                    "first_in_ts": tx.get("timestamp"),
                    "first_in_tx": tx.get("hash"),
                    "first_in_from": frm,
                    "first_in_eth": round(C.wei_eth(tx.get("value")), 6),
                    "relay_unwrap": False,
                    "outer_from": frm,
                    "outer_to": C.addr_of(tx.get("to")),
                    "bridger": frm,
                }
            )
    return out


def chain_addr(base: str, addr: str, pages: int = 2) -> dict:
    info = C.http_json(f"{base}/addresses/{addr}") or {}
    txs = []
    try:
        for t in C.bs_pages(base, f"/addresses/{addr}/transactions", pages):
            txs.append(
                {
                    "ts": t.get("timestamp"),
                    "from": C.addr_of(t.get("from")),
                    "to": C.addr_of(t.get("to")),
                    "eth": C.wei_eth(t.get("value")),
                    "method": t.get("method"),
                    "hash": t.get("hash"),
                }
            )
    except Exception as e:
        txs = [{"error": str(e)}]
    return {
        "balance_eth": C.wei_eth(info.get("coin_balance")),
        "is_contract": info.get("is_contract"),
        "name": info.get("name"),
        "tx_count": info.get("transactions_count") or info.get("tx_count"),
        "recent": txs[:8],
        "oldest_on_pages": txs[-1] if txs else None,
    }


def main() -> None:
    data = json.loads(CENSUS.read_text())
    tokens = data["inventory"]["tokens"]
    latest = int(C.rpc("eth_blockNumber", []), 16)
    hashes = list(dict.fromkeys(t["launch_tx"] for t in tokens if t.get("launch_tx")))
    log(f"receipts {len(hashes)}")
    recs: dict[str, dict] = {}
    for i in range(0, len(hashes), 25):
        chunk = hashes[i : i + 25]
        results = C.rpc_batch([("eth_getTransactionReceipt", [h]) for h in chunk])
        for h, r in zip(chunk, results):
            if r:
                recs[h.lower()] = r
        log(f"  receipts {i+1}-{i+len(chunk)}")
        time.sleep(0.05)

    by_status = Counter()
    launch_buy = Counter()
    unique_pools = set()
    for i, t in enumerate(tokens):
        rec = recs.get((t.get("launch_tx") or "").lower()) or {}
        pool = extract_pool(rec, t["token"])
        t["pool"] = pool
        unique_pools.add(pool)
        logs = rec.get("logs") or []
        t["launch_n_logs"] = len(logs)
        t["launch_had_swap"] = any(
            ((lg.get("topics") or [""])[0] or "").lower() == UNI_V3_SWAP for lg in logs
        )
        launch_buy[t["launch_had_swap"]] += 1
        fee_to = {LOCKER, POS, PONS_HELPER, C.PONS_FACTORY, WETH}
        if t.get("pumped_by_f208_profile"):
            t["status"] = "pumped_f208"
        elif not pool:
            t["status"] = "no_pool"
            t["first_post_launch_swap"] = None
        else:
            hit = transfers_from_pool(t["token"], pool, t["launch_block"] + 1, latest)
            t["first_post_launch_swap"] = hit
            dest = (hit or {}).get("to") or ""
            buyer = (hit or {}).get("buyer") or ""
            if hit is None:
                t["status"] = "parked"
            elif hit.get("error"):
                t["status"] = "swap_error"
            elif dest in fee_to or buyer in fee_to:
                t["status"] = "fee_only"
            elif buyer == F208:
                t["status"] = "pumped_f208"
            else:
                t["status"] = "pumped_other"
        by_status[t["status"]] += 1
        if (i + 1) % 15 == 0 or i < 4:
            hit = t.get("first_post_launch_swap") or {}
            log(
                f"  {i+1}/{len(tokens)} {t.get('symbol')} {t['status']} "
                f"launch_buy={t['launch_had_swap']} to={str(hit.get('to'))[:12]} "
                f"buyer={str(hit.get('buyer'))[:12]}"
            )

    by_dep = defaultdict(lambda: {"n": 0, "parked": 0, "f208": 0, "other": 0, "launch_buy": 0})
    by_sym = defaultdict(lambda: {"n": 0, "parked": 0, "f208": 0, "other": 0, "launch_buy": 0})
    for t in tokens:
        for bag, key in ((by_dep, t["deployer"]), (by_sym, t.get("symbol") or "?")):
            bag[key]["n"] += 1
            if t["status"] == "parked":
                bag[key]["parked"] += 1
            elif t["status"] in ("pumped_f208",) or t.get("pumped_by_f208_profile"):
                bag[key]["f208"] += 1
            elif t["status"] == "pumped_other":
                bag[key]["other"] += 1
            if t.get("launch_had_swap"):
                bag[key]["launch_buy"] += 1

    inv = data["inventory"]
    inv["n_parked"] = by_status["parked"]
    inv["n_f208"] = by_status["pumped_f208"]
    inv["n_other"] = by_status["pumped_other"]
    inv["n_launch_buy"] = launch_buy[True]
    inv["n_seed_only"] = launch_buy[False]
    inv["unique_pools"] = len({p for p in unique_pools if p})
    inv["by_deployer"] = {
        k: by_dep[v] for k, v in C.CREATORS.items()
    }
    inv["by_symbol"] = dict(by_sym)
    inv["status_counts"] = dict(by_status)
    inv["tokens"] = tokens
    data["inventory"] = inv
    CENSUS.write_text(json.dumps(data, indent=2, default=str) + "\n")
    log(f"  checkpoint inventory → {CENSUS}")

    log("\n== RECLASSIFIED ==")
    log(f"  unique pools {inv['unique_pools']}  statuses {dict(by_status)}")
    log(f"  launch atomic buy {launch_buy[True]}  seed-only {launch_buy[False]}")
    log(f"  parked {inv['n_parked']}  f208 {inv['n_f208']}  other {inv['n_other']}")
    for k, v in by_sym.items():
        log(f"  {k:10} n={v['n']:3} parked={v['parked']:3} f208={v['f208']:2} other={v['other']} launch_buy={v['launch_buy']}")

    log("\n== SECOND-PRINT BIRTHS ==")
    births = []
    for w in C.SECOND_PRINTS:
        b = first_in_internal(w)
        births.append(b)
        log(
            f"  {w[:12]} eth={b.get('first_in_eth')} from={str(b.get('first_in_from'))[:12]} "
            f"outer={str(b.get('outer_from'))[:12]} relay={b.get('relay_unwrap')} {b.get('first_in_ts')}"
        )
        time.sleep(0.1)
    data["second_prints"] = births
    bridgers = defaultdict(list)
    for b in births:
        src = b.get("bridger") or b.get("outer_from")
        if src:
            bridgers[src].append(b["address"])
    data["bridgers"] = dict(bridgers)

    log("\n== CC4 / bridgers on RH + Base + ETH ==")
    addrs = list(dict.fromkeys([C.CC4, *bridgers.keys()]))
    lookup = {}
    for a in addrs:
        log(f"  {a}")
        lookup[a] = {}
        for chain, base, pages in (
            ("robinhood", RH_BS, 2),
            ("base", BASE_BS, 2),
            ("ethereum", ETH_BS, 2),
        ):
            try:
                lookup[a][chain] = chain_addr(base, a, pages)
            except Exception as e:
                lookup[a][chain] = {"error": str(e)}
        def _bal(d):
            if not d or d.get("error"):
                return d.get("error", "?") if d else "?"
            return f"{d.get('balance_eth', 0):.4f}"

        rh = lookup[a].get("robinhood") or {}
        base = lookup[a].get("base") or {}
        eth = lookup[a].get("ethereum") or {}
        log(f"    rh={_bal(rh)}  base={_bal(base)} txs={base.get('tx_count')}  eth={_bal(eth)}")
        if base.get("recent"):
            for t in base["recent"][:4]:
                if t.get("error"):
                    log(f"    base err {t['error']}")
                    break
                log(f"    base {t.get('ts')} {t.get('eth'):.4f} {str(t.get('from'))[:12]} → {str(t.get('to'))[:12]} {t.get('method')}")
        time.sleep(0.15)
    data["cc4bc788"]["multichain"] = lookup.get(C.CC4)
    data["bridger_multichain"] = lookup
    data["refined_at"] = datetime.now(timezone.utc).isoformat()
    data["pool_note"] = (
        "TokenLaunched topic3 is Pons helper 0x1f7d7550, not the Uniswap pool. "
        "Real pool is unique per launch (extracted from launch receipt)."
    )

    CENSUS.write_text(json.dumps(data, indent=2, default=str) + "\n")
    log(f"\nwrote {CENSUS}")


if __name__ == "__main__":
    main()
