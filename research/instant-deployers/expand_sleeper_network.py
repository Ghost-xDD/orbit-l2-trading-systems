#!/usr/bin/env python3
"""Trace sleeper-creator funding → new identities for the Instant/Pons industrial desk.

Starts from July-27 parked-inventory creators + known pumpers, follows native
ETH ≥2 (drips) / ≥1 (funders), then 3d Instant TokenLaunched senders. Does not
mutate cluster-watch state. Read-only Blockscout + RPC.

Usage:
    python3 expand_sleeper_network.py
"""
from __future__ import annotations

import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import defaultdict
from datetime import datetime, timedelta, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
OUT = HERE / "out" / "sleeper-network"
CACHE = OUT / "cache"
OUT.mkdir(parents=True, exist_ok=True)
CACHE.mkdir(parents=True, exist_ok=True)
ROSTER_PATH = HERE / "cluster-watch" / "roster.json"

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-sleeper-network/1.0"

PONS_FACTORY = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
INSTANT_LAUNCHER = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
INSTANT_STRATEGY = "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
PONS_LAUNCHED = "0x1461370115e1c2be79cb529f8cfcbd11316e789d9c6099fc83417b0b4c48c62a"
INSTANT_LAUNCHED = "0x3b3d2bafdcae274a232217e1f80ee4305d3af6aa25c8b14b1681bd68d18042a4"
RELAY_ROUTER = "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f"
POOL_ROUTER = "0xcaf681a66d020601342297493863e78c959e5cb2"

LOOKBACK_DAYS = 30
MIN_FUND = 1.0
MIN_DRIP = 2.0
FAT_DRIP = 4.5
MAX_PAGES_SEED = 60
MAX_PAGES_HOP = 35
MAX_HOP2 = 48

INFRA = {
    PONS_FACTORY,
    INSTANT_LAUNCHER,
    INSTANT_STRATEGY,
    RELAY_ROUTER,
    POOL_ROUTER,
    "0x8366a39cc670b4001a1121b8f6a443a643e40951",
    "0x58daec3116aae6d93017baaea7749052e8a04fa7",
    "0x000000e200088d55c39a11f609e5f667729ad49b",
    "0x736d76699c26d0d966744cae304c000d471f7f35",
    "0x0000000000000000000000000000000000000000",
    "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
    "0x8876789976decbfcbbbe364623c63652db8c0904",
    "0x0bd7d308f8e1639fab988df18a8011f41eacad73",
}

# July-27 sleeper creators + pump treasuries + known joints (handoff 2026-08-13)
LABELED = {
    "0xa37e33748b54a8bf6b2cbd15f81cf6041c9e7e43": "sleeper-creator-a37e",
    "0x4df5b5d519743274543e695fe5097dddace17129": "sleeper-creator-4df5",
    "0x30adf7c3f41c8899fa5e03ff009df18f0449773a": "sleeper-creator-30adf7",
    "0x83b57a5694d28978723c08a5e8d1359f32167e93": "sleeper-creator-83b57",
    "0x610e95751a3aa0d10d1439662360a93248e206c7": "sleeper-creator-610e",
    "0xecb429d40bde67bac0f3c8806e5a0f402134eb72": "sleeper-creator-ecb429",
    "0xf2081e1d5e657d63f913f2dfea597a348d4ac239": "pumper-f208",
    "0x4e75fa856209c84abf47f5afbb2d4e06dc75dad8": "pumper-4e75",
    "0x8afa869e6fc12a9b93d672cf0b06c87415cac421": "joint-8afa",
    "0xb8a02aacc313283bdce72e6e1a4e35b893f567fe": "joint-b8a02",
    "0xe1ac2d5200333b9b01602726d3172832aaaaaa8a": "seed-e1ac",
}


def log(msg: str) -> None:
    print(msg, flush=True)


def short(a: str) -> str:
    a = (a or "").lower()
    return a[:8] + "…" + a[-4:] if len(a) >= 12 else a


def wei_eth(v) -> float:
    try:
        s = str(v)
        return (int(s, 16) if s.startswith("0x") else int(s)) / 1e18
    except Exception:
        return 0.0


