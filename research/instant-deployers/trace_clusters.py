#!/usr/bin/env python3
"""24d Pons+Instant launch census + funding-hub trace for seed deployers.

Uses factory logs (not per-wallet spray history) so cadence goes back 24d.
Funding: cached Blockscout txs where present, plus hub wallets.
"""
from __future__ import annotations

import json
import os
import statistics
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import defaultdict
from datetime import datetime, timedelta, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent
OUT = HERE / "out" / "funding-cluster"
OUT.mkdir(parents=True, exist_ok=True)

SEEDS = [
    "0x7217f9a7ba3dcdf47ae84e9e6e4d43c58368bbbf",
    "0x072e4e8a0e3463b00bf93f69a34db4874030819c",
    "0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff",
    "0xe1ac2d5200333b9b01602726d3172832aaaaaa8a",
]
HINT_HUBS = [
    "0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6",
    "0x24f81fed941938f320cdd3aaf5e9301f1665654b",
]

PONS_FACTORY = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
# TokenLaunched-style: token, deployer, pool indexed
PONS_LAUNCHED_TOPIC0 = "0x1461370115e1c2be79cb529f8cfcbd11316e789d9c6099fc83417b0b4c48c62a"
INSTANT_STRATEGY = "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
INSTANT_LAUNCHED_TOPIC0 = "0x3b3d2bafdcae274a232217e1f80ee4305d3af6aa25c8b14b1681bd68d18042a4"

LOOKBACK_DAYS = 24
BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
ARKHAM = "https://api.arkm.com"
UA = "degen-cluster-trace/1.0"


def log(msg: str) -> None:
    print(msg, flush=True)


def load_rpc() -> str:
    for key in ("ALCHEMY_RPC", "PUBLIC_RPC"):
        v = os.environ.get(key, "").strip()
        if v:
            return v
    env = ROOT / "core" / ".env"
    for line in env.read_text().splitlines():
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        if k in ("ALCHEMY_RPC", "PUBLIC_RPC") and v.strip() and "REPLACE" not in v:
            return v.strip()
    return "https://rpc.mainnet.chain.robinhood.com"


RPC = load_rpc()


def load_env_key(name: str) -> str:
    v = os.environ.get(name, "").strip()
    if v:
        return v
    env = ROOT / "core" / ".env"
    for line in env.read_text().splitlines():
        if line.startswith(f"{name}="):
            return line.split("=", 1)[1].strip().strip('"').strip("'")
    return ""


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
            time.sleep((2.0 if getattr(e, "code", None) == 429 else 0.5) * (i + 1))
    raise RuntimeError(f"RPC {method} failed: {last}")


