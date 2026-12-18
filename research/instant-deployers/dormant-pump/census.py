#!/usr/bin/env python3
"""July-27 parked Pons inventory + ≥5 ETH leader drips + second-print births.

Does not touch sniper/ senders.
"""
from __future__ import annotations

import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
OUT = HERE / "out"
OUT.mkdir(parents=True, exist_ok=True)
PROFILE = OUT / "f208_profile.json"

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
ETH_BLOCKSCOUT = "https://eth.blockscout.com/api/v2"
ARKHAM = "https://api.arkm.com"
UA = "degen-dormant-pump/1.0"

PONS_FACTORY = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
PONS_LAUNCHED = "0x1461370115e1c2be79cb529f8cfcbd11316e789d9c6099fc83417b0b4c48c62a"
UNI_V3_SWAP = "0xc42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67"
RELAY_ROUTER = "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f"
POOL_ROUTER = "0xcaf681a66d020601342297493863e78c959e5cb2"

CREATORS = {
    "a37e": "0xa37e33748b54a8bf6b2cbd15f81cf6041c9e7e43",
    "4df5": "0x4df5b5d519743274543e695fe5097dddace17129",
    "30adf7": "0x30adf7c3f41c8899fa5e03ff009df18f0449773a",
    "83b57": "0x83b57a5694d28978723c08a5e8d1359f32167e93",
    "610e": "0x610e95751a3aa0d10d1439662360a93248e206c7",
}
DRIP_WATCH = {
    "a37e": CREATORS["a37e"],
    "e1ac": "0xe1ac2d5200333b9b01602726d3172832aaaaaa8a",
    "83b57": CREATORS["83b57"],
}
F208 = "0xf2081e1d5e657d63f913f2dfea597a348d4ac239"
CC4 = "0xcc4bc7882d5ec4a3716e589ab3d816b61ae47a1a"
SECOND_PRINTS = [
    "0xeff8c4efbf6fcc06e14edfc10684e60f6a5929c0",
    "0xb194f3f6b6f0ee977318a32821def9997175080c",
    "0xb97aedffd2d0e50f4f98fa79e5da6dcdd3cf85b4",
    "0x46957c363f3b16ac92102f4594838b96289d90e0",
    "0xf273c50acb9fbb696beb099d10b4dded53242d7a",
    "0x43d6e141877517f7992e352f5422e3cd464dbee8",
    "0x92fd986db384e32a3499ec0ef87a5b92d88622fc",
]
INFRA = {
    PONS_FACTORY,
    RELAY_ROUTER,
    POOL_ROUTER,
    "0x0000000000000000000000000000000000000000",
    "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0",
    "0x23f8209572b4a1c2ad88a42749e830791fb027f1",
}

# July 27 vintage that aged ~16.5d into the Aug 12–13 f208 tape
VINTAGE_START = datetime(2026, 7, 26, 0, 0, tzinfo=timezone.utc)
VINTAGE_END = datetime(2026, 7, 29, 0, 0, tzinfo=timezone.utc)
FAT_ETH = 5.0


def log(msg: str) -> None:
    print(msg, flush=True)


def load_env_key(name: str) -> str:
    v = os.environ.get(name, "").strip()
    if v:
        return v
    env_path = ROOT / "core" / ".env"
    if env_path.exists():
        for line in env_path.read_text().splitlines():
            line = line.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, val = line.split("=", 1)
            if k == name:
                return val.strip().strip('"').strip("'")
    return ""


def load_rpc() -> str:
    for key in ("ALCHEMY_RPC", "PUBLIC_RPC", "RPC_URL"):
        v = load_env_key(key)
        if v and "REPLACE" not in v:
            return v
    return "https://rpc.mainnet.chain.robinhood.com"


RPC = load_rpc()


def rpc(method: str, params: list, retries: int = 8):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                RPC,
                data=body,
                headers={"Content-Type": "application/json", "User-Agent": UA},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=90) as resp:
                data = json.loads(resp.read())
            if data.get("error"):
                raise RuntimeError(data["error"])
            return data.get("result")
        except Exception as e:
            last = e
            time.sleep((2.0 if getattr(e, "code", None) == 429 else 0.5) * (i + 1))
    raise RuntimeError(f"RPC {method}: {last}")