def parse_ts(ts: str | None) -> datetime | None:
    if not ts:
        return None
    try:
        return datetime.fromisoformat(ts.replace("Z", "+00:00"))
    except Exception:
        return None


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or "").lower()
    return (x or "").lower()


def load_rpc() -> str:
    for key in ("ALCHEMY_RPC", "PUBLIC_RPC", "RPC_URL"):
        v = os.environ.get(key, "").strip()
        if v and "REPLACE" not in v:
            return v
    env = ROOT / "core" / ".env"
    if env.exists():
        for line in env.read_text().splitlines():
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, val = line.split("=", 1)
            if k in ("ALCHEMY_RPC", "PUBLIC_RPC") and val.strip() and "REPLACE" not in val:
                return val.strip()
    return "https://rpc.mainnet.chain.robinhood.com"


RPC = load_rpc()
CUTOFF = datetime.now(timezone.utc) - timedelta(days=LOOKBACK_DAYS)


def http_json(url: str, retries: int = 6):
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                url, headers={"User-Agent": UA, "Accept": "application/json"}
            )
            with urllib.request.urlopen(req, timeout=45) as resp:
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            last = e
            if e.code in (401, 403):
                raise
            if e.code == 404:
                return None
            time.sleep(float(e.headers.get("Retry-After") or (1.3 * (i + 1))))
        except Exception as e:
            last = e
            time.sleep(0.5 * (i + 1))
    raise RuntimeError(f"HTTP {url}: {last}")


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


def pad_addr(addr: str) -> str:
    return "0x" + addr.lower().replace("0x", "").rjust(64, "0")


def topic_addr(topic: str) -> str:
    return ("0x" + topic[-40:]).lower()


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


def bs_pages(path: str, max_pages: int, cutoff: datetime | None = None):
    params = None
    for _ in range(max_pages):
        q = f"?{urllib.parse.urlencode(params)}" if params else ""
        data = http_json(f"{BLOCKSCOUT}{path}{q}") or {}
        items = data.get("items") or []
        if not items:
            return
        hit_cutoff = False
        for it in items:
            ts = parse_ts(it.get("timestamp"))
            if cutoff and ts and ts < cutoff:
                hit_cutoff = True
                continue
            yield it
        nxt = data.get("next_page_params")
        if hit_cutoff or not nxt:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)


def addr_info(addr: str) -> dict:
    p = CACHE / f"info_{addr.lower()}.json"
    if p.exists() and (time.time() - p.stat().st_mtime) < 6 * 3600:
        return json.loads(p.read_text())
    info = http_json(f"{BLOCKSCOUT}/addresses/{addr}") or {}
    slim = {
        "address": addr.lower(),
        "is_contract": info.get("is_contract"),
        "name": info.get("name") or info.get("ens_domain_name"),
        "balance_eth": round(wei_eth(info.get("coin_balance") or 0), 6),
        "tx_count": info.get("transactions_count") or info.get("tx_count") or 0,
        "error": info.get("error"),
    }
    p.write_text(json.dumps(slim))
    return slim