def rpc_batch(calls: list[tuple[str, list]], retries: int = 6) -> list:
    payload = [{"jsonrpc": "2.0", "id": i, "method": m, "params": p} for i, (m, p) in enumerate(calls)]
    body = json.dumps(payload).encode()
    last = None
    for attempt in range(retries):
        try:
            req = urllib.request.Request(
                RPC, data=body, headers={"Content-Type": "application/json", "User-Agent": UA}, method="POST"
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
    raise RuntimeError(f"batch failed: {last}")


def http_json(url: str, *, headers=None, data=None, retries=6):
    hdrs = {"User-Agent": UA, "Accept": "application/json"}
    if headers:
        hdrs.update(headers)
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(url, data=data, headers=hdrs, method="POST" if data else "GET")
            with urllib.request.urlopen(req, timeout=60) as resp:
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            last = e
            if e.code in (401, 403):
                raise RuntimeError(f"{e.code} {url}") from e
            time.sleep(float(e.headers.get("Retry-After") or (1.5 * (i + 1))))
        except Exception as e:
            last = e
            time.sleep(0.5 * (i + 1))
    raise RuntimeError(f"HTTP {url}: {last}")


def topic_addr(topic: str) -> str:
    return ("0x" + topic[-40:]).lower()


def short(a: str) -> str:
    a = a.lower()
    return a[:8] + "…" + a[-4:]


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


def iter_logs(address: str, topic0: str, from_block: int, to_block: int, chunk: int = 40_000):
    cur = from_block
    while cur <= to_block:
        end = min(cur + chunk - 1, to_block)
        try:
            logs = rpc(
                "eth_getLogs",
                [{"address": address, "fromBlock": hex(cur), "toBlock": hex(end), "topics": [topic0]}],
            )
        except Exception as e:
            if chunk > 2_000:
                log(f"  getLogs {cur}-{end} fail ({e}); shrink")
                chunk = max(2_000, chunk // 2)
                continue
            raise
        yield from (logs or [])
        log(f"  …{cur}-{end}: {len(logs or [])} logs")
        cur = end + 1
        time.sleep(0.03)


def ts_iso(block: int, cache: dict[int, str]) -> str:
    if block in cache:
        return cache[block]
    blk = rpc("eth_getBlockByNumber", [hex(block), False])
    ts = int(blk["timestamp"], 16)
    cache[block] = datetime.fromtimestamp(ts, tz=timezone.utc).isoformat().replace("+00:00", "Z")
    return cache[block]


def cadence(rows: list[dict]) -> dict | None:
    times = []
    for r in rows:
        try:
            times.append(datetime.fromisoformat(r["ts"].replace("Z", "+00:00")))
        except Exception:
            pass
    times.sort()
    if len(times) < 2:
        return None
    gaps = [(b - a).total_seconds() / 60.0 for a, b in zip(times, times[1:])]
    gaps.sort()
    return {
        "median_gap_min": round(gaps[len(gaps) // 2], 2),
        "mean_gap_min": round(sum(gaps) / len(gaps), 2),
        "min_gap_min": round(gaps[0], 2),
        "max_gap_min": round(gaps[-1], 2),
    }


def daily(rows: list[dict]) -> list[dict]:
    by = defaultdict(int)
    for r in rows:
        day = (r.get("ts") or "")[:10]
        if len(day) == 10:
            by[day] += 1
    return [{"day": d, "n": by[d]} for d in sorted(by)]


def summarize(rows: list[dict]) -> dict:
    if not rows:
        return {"n": 0}
    rows = sorted(rows, key=lambda r: r["block"])
    vals = [r["eth"] for r in rows if r.get("eth") is not None]
    return {
        "n": len(rows),
        "first": rows[0]["ts"],
        "last": rows[-1]["ts"],
        "median_buy_eth": statistics.median(vals) if vals else None,
        "mean_buy_eth": (sum(vals) / len(vals)) if vals else None,
        "cadence": cadence(rows),
        "daily": daily(rows),
    }


def load_cached_funding(addr: str) -> dict:
    """Native ETH counterparties from cached Blockscout txs + internals."""
    cache = OUT / "cache"
    edges = defaultdict(lambda: {"eth_in": 0.0, "eth_out": 0.0, "n_in": 0, "n_out": 0, "first": None, "last": None})
    INFRA = {
        PONS_FACTORY,
        INSTANT_STRATEGY,
        "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0",
        "0x8366a39cc670b4001a1121b8f6a443a643e40951",
        "0x58daec3116aae6d93017baaea7749052e8a04fa7",
        "0x000000e200088d55c39a11f609e5f667729ad49b",
        "0x736d76699c26d0d966744cae304c000d471f7f35",
        "0x0000000000000000000000000000000000000000",
    }

    def bump(peer, direction, eth, ts):
        if not peer or peer == addr or peer in INFRA or eth < 1e-9:
            return
        rec = edges[peer]
        if direction == "in":
            rec["eth_in"] += eth
            rec["n_in"] += 1
        else:
            rec["eth_out"] += eth
            rec["n_out"] += 1
        if ts:
            rec["first"] = ts if rec["first"] is None or ts < rec["first"] else rec["first"]
            rec["last"] = ts if rec["last"] is None or ts > rec["last"] else rec["last"]

    for kind in ("transactions", "internal-transactions"):
        p = cache / f"{kind}_{addr}.json"
        if not p.exists():
            continue
        items = json.loads(p.read_text()).get("items") or []
        for it in items:
            st = (it.get("status") or "").lower()
            if kind == "transactions" and st and st not in ("ok", "success", "1"):
                continue
            try:
                val = int(str(it.get("value") or 0)) / 1e18
            except Exception:
                val = 0.0
            if val <= 0:
                continue
            frm = ((it.get("from") or {}).get("hash") or "").lower()
            to = ((it.get("to") or {}).get("hash") or "").lower()
            ts = it.get("timestamp")
            method = (it.get("method") or "").lower()
            if method in ("launchtoken", "launchandbuy") or to in INFRA:
                continue
            if not to:  # CREATE instant
                continue
            if frm == addr:
                bump(to, "out", val, ts)
            elif to == addr:
                bump(frm, "in", val, ts)
    peers = []
    for peer, rec in edges.items():
        rec["address"] = peer
        rec["eth_in"] = round(rec["eth_in"], 4)
        rec["eth_out"] = round(rec["eth_out"], 4)
        peers.append(rec)
    peers.sort(key=lambda r: -(r["eth_in"] + r["eth_out"]))
    return {"funders": [p for p in peers if p["eth_in"] >= 0.05][:25], "sweeps": [p for p in peers if p["eth_out"] >= 0.05][:25], "top": peers[:30]}


def bs_pages(path: str, max_pages: int = 40):
    params = None
    pages = 0
    while pages < max_pages:
        q = f"?{urllib.parse.urlencode(params)}" if params else ""
        data = http_json(f"{BLOCKSCOUT}{path}{q}")
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        pages += 1
        if not nxt or not items:
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)


def scan_hub(addr: str) -> dict:
    """Lightweight native in/out for a treasury/relay (no spray)."""
    addr = addr.lower()
    cache_p = OUT / "cache" / f"hub_{addr}.json"
    if cache_p.exists():
        return json.loads(cache_p.read_text())
    edges = defaultdict(lambda: {"eth_in": 0.0, "eth_out": 0.0, "n_in": 0, "n_out": 0, "first": None, "last": None})
    n = 0
    for it in bs_pages(f"/addresses/{addr}/transactions", max_pages=50):
        n += 1
        st = (it.get("status") or "").lower()
        if st and st not in ("ok", "success", "1"):
            continue
        try:
            val = int(str(it.get("value") or 0)) / 1e18
        except Exception:
            val = 0
        if val < 0.05:
            continue
        frm = ((it.get("from") or {}).get("hash") or "").lower()
        to = ((it.get("to") or {}).get("hash") or "").lower()
        ts = it.get("timestamp")
        peer = to if frm == addr else frm
        if not peer or peer == addr:
            continue
        rec = edges[peer]
        if frm == addr:
            rec["eth_out"] += val
            rec["n_out"] += 1
        else:
            rec["eth_in"] += val
            rec["n_in"] += 1
        if ts:
            rec["first"] = ts if rec["first"] is None or ts < rec["first"] else rec["first"]
            rec["last"] = ts if rec["last"] is None or ts > rec["last"] else rec["last"]
    peers = []
    for peer, rec in edges.items():
        rec["address"] = peer
        rec["eth_in"] = round(rec["eth_in"], 4)
        rec["eth_out"] = round(rec["eth_out"], 4)
        peers.append(rec)
    peers.sort(key=lambda r: -(r["eth_in"] + r["eth_out"]))
    out = {"address": addr, "n_scanned": n, "peers": peers[:40], "funders": [p for p in peers if p["eth_in"] >= 0.5][:20], "outs": [p for p in peers if p["eth_out"] >= 0.5][:25]}
    cache_p.parent.mkdir(parents=True, exist_ok=True)
    cache_p.write_text(json.dumps(out, indent=2))
    return out


def flatten_cps(payload: dict) -> list[dict]:
    out = []
    if not isinstance(payload, dict):
        return out
    for chain, rows in payload.items():
        if not isinstance(rows, list):
            continue
        for row in rows:
            ao = row.get("address") or {}
            addr = (ao.get("address") or "").lower()
            if not addr:
                continue
            ent = ao.get("arkhamEntity") or {}
            lab = ao.get("arkhamLabel") or {}
            out.append({
                "address": addr, "chain": chain, "flow": row.get("flow"),
                "usd": row.get("usd") or 0, "tx_count": row.get("transactionCount") or 0,
                "entity_id": ent.get("id"), "entity_name": ent.get("name"),
                "entity_type": ent.get("type"), "label": lab.get("name"),
            })
    out.sort(key=lambda r: -(r["usd"] or 0))
    return out


def main():
    since = datetime.now(timezone.utc) - timedelta(days=LOOKBACK_DAYS)
    log(f"24d census since {since.isoformat()}")
    log(f"rpc={RPC.split('/v2/')[0] + '/v2/<redacted>' if '/v2/' in RPC else RPC}")

    pons_cache = OUT / "pons_launches_24d.json"
    inst_cache = HERE / "out" / "events_7d.json"

    if pons_cache.exists():
        pons_wrap = json.loads(pons_cache.read_text())
        pons_events = pons_wrap["events"]
        log(f"loaded {len(pons_events)} cached Pons launches")
        from_block = pons_wrap.get("from_block")
        to_block = pons_wrap.get("to_block")
    else:
        log("Resolving from-block…")
        from_block = find_block_at_or_before(since)
        to_block = int(rpc("eth_blockNumber", []), 16)
        log(f"  from={from_block} to={to_block}")
        pons_events = []
        seen = set()
        for lg in iter_logs(PONS_FACTORY, PONS_LAUNCHED_TOPIC0, from_block, to_block):
            topics = lg.get("topics") or []
            if len(topics) < 3:
                continue
            key = (lg.get("transactionHash"), topics[1])
            if key in seen:
                continue
            seen.add(key)
            pons_events.append({
                "tx": lg.get("transactionHash"),
                "block": int(lg.get("blockNumber"), 16),
                "token": topic_addr(topics[1]),
                "deployer": topic_addr(topics[2]),
                "pool": topic_addr(topics[3]) if len(topics) > 3 else None,
                "venue": "pons",
            })
        pons_cache.write_text(json.dumps({"from_block": from_block, "to_block": to_block, "events": pons_events}))
        log(f"Pons launches: {len(pons_events)}")

    # Instant: reuse 7d event cache (Instant live since ~Aug 5)
    inst_events = []
    if inst_cache.exists():
        raw = json.loads(inst_cache.read_text())
        for ev in raw.get("events") or []:
            inst_events.append({
                "tx": ev["transaction_hash"],
                "block": ev["block_number"],
                "token": ev["token"],
                "deployer": None,  # filled from 7d deployer file if present
                "venue": "instant",
            })
        log(f"Instant events from 7d cache: {len(inst_events)}")

    inst_by_tx = {}
    inst_dep_path = HERE / "out" / "instant_deployers_7d.json"
    if inst_dep_path.exists():
        inst_full = json.loads(inst_dep_path.read_text())
        for row in inst_full.get("launches") or []:
            inst_by_tx[row["transaction_hash"].lower()] = row
        # if no launches array, map from deployers examples only — fall back to resolving seed txs
        log(f"Instant resolved launches in file: {len(inst_by_tx)}")

    # Attach instant deployers
    if inst_by_tx:
        for ev in inst_events:
            meta = inst_by_tx.get((ev["tx"] or "").lower())
            if meta:
                ev["deployer"] = meta.get("deployer")
                ev["eth"] = meta.get("tx_value_eth")
    else:
        # resolve Instant txs that belong to seeds only via getTransaction
        need = [e["tx"] for e in inst_events]
        log(f"Resolving {len(need)} Instant txs for deployer…")
        # too many — skip full resolve; use deployer file stats instead
        pass

    # Resolve ETH value + timestamp for seed Pons launches (and a few extra)
    seeds = [a.lower() for a in SEEDS]
    seed_pons = [e for e in pons_events if e["deployer"] in seeds]
    log(f"Seed Pons launches in 24d: {len(seed_pons)}")

    # timestamps: unique blocks for seed events
    ts_cache: dict[int, str] = {}
    need_blocks = sorted({e["block"] for e in seed_pons})
    log(f"Resolving {len(need_blocks)} seed Pons block timestamps")
    for i in range(0, len(need_blocks), 40):
        chunk = need_blocks[i : i + 40]
        try:
            results = rpc_batch([("eth_getBlockByNumber", [hex(b), False]) for b in chunk])
        except Exception:
            results = [rpc("eth_getBlockByNumber", [hex(b), False]) for b in chunk]
        for b, blk in zip(chunk, results):
            if not blk:
                continue
            ts = int(blk["timestamp"], 16)
            ts_cache[b] = datetime.fromtimestamp(ts, tz=timezone.utc).isoformat().replace("+00:00", "Z")
        time.sleep(0.04)

    # tx values for seed pons
    need_txs = [e["tx"] for e in seed_pons]
    tx_val = {}
    log(f"Resolving {len(need_txs)} seed Pons tx values")
    for i in range(0, len(need_txs), 40):
        chunk = need_txs[i : i + 40]
        try:
            results = rpc_batch([("eth_getTransactionByHash", [h]) for h in chunk])
        except Exception:
            results = [rpc("eth_getTransactionByHash", [h]) for h in chunk]
        for h, tx in zip(chunk, results):
            if not tx:
                continue
            tx_val[h.lower()] = int(tx.get("value") or "0x0", 16) / 1e18
        time.sleep(0.04)

    for e in seed_pons:
        e["ts"] = ts_cache.get(e["block"])
        e["eth"] = tx_val.get((e["tx"] or "").lower())

    # Instant seed rows from deployer file
    seed_instant = []
    if inst_dep_path.exists():
        inst_full = json.loads(inst_dep_path.read_text())
        by_dep = {d["deployer"].lower(): d for d in inst_full.get("deployers") or []}
        launches = inst_full.get("launches") or []
        if launches:
            for row in launches:
                if (row.get("deployer") or "").lower() in seeds:
                    blk = row["block_number"]
                    seed_instant.append({
                        "tx": row["transaction_hash"],
                        "block": blk,
                        "token": row["token"],
                        "deployer": row["deployer"].lower(),
                        "eth": row.get("tx_value_eth"),
                        "ts": None,
                        "venue": "instant",
                    })
        else:
            # only aggregates
            pass

    # timestamps for instant seed launches
    if seed_instant:
        need_b = sorted({e["block"] for e in seed_instant if not e.get("ts")})
        log(f"Resolving {len(need_b)} Instant seed timestamps")
        for i in range(0, len(need_b), 40):
            chunk = need_b[i : i + 40]
            try:
                results = rpc_batch([("eth_getBlockByNumber", [hex(b), False]) for b in chunk])
            except Exception:
                results = [rpc("eth_getBlockByNumber", [hex(b), False]) for b in chunk]
            for b, blk in zip(chunk, results):
                if not blk:
                    continue
                ts = int(blk["timestamp"], 16)
                ts_cache[b] = datetime.fromtimestamp(ts, tz=timezone.utc).isoformat().replace("+00:00", "Z")
            time.sleep(0.04)
        for e in seed_instant:
            e["ts"] = ts_cache.get(e["block"])

    # If no per-launch instant rows, use cached CREATE classification from Blockscout
    if not seed_instant:
        log("No Instant launches array — using Blockscout CREATE cache")
        for addr in seeds:
            p = OUT / "cache" / f"transactions_{addr}.json"
            if not p.exists():
                continue
            for it in json.loads(p.read_text()).get("items") or []:
                to = it.get("to")
                frm = ((it.get("from") or {}).get("hash") or "").lower()
                try:
                    val = int(str(it.get("value") or 0)) / 1e18
                except Exception:
                    val = 0
                if (not to) and frm == addr and val >= 1.0:
                    seed_instant.append({
                        "tx": it.get("hash"),
                        "block": it.get("block_number") or it.get("block"),
                        "token": None,
                        "deployer": addr,
                        "eth": val,
                        "ts": it.get("timestamp"),
                        "venue": "instant",
                    })

    # Pons deployer leaderboard (24d)
    pons_by = defaultdict(list)
    for e in pons_events:
        pons_by[e["deployer"]].append(e)
    pons_rank = sorted(((d, len(rows)) for d, rows in pons_by.items()), key=lambda x: -x[1])
    log(f"Pons unique deployers 24d: {len(pons_rank)} launches={len(pons_events)}")
    for d, n in pons_rank[:15]:
        flag = " SEED" if d in seeds else ""
        log(f"  {short(d)} {n:4d}{flag}")

    profiles = {}
    for addr in seeds:
        pons_rows = [e for e in seed_pons if e["deployer"] == addr]
        inst_rows = [e for e in seed_instant if e["deployer"] == addr]
        funding = load_cached_funding(addr)
        profiles[addr] = {
            "address": addr,
            "pons": summarize(pons_rows),
            "instant": summarize(inst_rows),
            "funding": funding,
            "venue_pattern": _pattern(summarize(pons_rows), summarize(inst_rows)),
        }
        p = profiles[addr]
        log(f"\n{short(addr)} pons={p['pons'].get('n',0)} instant={p['instant'].get('n',0)} {p['venue_pattern']}")
        log(f"  pons {p['pons'].get('first')} → {p['pons'].get('last')} med={p['pons'].get('median_buy_eth')} cad={p['pons'].get('cadence')}")
        log(f"  inst {p['instant'].get('first')} → {p['instant'].get('last')} med={p['instant'].get('median_buy_eth')} cad={p['instant'].get('cadence')}")
        for f in (funding.get("funders") or [])[:5]:
            log(f"    IN  {short(f['address'])} {f['eth_in']:.2f} n={f['n_in']}")
        for s in (funding.get("sweeps") or [])[:5]:
            log(f"    OUT {short(s['address'])} {s['eth_out']:.2f} n={s['n_out']}")

    # Hubs
    log("\n== Hubs ==")
    hubs = {}
    extra_hubs = []
    for addr in seeds:
        for f in profiles[addr]["funding"].get("funders") or []:
            # injector: large in, not spray-shaped
            if f["eth_in"] >= 8 and f["n_in"] <= 8:
                extra_hubs.append(f["address"])
    hub_scan = list(dict.fromkeys([a.lower() for a in HINT_HUBS] + extra_hubs))[:8]
    for a in hub_scan:
        log(f"  scanning hub {short(a)}")
        hubs[a] = scan_hub(a)
        log(f"    peers={len(hubs[a]['peers'])} outs={len(hubs[a]['outs'])} funders={len(hubs[a]['funders'])}")
        for o in hubs[a]["outs"][:8]:
            is_seed = o["address"] in seeds
            is_pons = o["address"] in pons_by
            log(f"      → {short(o['address'])} {o['eth_out']:.2f} ETH n={o['n_out']} seed={is_seed} pons_n={len(pons_by.get(o['address'],()))}")

    # Which hub outs are Pons/Instant deployers?
    sibling = []
    inst_index = {}
    if inst_dep_path.exists():
        inst_index = {d["deployer"].lower(): d for d in json.loads(inst_dep_path.read_text()).get("deployers") or []}
    seen_sib = set(seeds)
    for hub_addr, h in hubs.items():
        for o in h["outs"] + h["funders"]:
            a = o["address"]
            if a in seen_sib:
                continue
            pn = len(pons_by.get(a, ()))
            inst = inst_index.get(a)
            if pn >= 1 or (inst and inst.get("instant_launches", 0) >= 1):
                seen_sib.add(a)
                sibling.append({
                    "address": a,
                    "pons_24d": pn,
                    "instant_7d": (inst or {}).get("instant_launches", 0),
                    "via_hub": hub_addr,
                    "eth_from_hub": o.get("eth_out") or o.get("eth_in"),
                })
    sibling.sort(key=lambda r: -(r["pons_24d"] + r["instant_7d"]))
    log(f"\nSiblings via hubs: {len(sibling)}")
    for s in sibling[:20]:
        log(f"  {short(s['address'])} pons24={s['pons_24d']} inst7={s['instant_7d']} via={short(s['via_hub'])}")

    # Shared counterparties among seeds
    touch = defaultdict(set)
    for s in seeds:
        for p in (profiles[s]["funding"].get("top") or []):
            if p["eth_in"] + p["eth_out"] >= 0.05:
                touch[p["address"]].add(s)
    shared = [{"address": a, "seeds": sorted(ss), "n": len(ss)} for a, ss in touch.items() if len(ss) >= 2]
    shared.sort(key=lambda r: -r["n"])
    log(f"\nShared counterparties: {len(shared)}")
    for s in shared[:15]:
        log(f"  {short(s['address'])} n={s['n']} {[short(x) for x in s['seeds']]}")

    # Arkham
    roster = list(dict.fromkeys(seeds + [a.lower() for a in HINT_HUBS] + [s["address"] for s in sibling[:10]]))[:24]
    arkham_intel = {}
    arkham_cps = {}
    key = load_env_key("ARKHAM_API_KEY")
    if key:
        log(f"\n== Arkham ({len(roster)}) ==")
        try:
            time.sleep(1.1)
            batch = http_json(
                f"{ARKHAM}/intelligence/address/batch/all",
                headers={"API-Key": key, "Content-Type": "application/json"},
                data=json.dumps({"addresses": roster}).encode(),
            )
            blob = batch.get("addresses") if isinstance(batch, dict) and "addresses" in batch else batch
            if isinstance(blob, dict):
                for k, v in blob.items():
                    if isinstance(k, str):
                        arkham_intel[k.lower()] = v if isinstance(v, dict) else {"raw": v}
            log(f"  intel {len(arkham_intel)}")
        except Exception as e:
            log(f"  intel fail {e}")
        for a in seeds + [x.lower() for x in HINT_HUBS]:
            try:
                time.sleep(1.15)
                cps = http_json(
                    f"{ARKHAM}/counterparties/address/{a}?limit=40&usdGte=50",
                    headers={"API-Key": key},
                )
                arkham_cps[a] = flatten_cps(cps)
                log(f"  cps {short(a)} n={len(arkham_cps[a])}")
                for c in arkham_cps[a][:4]:
                    tag = c["entity_name"] or c["label"] or "unlabeled"
                    log(f"      {short(c['address'])} ${c['usd']:.0f} {c['flow']} {c['chain']} {tag}")
            except Exception as e:
                log(f"  cps {short(a)} fail {e}")
                arkham_cps[a] = []

    report = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "lookback_days": LOOKBACK_DAYS,
        "pons_launches_24d": len(pons_events),
        "pons_deployers_24d": len(pons_rank),
        "pons_leaderboard": [{"address": d, "n": n, "seed": d in seeds} for d, n in pons_rank[:40]],
        "profiles": profiles,
        "hubs": hubs,
        "siblings": sibling,
        "shared_counterparties": shared,
        "arkham_intel": {k: _slim_intel(v) for k, v in arkham_intel.items()},
        "arkham_counterparties": arkham_cps,
        "seed_pons_launches": seed_pons,
        "seed_instant_launches": seed_instant,
    }
    (OUT / "cluster.json").write_text(json.dumps(report, indent=2, default=str))
    log(f"\nWrote {OUT / 'cluster.json'}")


def _pattern(pons: dict, inst: dict) -> str:
    pn, inn = pons.get("n") or 0, inst.get("n") or 0
    if pn and inn:
        pf, pl = pons.get("first"), pons.get("last")
        iff, il = inst.get("first"), inst.get("last")
        if pl and iff and pl < iff:
            return "pons → instant"
        if il and pf and il < pf:
            return "instant → pons"
        return "both venues overlapping"
    if pn:
        return "pons-only"
    if inn:
        return "instant-only"
    return "no launches in window"


def _slim_intel(v: dict) -> dict:
    if not isinstance(v, dict):
        return {}
    if "arkhamEntity" in v or "arkhamLabel" in v:
        ent = v.get("arkhamEntity") or {}
        lab = v.get("arkhamLabel") or {}
        return {"entity_id": ent.get("id"), "entity_name": ent.get("name"), "entity_type": ent.get("type"), "label": lab.get("name"), "chain": v.get("chain")}
    for x in v.values():
        if isinstance(x, dict) and (x.get("arkhamEntity") or x.get("arkhamLabel")):
            return _slim_intel(x)
    return {}


if __name__ == "__main__":
    main()