def rpc_batch(calls: list[tuple[str, list]], retries: int = 6) -> list:
    payload = [{"jsonrpc": "2.0", "id": i, "method": m, "params": p} for i, (m, p) in enumerate(calls)]
    body = json.dumps(payload).encode()
    last = None
    for attempt in range(retries):
        try:
            req = urllib.request.Request(
                RPC,
                data=body,
                headers={"Content-Type": "application/json", "User-Agent": UA},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=120) as resp:
                data = json.loads(resp.read())
            if not isinstance(data, list):
                raise RuntimeError("not a batch list")
            by_id = {item.get("id"): item for item in data}
            return [(by_id.get(i) or {}).get("result") for i in range(len(calls))]
        except Exception as e:
            last = e
            time.sleep(0.8 * (attempt + 1))
    raise RuntimeError(f"batch: {last}")


def http_json(url: str, headers: dict | None = None, retries: int = 6):
    last = None
    hdrs = {"User-Agent": UA, "Accept": "application/json"}
    if headers:
        hdrs.update(headers)
    for i in range(retries):
        try:
            req = urllib.request.Request(url, headers=hdrs)
            with urllib.request.urlopen(req, timeout=45) as resp:
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            last = e
            if e.code in (401, 403, 404):
                if e.code == 404:
                    return None
                raise
            time.sleep(float(e.headers.get("Retry-After") or (1.2 * (i + 1))))
        except Exception as e:
            last = e
            time.sleep(0.4 * (i + 1))
    raise RuntimeError(f"HTTP {url}: {last}")


def topic_addr(topic: str) -> str:
    return ("0x" + topic[-40:]).lower()


def pad_addr(addr: str) -> str:
    return "0x" + addr.lower().replace("0x", "").rjust(64, "0")


def wei_eth(v) -> float:
    try:
        return int(str(v), 0) / 1e18 if str(v).startswith("0x") else int(v) / 1e18
    except Exception:
        return 0.0


def parse_ts(ts: str | None) -> datetime | None:
    if not ts:
        return None
    try:
        return datetime.fromisoformat(ts.replace("Z", "+00:00"))
    except Exception:
        return None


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