def profile_flows(addr: str, max_pages: int) -> dict:
    """Native ETH counterparties. Skips infra + spray-sized dust."""
    addr = addr.lower()
    p = CACHE / f"flows_{addr}.json"
    if p.exists() and (time.time() - p.stat().st_mtime) < 4 * 3600:
        return json.loads(p.read_text())

    edges = defaultdict(
        lambda: {
            "eth_in": 0.0,
            "eth_out": 0.0,
            "n_in": 0,
            "n_out": 0,
            "first": None,
            "last": None,
            "in_samples": [],
            "out_samples": [],
        }
    )
    n = 0
    first_ts = last_ts = None
    fat_outs: list[dict] = []

    def bump(peer, direction, eth, ts, txh):
        if not peer or peer == addr or peer in INFRA or eth < 0.05:
            return
        rec = edges[peer]
        if direction == "in":
            rec["eth_in"] += eth
            rec["n_in"] += 1
            if len(rec["in_samples"]) < 4:
                rec["in_samples"].append({"eth": round(eth, 4), "ts": ts, "tx": txh})
        else:
            rec["eth_out"] += eth
            rec["n_out"] += 1
            if len(rec["out_samples"]) < 4:
                rec["out_samples"].append({"eth": round(eth, 4), "ts": ts, "tx": txh})
        if ts:
            rec["first"] = ts if rec["first"] is None or ts < rec["first"] else rec["first"]
            rec["last"] = ts if rec["last"] is None or ts > rec["last"] else rec["last"]

    for tx in bs_pages(f"/addresses/{addr}/transactions", max_pages, CUTOFF):
        n += 1
        st = (tx.get("status") or "").lower()
        if st and st not in ("ok", "success", "1"):
            continue
        ts = tx.get("timestamp")
        if ts:
            first_ts = ts if first_ts is None or ts < first_ts else first_ts
            last_ts = ts if last_ts is None or ts > last_ts else last_ts
        val = wei_eth(tx.get("value"))
        if val < 0.05:
            continue
        frm = addr_of(tx.get("from"))
        to = addr_of(tx.get("to"))
        txh = tx.get("hash")
        method = tx.get("method") or ""
        if to in INFRA or frm in INFRA:
            continue
        if not to:  # CREATE Instant
            continue
        if frm == addr:
            bump(to, "out", val, ts, txh)
            if val >= MIN_DRIP:
                fat_outs.append(
                    {
                        "to": to,
                        "eth": round(val, 4),
                        "ts": ts,
                        "tx": txh,
                        "method": method,
                    }
                )
        elif to == addr:
            bump(frm, "in", val, ts, txh)

    peers = []
    for peer, rec in edges.items():
        rec["address"] = peer
        rec["eth_in"] = round(rec["eth_in"], 4)
        rec["eth_out"] = round(rec["eth_out"], 4)
        peers.append(rec)
    peers.sort(key=lambda r: -(r["eth_in"] + r["eth_out"]))
    fat_outs.sort(key=lambda r: r["ts"] or "", reverse=True)
    out = {
        "address": addr,
        "n_scanned": n,
        "first_tx_ts": first_ts,
        "last_tx_ts": last_ts,
        "funders": [p for p in peers if p["eth_in"] >= MIN_FUND],
        "drips": [p for p in peers if p["eth_out"] >= MIN_DRIP],
        "fat_outs": [o for o in fat_outs if o["eth"] >= FAT_DRIP][:40],
        "all_drip_txs": fat_outs[:80],
        "top_peers": peers[:25],
    }
    p.write_text(json.dumps(out, default=str))
    return out