def pons_launches(deployers: list[str], from_block: int, to_block: int) -> list[dict]:
    out = []
    pads = [pad_addr(a) for a in deployers]
    cur = from_block
    block_chunk = 80_000
    while cur <= to_block:
        end = min(cur + block_chunk - 1, to_block)
        try:
            logs = rpc(
                "eth_getLogs",
                [
                    {
                        "address": PONS_FACTORY,
                        "fromBlock": hex(cur),
                        "toBlock": hex(end),
                        "topics": [PONS_LAUNCHED, None, pads],
                    }
                ],
            )
        except Exception as e:
            if block_chunk > 5_000:
                log(f"  getLogs {cur}-{end} fail ({e}); shrink")
                block_chunk = max(5_000, block_chunk // 2)
                continue
            raise
        for lg in logs or []:
            topics = lg.get("topics") or []
            if len(topics) < 3:
                continue
            out.append(
                {
                    "tx": (lg.get("transactionHash") or "").lower(),
                    "block": int(lg.get("blockNumber"), 16),
                    "token": topic_addr(topics[1]) if len(topics) > 1 else None,
                    "deployer": topic_addr(topics[2]),
                    # topic3 is Pons helper 0x1f7d7550, not the Uniswap pool.
                    "topic3": topic_addr(topics[3]) if len(topics) > 3 else None,
                }
            )
        log(f"  pons {cur}-{end}: {len(logs or [])} logs (total {len(out)})")
        cur = end + 1
        time.sleep(0.03)
    return out


def first_swap_after(pool: str, from_block: int, to_block: int) -> dict | None:
    """First Uniswap V3 Swap on pool after launch. None = still parked."""
    cur = from_block
    chunk = 2_000_000
    while cur <= to_block:
        end = min(cur + chunk - 1, to_block)
        try:
            logs = rpc(
                "eth_getLogs",
                [
                    {
                        "address": pool,
                        "fromBlock": hex(cur),
                        "toBlock": hex(end),
                        "topics": [UNI_V3_SWAP],
                    }
                ],
            )
        except Exception as e:
            if chunk > 20_000:
                chunk = max(20_000, chunk // 4)
                continue
            log(f"  swap {pool[:10]} {cur}-{end}: {e}")
            return {"error": str(e), "from_block": cur}
        if logs:
            lg = logs[0]
            txh = (lg.get("transactionHash") or "").lower()
            tx = rpc("eth_getTransactionByHash", [txh]) or {}
            return {
                "block": int(lg.get("blockNumber"), 16),
                "tx": txh,
                "buyer": (tx.get("from") or "").lower(),
                "n_in_chunk": len(logs),
            }
        cur = end + 1
        time.sleep(0.02)
    return None


def bs_pages(base: str, path: str, max_pages: int):
    params = None
    for _ in range(max_pages):
        q = f"?{urllib.parse.urlencode(params)}" if params else ""
        data = http_json(f"{base}{path}{q}") or {}
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        if not nxt or not items:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or "").lower()
    return (x or "").lower()


def fat_drips(wallet: str, max_pages: int = 30) -> list[dict]:
    rows = []
    for tx in bs_pages(BLOCKSCOUT, f"/addresses/{wallet}/transactions", max_pages):
        if addr_of(tx.get("from")) != wallet:
            continue
        st = (tx.get("status") or "").lower()
        if st and st not in ("ok", "success", "1"):
            continue
        val = wei_eth(tx.get("value"))
        if val < FAT_ETH:
            continue
        to = addr_of(tx.get("to"))
        rows.append(
            {
                "from": wallet,
                "to": to,
                "eth": round(val, 6),
                "ts": tx.get("timestamp"),
                "tx": tx.get("hash"),
                "method": tx.get("method"),
                "to_is_contract": bool((tx.get("to") or {}).get("is_contract"))
                if isinstance(tx.get("to"), dict)
                else None,
            }
        )
    return rows


def alchemy_first_in(wallet: str) -> dict | None:
    if "alchemy.com" not in RPC:
        return None
    try:
        r = rpc(
            "alchemy_getAssetTransfers",
            [
                {
                    "fromBlock": "0x0",
                    "toBlock": "latest",
                    "toAddress": wallet,
                    "category": ["external", "internal"],
                    "excludeZeroValue": True,
                    "order": "asc",
                    "maxCount": "0x8",
                    "withMetadata": True,
                }
            ],
        )
    except Exception as e:
        log(f"  alchemy first-in {wallet[:10]}: {e}")
        return None
    xfers = (r or {}).get("transfers") or []
    if not xfers:
        return None
    x = xfers[0]
    meta = x.get("metadata") or {}
    return {
        "first_in_ts": meta.get("blockTimestamp"),
        "first_in_tx": x.get("hash"),
        "first_in_from": (x.get("from") or "").lower(),
        "first_in_to": (x.get("to") or "").lower(),
        "first_in_eth": float(x.get("value") or 0),
        "first_in_category": x.get("category"),
        "n_early_ins": len(xfers),
        "early_ins": [
            {
                "from": (t.get("from") or "").lower(),
                "to": (t.get("to") or "").lower(),
                "eth": float(t.get("value") or 0),
                "tx": t.get("hash"),
                "ts": (t.get("metadata") or {}).get("blockTimestamp"),
                "category": t.get("category"),
            }
            for t in xfers
        ],
    }


def birth(wallet: str) -> dict:
    info = http_json(f"{BLOCKSCOUT}/addresses/{wallet}") or {}
    out = {
        "address": wallet,
        "coin_balance_eth": wei_eth(info.get("coin_balance")),
        "is_contract": info.get("is_contract"),
        "tx_count": info.get("transactions_count") or info.get("tx_count"),
        "creation_tx": info.get("creation_tx_hash") or info.get("creation_transaction_hash"),
    }
    first = alchemy_first_in(wallet)
    if first:
        out.update(first)
        to = first.get("first_in_to") or ""
        frm = first.get("first_in_from") or ""
        out["relay_unwrap"] = to == RELAY_ROUTER or frm == RELAY_ROUTER
        if out["relay_unwrap"] and first.get("early_ins"):
            for t in first["early_ins"]:
                if (t.get("from") or "") not in INFRA and (t.get("from") or "") != RELAY_ROUTER:
                    out["bridger"] = t["from"]
                    break
            if not out.get("bridger"):
                out["bridger"] = frm if frm != RELAY_ROUTER else None
        else:
            out["bridger"] = frm
        return out
    ins = [
        t
        for t in bs_pages(BLOCKSCOUT, f"/addresses/{wallet}/transactions", 12)
        if addr_of(t.get("to")) == wallet and wei_eth(t.get("value")) > 0
    ]
    tx = ins[-1] if ins else None
    if not tx:
        return out
    frm = addr_of(tx.get("from"))
    to = addr_of(tx.get("to"))
    out.update(
        {
            "first_in_ts": tx.get("timestamp"),
            "first_in_tx": tx.get("hash"),
            "first_in_from": frm,
            "first_in_to": to,
            "first_in_eth": round(wei_eth(tx.get("value")), 6),
            "first_in_method": tx.get("method"),
            "relay_unwrap": to == RELAY_ROUTER,
            "bridger": frm,
        }
    )
    return out


def arkham_intel(addr: str) -> dict | None:
    key = load_env_key("ARKHAM_API_KEY")
    if not key:
        return None
    try:
        time.sleep(1.15)
        return http_json(
            f"{ARKHAM}/intelligence/address/{addr}",
            headers={"API-Key": key},
        )
    except Exception as e:
        return {"error": str(e)}


def arkham_cps(addr: str, chain: str = "ethereum") -> list:
    key = load_env_key("ARKHAM_API_KEY")
    if not key:
        return []
    try:
        time.sleep(1.15)
        payload = http_json(
            f"{ARKHAM}/transfers/address/{addr}/counterparties?chain={chain}",
            headers={"API-Key": key},
        )
        return payload if isinstance(payload, list) else payload or []
    except Exception as e:
        return [{"error": str(e)}]


def main() -> None:
    now = datetime.now(timezone.utc)
    pumped = set()
    if PROFILE.exists():
        prof = json.loads(PROFILE.read_text())
        for row in prof.get("tokens") or []:
            tok = (row.get("token") or "").lower()
            if tok:
                pumped.add(tok)
    log(f"f208 pumped tokens from profile: {len(pumped)}")

    latest = int(rpc("eth_blockNumber", []), 16)
    from_block = find_block_at_or_before(VINTAGE_START)
    log(f"Pons TokenLaunched {from_block} → {latest} deployers={list(CREATORS)}")
    launches = pons_launches(list(CREATORS.values()), from_block, latest)
    log(f"launches: {len(launches)}")

    blocks = sorted({x["block"] for x in launches})
    blk_ts: dict[int, datetime] = {}
    for i in range(0, len(blocks), 40):
        chunk = blocks[i : i + 40]
        results = rpc_batch([("eth_getBlockByNumber", [hex(b), False]) for b in chunk])
        for b, blk in zip(chunk, results):
            if blk:
                blk_ts[b] = datetime.fromtimestamp(int(blk["timestamp"], 16), tz=timezone.utc)
        time.sleep(0.03)

    rows = []
    for i, lg in enumerate(launches):
        ts = blk_ts.get(lg["block"])
        vintage = bool(ts and VINTAGE_START <= ts < VINTAGE_END)
        tok = lg["token"]
        info = http_json(f"{BLOCKSCOUT}/tokens/{tok}") or {}
        holders = info.get("holders_count") or info.get("holders")
        try:
            holders = int(holders) if holders is not None else None
        except Exception:
            holders = None
        by_f208 = tok in pumped
        rec = {
            "token": tok,
            "symbol": info.get("symbol"),
            "name": info.get("name"),
            "deployer": lg["deployer"],
            "topic3": lg.get("topic3"),
            "launch_block": lg["block"],
            "launch_ts": ts.isoformat() if ts else None,
            "launch_tx": lg["tx"],
            "vintage": vintage,
            "holders": holders,
            "pumped_by_f208_profile": by_f208,
            "status": "pumped_f208" if by_f208 else "unclassified",
        }
        rows.append(rec)
        log(
            f"  {i+1}/{len(launches)} {(info.get('symbol') or '?'):12} "
            f"{rec['status']:14} holders={holders} vintage={vintage} {tok[:12]}"
        )
        time.sleep(0.08)

    by_dep = defaultdict(lambda: {"n": 0, "vintage": 0, "parked": 0, "f208": 0, "other": 0})
    for r in rows:
        d = by_dep[r["deployer"]]
        d["n"] += 1
        if r["vintage"]:
            d["vintage"] += 1
        if r["status"] == "parked":
            d["parked"] += 1
        elif r["status"] == "pumped_f208" or r.get("pumped_by_f208_profile"):
            d["f208"] += 1
        elif r["status"] == "pumped_other":
            d["other"] += 1

    log("\n== INVENTORY ==")
    log(f"  total Pons launches since Jul 26: {len(rows)}")
    log(f"  vintage Jul 26–29: {sum(1 for r in rows if r['vintage'])}")
    log(f"  f208 profile overlap: {sum(1 for r in rows if r['pumped_by_f208_profile'])}")
    log("  (pool classification is refine.py — topic3 is not the pool)")
    for short, addr in CREATORS.items():
        d = by_dep[addr]
        log(f"  {short}: n={d['n']} vintage={d['vintage']} parked={d['parked']} f208={d['f208']} other={d['other']}")

    log("\n== ≥5 ETH DRIPS (newest pages) ==")
    drips = {}
    next_leaders = []
    for name, addr in DRIP_WATCH.items():
        log(f"  {name} {addr[:10]}")
        rows_d = fat_drips(addr)
        drips[name] = rows_d
        log(f"    {len(rows_d)} outs ≥{FAT_ETH} ETH")
        for d in rows_d:
            to = d["to"]
            if not to or to in INFRA or to in set(CREATORS.values()) or to == F208:
                role = "known" if to == F208 or to in set(CREATORS.values()) else "infra"
            else:
                info = http_json(f"{BLOCKSCOUT}/addresses/{to}") or {}
                txn = info.get("transactions_count") or info.get("tx_count") or 0
                try:
                    txn = int(txn)
                except Exception:
                    txn = 0
                bal = wei_eth(info.get("coin_balance"))
                role = "fresh_eoa" if txn <= 8 and not info.get("is_contract") else "eoa"
                if role == "fresh_eoa" and bal >= 1:
                    next_leaders.append({**d, "watch": name, "tx_count": txn, "balance_eth": round(bal, 4)})
                d["to_tx_count"] = txn
                d["to_balance_eth"] = round(bal, 4)
                d["to_is_contract"] = info.get("is_contract")
            log(
                f"    {d.get('ts') or '?':22} {d['eth']:6.2f} ETH → {to[:12]} "
                f"{d.get('to_tx_count', '')} bal={d.get('to_balance_eth', '')}"
            )
            time.sleep(0.08)

    log("\n== SECOND-PRINT BIRTHS ==")
    births = []
    bridgers = defaultdict(list)
    for w in SECOND_PRINTS:
        b = birth(w)
        births.append(b)
        src = b.get("first_in_from")
        if src:
            bridgers[src].append(w)
        log(
            f"  {w[:12]} from={str(b.get('first_in_from'))[:12]} "
            f"to={str(b.get('first_in_to'))[:12]} eth={b.get('first_in_eth')} "
            f"relay={b.get('relay_unwrap')} {b.get('first_in_ts')}"
        )
        time.sleep(0.1)

    log("\n== CC4bc788 / RELAY ==")
    cc4_rh = http_json(f"{BLOCKSCOUT}/addresses/{CC4}") or {}
    cc4_eth = http_json(f"{ETH_BLOCKSCOUT}/addresses/{CC4}") or {}
    cc4_rh_txs = list(bs_pages(BLOCKSCOUT, f"/addresses/{CC4}/transactions", 3))
    cc4_eth_txs = list(bs_pages(ETH_BLOCKSCOUT, f"/addresses/{CC4}/transactions", 4))
    log(f"  robinhood txs={cc4_rh.get('transactions_count')} bal={wei_eth(cc4_rh.get('coin_balance')):.4f}")
    log(f"  ethereum txs={cc4_eth.get('transactions_count')} bal={wei_eth(cc4_eth.get('coin_balance')):.4f}")
    intel = arkham_intel(CC4)
    if intel and not intel.get("error"):
        ent = ((intel.get("arkhamEntity") or intel.get("entity") or {}) if isinstance(intel, dict) else {})
        log(f"  arkham entity={ent}")
    else:
        log(f"  arkham: {intel}")

    extra_bridgers = [a for a in bridgers if a not in {CC4, RELAY_ROUTER}]
    extra_intel = {}
    for a in extra_bridgers[:6]:
        extra_intel[a] = {
            "rh": http_json(f"{BLOCKSCOUT}/addresses/{a}") or {},
            "eth": http_json(f"{ETH_BLOCKSCOUT}/addresses/{a}") or {},
        }
        time.sleep(0.1)

    dest = OUT / "census.json"
    payload = {
        "generated_at": now.isoformat(),
        "f208_pumped_n": len(pumped),
        "inventory": {
            "n_launches": len(rows),
            "n_vintage": sum(1 for r in rows if r["vintage"]),
            "n_f208": sum(1 for r in rows if r["pumped_by_f208_profile"]),
            "by_deployer": {k: by_dep[v] for k, v in CREATORS.items()},
            "tokens": rows,
        },
        "drips_ge_5eth": drips,
        "next_leader_candidates": next_leaders,
        "second_prints": births,
        "bridgers": {k: v for k, v in bridgers.items()},
        "cc4bc788": {
            "address": CC4,
            "robinhood": {
                "tx_count": cc4_rh.get("transactions_count"),
                "balance_eth": wei_eth(cc4_rh.get("coin_balance")),
                "is_contract": cc4_rh.get("is_contract"),
                "recent_txs": [
                    {
                        "hash": t.get("hash"),
                        "ts": t.get("timestamp"),
                        "from": addr_of(t.get("from")),
                        "to": addr_of(t.get("to")),
                        "eth": wei_eth(t.get("value")),
                        "method": t.get("method"),
                    }
                    for t in cc4_rh_txs[:12]
                ],
            },
            "ethereum": {
                "tx_count": cc4_eth.get("transactions_count"),
                "balance_eth": wei_eth(cc4_eth.get("coin_balance")),
                "is_contract": cc4_eth.get("is_contract"),
                "recent_txs": [
                    {
                        "hash": t.get("hash"),
                        "ts": t.get("timestamp"),
                        "from": addr_of(t.get("from")),
                        "to": addr_of(t.get("to")),
                        "eth": wei_eth(t.get("value")),
                        "method": t.get("method"),
                    }
                    for t in cc4_eth_txs[:15]
                ],
            },
            "arkham": intel,
        },
        "extra_bridger_lookup": {
            a: {
                "rh_tx": (extra_intel[a]["rh"] or {}).get("transactions_count"),
                "rh_bal": wei_eth((extra_intel[a]["rh"] or {}).get("coin_balance")),
                "eth_tx": (extra_intel[a]["eth"] or {}).get("transactions_count"),
                "eth_bal": wei_eth((extra_intel[a]["eth"] or {}).get("coin_balance")),
                "eth_is_contract": (extra_intel[a]["eth"] or {}).get("is_contract"),
            }
            for a in extra_bridgers[:6]
        },
    }
    dest.write_text(json.dumps(payload, indent=2, default=str) + "\n")
    log(f"\nwrote {dest}")


if __name__ == "__main__":
    main()