def pons_counts(deployers: list[str], from_block: int, to_block: int) -> dict[str, dict]:
    counts: dict[str, dict] = {}
    chunk_addrs = 12
    for i in range(0, len(deployers), chunk_addrs):
        group = [a for a in deployers[i : i + chunk_addrs] if a]
        if not group:
            continue
        pads = [pad_addr(a) for a in group]
        cur = from_block
        block_chunk = 80_000
        n_logs = 0
        while cur <= to_block:
            end = min(cur + block_chunk - 1, to_block)
            try:
                batch = rpc(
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
                    log(f"  pons getLogs {cur}-{end} fail ({e}); shrink")
                    block_chunk = max(5_000, block_chunk // 2)
                    continue
                raise
            for lg in batch or []:
                n_logs += 1
                topics = lg.get("topics") or []
                if len(topics) < 3:
                    continue
                dep = topic_addr(topics[2])
                blk = int(lg.get("blockNumber"), 16)
                rec = counts.setdefault(dep, {"n": 0, "last_block": 0, "last_tx": None})
                rec["n"] += 1
                if blk >= rec["last_block"]:
                    rec["last_block"] = blk
                    rec["last_tx"] = lg.get("transactionHash")
            cur = end + 1
            time.sleep(0.03)
        log(f"  pons {i}-{i+len(group)-1}: {n_logs} logs")
    return counts


def instant_by_deployer(from_block: int, to_block: int) -> dict[str, dict]:
    logs = []
    cur = from_block
    block_chunk = 50_000
    while cur <= to_block:
        end = min(cur + block_chunk - 1, to_block)
        try:
            batch = rpc(
                "eth_getLogs",
                [
                    {
                        "address": INSTANT_STRATEGY,
                        "fromBlock": hex(cur),
                        "toBlock": hex(end),
                        "topics": [INSTANT_LAUNCHED],
                    }
                ],
            )
        except Exception as e:
            if block_chunk > 2_000:
                log(f"  instant getLogs {cur}-{end} fail ({e}); shrink")
                block_chunk = max(2_000, block_chunk // 2)
                continue
            raise
        logs.extend(batch or [])
        cur = end + 1
        time.sleep(0.03)
    log(f"  instant events {len(logs)}")
    hashes = list(
        dict.fromkeys((lg.get("transactionHash") or "").lower() for lg in logs if lg.get("transactionHash"))
    )
    froms: dict[str, str] = {}
    vals: dict[str, float] = {}
    for i in range(0, len(hashes), 40):
        chunk = hashes[i : i + 40]
        results = rpc_batch([("eth_getTransactionByHash", [h]) for h in chunk])
        for h, tx in zip(chunk, results):
            if not tx:
                continue
            froms[h] = (tx.get("from") or "").lower()
            vals[h] = wei_eth(tx.get("value") or "0x0")
        time.sleep(0.03)
    counts: dict[str, dict] = {}
    for lg in logs:
        txh = (lg.get("transactionHash") or "").lower()
        dep = froms.get(txh)
        if not dep:
            continue
        blk = int(lg.get("blockNumber"), 16)
        rec = counts.setdefault(
            dep, {"n": 0, "last_block": 0, "last_tx": None, "eth": 0.0, "vals": []}
        )
        rec["n"] += 1
        rec["eth"] += vals.get(txh) or 0
        rec["vals"].append(vals.get(txh) or 0)
        if blk >= rec["last_block"]:
            rec["last_block"] = blk
            rec["last_tx"] = txh
    for rec in counts.values():
        rec["eth"] = round(rec["eth"], 4)
        rec["median_eth"] = round(sorted(rec["vals"])[len(rec["vals"]) // 2], 4) if rec["vals"] else None
        rec.pop("vals", None)
    return counts


def load_known() -> tuple[set[str], dict, dict]:
    roster = json.loads(ROSTER_PATH.read_text())
    known = set()
    hubs = {}
    for h in roster.get("hubs") or []:
        a = (h.get("address") or "").lower()
        known.add(a)
        hubs[a] = h.get("role") or "hub"
    for group in ("seeds", "siblings"):
        for row in roster.get(group) or []:
            known.add((row.get("address") or "").lower())
    known |= set(LABELED)
    known |= set(INFRA)
    return known, hubs, roster


def classify_eoa(addr: str, info: dict, flows: dict, known: set[str], hubs: dict, inst: dict, pons: dict) -> str:
    a = addr.lower()
    if a in INFRA:
        return "infra"
    if a in hubs:
        return "hub"
    if a in LABELED:
        return LABELED[a].split("-")[0]
    n_inst = (inst.get(a) or {}).get("n") or 0
    n_pons = (pons.get(a) or {}).get("n") or 0
    bal = info.get("balance_eth") or 0
    txc = int(info.get("tx_count") or 0)
    if info.get("is_contract"):
        return "contract"
    fat = flows.get("fat_outs") or []
    drips = flows.get("drips") or []
    if len(drips) >= 4 and n_inst + n_pons == 0:
        return "hub-like"
    if n_inst + n_pons >= 1:
        return "live-sender" if a not in known else "known-sender"
    if a not in known and bal >= 1.5 and txc <= 40:
        return "next-identity"
    if a not in known and fat:
        return "new-drip-src"
    if a not in known:
        return "new"
    return "known"


def main() -> None:
    known, hubs, roster = load_known()
    now = datetime.now(timezone.utc)
    log(f"sleeper-network lookback={LOOKBACK_DAYS}d cutoff={CUTOFF.isoformat()}")

    scan: list[tuple[str, str]] = []
    for addr, label in LABELED.items():
        scan.append((addr, label))
    for addr, role in hubs.items():
        scan.append((addr, f"hub-{role}"))

    profiles: dict[str, dict] = {}
    infos: dict[str, dict] = {}

    log(f"\n== Phase 1: {len(scan)} labeled + hub wallets ==")
    for addr, label in scan:
        log(f"  {label:28} {short(addr)}")
        infos[addr] = addr_info(addr)
        pages = MAX_PAGES_SEED if addr in LABELED else 50
        profiles[addr] = profile_flows(addr, pages)
        p = profiles[addr]
        log(
            f"    bal={infos[addr].get('balance_eth')} txs={infos[addr].get('tx_count')} "
            f"scanned={p['n_scanned']} funders={len(p['funders'])} drips={len(p['drips'])} "
            f"fat={len(p['fat_outs'])}"
        )
        for f in p["funders"][:5]:
            log(f"      IN  {short(f['address'])} {f['eth_in']:.2f} n={f['n_in']} last={f['last']}")
        for d in p["drips"][:6]:
            log(f"      OUT {short(d['address'])} {d['eth_out']:.2f} n={d['n_out']} last={d['last']}")
        time.sleep(0.05)

    hop2: list[str] = []
    for addr, p in profiles.items():
        for rec in (p.get("funders") or []) + (p.get("drips") or []):
            dst = rec["address"]
            if dst in profiles or dst in INFRA:
                continue
            vol = rec["eth_in"] + rec["eth_out"]
            if vol < MIN_DRIP:
                continue
            hop2.append(dst)
    hop2 = list(dict.fromkeys(hop2))[:MAX_HOP2]
    log(f"\n== Phase 2: hop-2 counterparties ({len(hop2)}) ==")
    for addr in hop2:
        infos[addr] = addr_info(addr)
        txc = int(infos[addr].get("tx_count") or 0)
        is_c = infos[addr].get("is_contract")
        log(f"  {short(addr)} txs={txc} contract={is_c} bal={infos[addr].get('balance_eth')}")
        if is_c or txc > 8000:
            continue
        profiles[addr] = profile_flows(addr, MAX_PAGES_HOP)
        p = profiles[addr]
        log(f"    funders={len(p['funders'])} drips={len(p['drips'])} fat={len(p['fat_outs'])}")
        time.sleep(0.05)

    # Instant 3d census — this is the trending-token substitute
    log("\n== Phase 3: Instant TokenLaunched last 3d ==")
    since3 = now - timedelta(days=3)
    from_block = find_block_at_or_before(since3)
    to_block = int(rpc("eth_blockNumber", []), 16)
    log(f"  blocks {from_block}-{to_block}")
    inst_map = instant_by_deployer(from_block, to_block)
    inst_rank = sorted(inst_map.items(), key=lambda x: -x[1]["n"])
    log(f"  unique Instant deployers 3d: {len(inst_rank)}")
    for a, rec in inst_rank[:20]:
        flag = LABELED.get(a) or ("ROSTER" if a in known else "NEW")
        log(f"    {short(a)} n={rec['n']:3d} med={rec.get('median_eth')} {flag}")

    need_pons = list(
        dict.fromkeys(
            list(profiles)
            + [a for a, _ in inst_rank]
            + list(LABELED)
        )
    )
    # Factory topic2 filter max ~12 addrs/chunk; keep it to graph + new Instant senders
    pons_targets = list(
        dict.fromkeys(
            [a for a in profiles if a not in INFRA]
            + [a for a, rec in inst_rank if rec["n"] >= 1]
        )
    )[:80]
    log(f"\n== Phase 4: Pons TokenLaunched 3d on {len(pons_targets)} addrs ==")
    pons_map = pons_counts(pons_targets, from_block, to_block)

    # New Instant senders not in roster — peek their funders
    new_instant = [a for a, rec in inst_rank if a not in known]
    log(f"\n== Phase 5: funder peek on {len(new_instant)} Instant senders not in roster ==")
    new_instant_profiles = {}
    for a in new_instant[:24]:
        infos[a] = infos.get(a) or addr_info(a)
        if a not in profiles:
            profiles[a] = profile_flows(a, 12)
        new_instant_profiles[a] = profiles[a]
        funders = profiles[a].get("funders") or []
        via = " / ".join(f"{short(f['address'])} {f['eth_in']:.1f}" for f in funders[:3]) or "none≥1"
        log(
            f"  {short(a)} inst={inst_map[a]['n']} med={inst_map[a].get('median_eth')} "
            f"bal={infos[a].get('balance_eth')} fund={via}"
        )
        time.sleep(0.04)

    # Fat drips from sleeper creators in last 7d that are not f208/known
    log("\n== Phase 6: sleeper fat drips last 7d ==")
    week = (now - timedelta(days=7)).isoformat()
    next_bags = []
    for addr, label in LABELED.items():
        if not label.startswith("sleeper") and not label.startswith("pumper") and not label.startswith("joint"):
            continue
        p = profiles.get(addr) or {}
        for o in p.get("all_drip_txs") or []:
            if (o.get("ts") or "") < week:
                continue
            dest = o["to"]
            if dest in INFRA:
                continue
            info = infos.get(dest) or addr_info(dest)
            infos[dest] = info
            role = "known" if dest in known else "new"
            bag = {
                "from": addr,
                "from_label": label,
                "to": dest,
                "eth": o["eth"],
                "ts": o["ts"],
                "tx": o["tx"],
                "to_balance": info.get("balance_eth"),
                "to_txs": info.get("tx_count"),
                "to_contract": info.get("is_contract"),
                "role": role,
                "inst_3d": (inst_map.get(dest) or {}).get("n") or 0,
                "pons_3d": (pons_map.get(dest) or {}).get("n") or 0,
            }
            if dest not in known and not info.get("is_contract"):
                next_bags.append(bag)
            log(
                f"  {o['ts'][:19] if o.get('ts') else '?':19} {label:24} "
                f"{o['eth']:6.2f} → {short(dest)} {role} bal={info.get('balance_eth')} "
                f"txs={info.get('tx_count')} inst={bag['inst_3d']} pons={bag['pons_3d']}"
            )

    # Hub outs last 7d to unknown EOAs
    log("\n== Phase 7: hub drips last 7d to unknown EOAs ==")
    hub_new = []
    for hub, role in hubs.items():
        p = profiles.get(hub) or {}
        for o in p.get("all_drip_txs") or []:
            if (o.get("ts") or "") < week:
                continue
            dest = o["to"]
            if dest in known or dest in INFRA:
                continue
            info = infos.get(dest) or addr_info(dest)
            infos[dest] = info
            if info.get("is_contract"):
                continue
            rec = {
                "hub": hub,
                "hub_role": role,
                "to": dest,
                "eth": o["eth"],
                "ts": o["ts"],
                "tx": o["tx"],
                "to_balance": info.get("balance_eth"),
                "to_txs": info.get("tx_count"),
                "inst_3d": (inst_map.get(dest) or {}).get("n") or 0,
                "pons_3d": (pons_map.get(dest) or {}).get("n") or 0,
            }
            hub_new.append(rec)
            log(
                f"  {o['ts'][:19] if o.get('ts') else '?':19} {role:16} "
                f"{o['eth']:6.2f} → {short(dest)} bal={info.get('balance_eth')} "
                f"txs={info.get('tx_count')} inst={rec['inst_3d']} pons={rec['pons_3d']}"
            )

    # Shared counterparties across sleeper creators
    touch: dict[str, set[str]] = defaultdict(set)
    sleeper_addrs = [a for a, lab in LABELED.items() if lab.startswith("sleeper") or lab.startswith("pumper") or lab.startswith("joint")]
    for a in sleeper_addrs:
        p = profiles.get(a) or {}
        for rec in (p.get("funders") or []) + (p.get("drips") or []):
            touch[rec["address"]].add(a)
    shared = [
        {"address": a, "n": len(ss), "via": sorted(ss)}
        for a, ss in touch.items()
        if len(ss) >= 2 and a not in INFRA
    ]
    shared.sort(key=lambda r: -r["n"])
    log(f"\n== Shared counterparties among sleepers/pumpers/joints: {len(shared)} ==")
    for s in shared[:25]:
        log(f"  {short(s['address'])} n={s['n']} {[short(x) for x in s['via']]}")

    watch = []
    for bag in next_bags + [
        {
            "from": r["hub"],
            "from_label": r["hub_role"],
            "to": r["to"],
            "eth": r["eth"],
            "ts": r["ts"],
            "tx": r["tx"],
            "to_balance": r["to_balance"],
            "to_txs": r["to_txs"],
            "to_contract": False,
            "role": "new",
            "inst_3d": r["inst_3d"],
            "pons_3d": r["pons_3d"],
        }
        for r in hub_new
    ]:
        dest = bag["to"]
        bal = bag.get("to_balance") or 0
        inst_n = bag.get("inst_3d") or 0
        pons_n = bag.get("pons_3d") or 0
        txs = int(bag.get("to_txs") or 0)
        if inst_n + pons_n > 0:
            action = "ADD"
            why = f"launching inst={inst_n} pons={pons_n}"
        elif bal >= 1.5 and txs <= 80:
            action = "WATCH"
            why = f"holds {bal:.2f} ETH, {txs} txs, 0 factory launches 3d"
        else:
            continue
        watch.append({**bag, "action": action, "why": why})

    # Dedupe watch by dest, prefer ADD
    by_dest = {}
    for w in watch:
        cur = by_dest.get(w["to"])
        if cur is None or (w["action"] == "ADD" and cur["action"] != "ADD"):
            by_dest[w["to"]] = w
    watch = sorted(by_dest.values(), key=lambda r: (0 if r["action"] == "ADD" else 1, -(r.get("eth") or 0)))

    log(f"\n== WATCH / ADD ({len(watch)}) ==")
    for w in watch:
        log(f"  {w['action']:5} {w['to']}  {w['eth']:.2f} from {w['from_label']}  {w['why']}")

    report = {
        "generated_at": now.isoformat(),
        "lookback_days": LOOKBACK_DAYS,
        "instant_window_days": 3,
        "labeled": LABELED,
        "hubs": hubs,
        "infos": infos,
        "profiles": {
            a: {
                **{k: v for k, v in p.items() if k != "top_peers"},
                "top_peers": (p.get("top_peers") or [])[:12],
            }
            for a, p in profiles.items()
        },
        "instant_3d": {
            "n_deployers": len(inst_rank),
            "n_launches": sum(r["n"] for _, r in inst_rank),
            "leaderboard": [
                {
                    "address": a,
                    "n": rec["n"],
                    "median_eth": rec.get("median_eth"),
                    "eth": rec.get("eth"),
                    "in_roster": a in known,
                    "label": LABELED.get(a) or hubs.get(a),
                }
                for a, rec in inst_rank
            ],
            "new_not_in_roster": [
                {
                    "address": a,
                    "n": inst_map[a]["n"],
                    "median_eth": inst_map[a].get("median_eth"),
                    "funders": (profiles.get(a) or {}).get("funders") or [],
                    "balance_eth": (infos.get(a) or {}).get("balance_eth"),
                    "tx_count": (infos.get(a) or {}).get("tx_count"),
                }
                for a in new_instant
            ],
        },
        "pons_3d": {a: rec for a, rec in pons_map.items() if rec.get("n")},
        "shared_counterparties": shared,
        "sleeper_fat_drips_7d": next_bags,
        "hub_new_drips_7d": hub_new,
        "watch": watch,
    }
    dest = OUT / "network.json"
    dest.write_text(json.dumps(report, indent=2, default=str))
    log(f"\nWrote {dest}")
    log(f"profiles={len(profiles)} instant_new={len(new_instant)} watch={len(watch)}")


if __name__ == "__main__":
    main()
