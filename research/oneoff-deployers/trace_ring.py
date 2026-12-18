#!/usr/bin/env python3
"""Trace one-off deployer / co-buy ring around a seed token + wallets.

Unlike cluster-watch (reusable hub → rotating Instant/Pons senders), these
wallets fund a fresh EOA seconds before launch. This script walks native+internal
ETH 2 hops, records CREATE/Pons launches, and NEXORA token flow.
"""
from __future__ import annotations

import json
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
OUT.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-oneoff-trace/1.0"

TOKEN = "0x088fdfe447c296408323348af1f9722471474f2e"
CREATOR = "0xbb99ae1d46bcb625c45d77fd1e5fefe4fb4a6cb0"
SEEDS = [
    "0x8e5461994384861a7d2ff6c0984a1c07dd01cc99",
    "0xb2bf4baebad8930945c98c4e6033117bfb20937a",
    "0xe12b56419f23f571810c1f30709d3e66fbf893fe",
    "0x93a7b03eb0eb95db7cf24babbdd87a43dfb8e74b",
    "0xf30029412c43db46c5b31bef9067c6a1014e5256",
    "0x884f5129095116f0367dfa41af1c495e6b0bbdc2",
]

PONS_FACTORY = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
INSTANT_LAUNCHER = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
KNOWN_INSTANT_HUBS = {
    "0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6",
    "0x24f81fed941938f320cdd3aaf5e9301f1665654b",
    "0x0eaced04ec017ea0d9985b6bcd16657b5b2dac78",
    "0x5432c5b33248a2e35b805c2d920d93ed63e68124",
    "0xfc00aa3b6185e0627543e54de6ec3c5aa57c192e",
    "0xb9206df0eea45f14d7851f16637a74b8e5443513",
}
INFRA = {
    PONS_FACTORY,
    INSTANT_LAUNCHER,
    "0x23f8209572b4a1c2ad88a42749e830791fb027f1",
    "0x8366a39cc670b4001a1121b8f6a443a643e40951",
    "0x58daec3116aae6d93017baaea7749052e8a04fa7",
    "0x000000e200088d55c39a11f609e5f667729ad49b",
    "0x736d76699c26d0d966744cae304c000d471f7f35",
    "0x0000000000000000000000000000000000000000",
    "0x0bd7d308f8e1639fab988df18a8011f41eacad73",  # WETH
    "0xcaf681a66d020601342297493863e78c959e5cb2",  # Uniswap pool flow, not a funder
}


def log(msg: str) -> None:
    print(msg, flush=True)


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
            time.sleep(float(e.headers.get("Retry-After") or (1.2 * (i + 1))))
        except Exception as e:
            last = e
            time.sleep(0.4 * (i + 1))
    raise RuntimeError(f"HTTP {url}: {last}")


def wei_eth(v) -> float:
    try:
        return int(str(v)) / 1e18
    except Exception:
        return 0.0


def bs_pages(path: str, max_pages: int):
    params = None
    for _ in range(max_pages):
        q = f"?{urllib.parse.urlencode(params)}" if params else ""
        data = http_json(f"{BLOCKSCOUT}{path}{q}")
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        if not nxt or not items:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)


def addr_info(addr: str) -> dict:
    try:
        info = http_json(f"{BLOCKSCOUT}/addresses/{addr}")
    except Exception as e:
        return {"error": str(e)}
    return {
        "is_contract": info.get("is_contract"),
        "name": info.get("name") or info.get("ens_domain_name"),
        "eth": round(wei_eth(info.get("coin_balance") or 0), 6),
        "tx_count": info.get("transactions_count") or info.get("tx_count"),
    }


def classify_launch(tx: dict, addr: str) -> str | None:
    to = ((tx.get("to") or {}).get("hash") or "").lower()
    frm = ((tx.get("from") or {}).get("hash") or "").lower()
    method = (tx.get("method") or "").lower()
    val = wei_eth(tx.get("value"))
    if method in ("launchtoken", "launchandbuy") or to == PONS_FACTORY:
        return "pons"
    if to == INSTANT_LAUNCHER:
        return "instant"
    if (not to) and frm == addr and val >= 0.2:
        return "create"
    return None


def profile(addr: str, max_pages: int = 8) -> dict:
    addr = addr.lower()
    info = addr_info(addr)
    edges: dict[str, dict] = {}
    launches = []
    first_in = None
    first_tx = last_tx = None
    n = 0

    def bump(peer: str, direction: str, eth: float, ts, txh, kind: str):
        if not peer or peer == addr or eth < 1e-9:
            return
        rec = edges.setdefault(
            peer,
            {"address": peer, "eth_in": 0.0, "eth_out": 0.0, "n_in": 0, "n_out": 0, "first": None, "last": None, "kinds": []},
        )
        if direction == "in":
            rec["eth_in"] += eth
            rec["n_in"] += 1
            if first_in is None or (ts and ts < first_in["ts"]):
                pass
        else:
            rec["eth_out"] += eth
            rec["n_out"] += 1
        if ts:
            rec["first"] = ts if rec["first"] is None or ts < rec["first"] else rec["first"]
            rec["last"] = ts if rec["last"] is None or ts > rec["last"] else rec["last"]
        if len(rec["kinds"]) < 4:
            rec["kinds"].append({"dir": direction, "eth": round(eth, 6), "ts": ts, "tx": txh, "kind": kind})

    first_in_rec = None
    for tx in bs_pages(f"/addresses/{addr}/transactions", max_pages):
        n += 1
        ts = tx.get("timestamp")
        if ts:
            first_tx = ts if first_tx is None or ts < first_tx else first_tx
            last_tx = ts if last_tx is None or ts > last_tx else last_tx
        st = (tx.get("status") or "").lower()
        if st and st not in ("ok", "success", "1"):
            continue
        val = wei_eth(tx.get("value"))
        frm = ((tx.get("from") or {}).get("hash") or "").lower()
        to = ((tx.get("to") or {}).get("hash") or "").lower() if tx.get("to") else ""
        txh = tx.get("hash")
        method = tx.get("method") or ""
        venue = classify_launch(tx, addr)
        if frm == addr and venue:
            launches.append(
                {"venue": venue, "ts": ts, "eth": round(val, 6), "tx": txh, "method": method, "to": to or None}
            )
        if val <= 0:
            continue
        if frm == addr and to and to not in INFRA:
            bump(to, "out", val, ts, txh, f"ext:{method or 'transfer'}")
        elif to == addr and frm and frm not in INFRA:
            bump(frm, "in", val, ts, txh, f"ext:{method or 'transfer'}")
            if first_in_rec is None or (ts and ts < first_in_rec["ts"]):
                first_in_rec = {"from": frm, "eth": round(val, 6), "ts": ts, "tx": txh, "kind": "native"}

    n_int = 0
    for tx in bs_pages(f"/addresses/{addr}/internal-transactions", max_pages):
        n_int += 1
        val = wei_eth(tx.get("value"))
        if val <= 0:
            continue
        frm = ((tx.get("from") or {}).get("hash") or "").lower()
        to = ((tx.get("to") or {}).get("hash") or "").lower()
        ts = tx.get("timestamp")
        txh = tx.get("transaction_hash") or tx.get("hash")
        if frm == addr and to and to not in INFRA:
            bump(to, "out", val, ts, txh, "internal")
        elif to == addr and frm and frm not in INFRA:
            bump(frm, "in", val, ts, txh, "internal")
            if first_in_rec is None or (ts and ts < first_in_rec["ts"]):
                first_in_rec = {"from": frm, "eth": round(val, 6), "ts": ts, "tx": txh, "kind": "internal"}

    peers = []
    for rec in edges.values():
        rec["eth_in"] = round(rec["eth_in"], 6)
        rec["eth_out"] = round(rec["eth_out"], 6)
        rec["net_in"] = round(rec["eth_in"] - rec["eth_out"], 6)
        rec["known_instant_hub"] = rec["address"] in KNOWN_INSTANT_HUBS
        peers.append(rec)
    peers.sort(key=lambda r: -(r["eth_in"] + r["eth_out"]))
    funders = [p for p in peers if p["eth_in"] > 0]
    funders.sort(key=lambda r: -r["eth_in"])

    return {
        "address": addr,
        "info": info,
        "n_tx": n,
        "n_int": n_int,
        "first_tx": first_tx,
        "last_tx": last_tx,
        "first_in": first_in_rec,
        "launches": launches,
        "funders": funders[:12],
        "peers": peers[:20],
    }


def token_transfers(token: str, max_pages: int = 12) -> list[dict]:
    rows = []
    for it in bs_pages(f"/tokens/{token}/transfers", max_pages):
        frm = ((it.get("from") or {}).get("hash") or "").lower()
        to = ((it.get("to") or {}).get("hash") or "").lower()
        rows.append(
            {
                "ts": it.get("timestamp"),
                "from": frm,
                "to": to,
                "value": it.get("total", {}).get("value") if isinstance(it.get("total"), dict) else it.get("value"),
                "tx": it.get("tx_hash") or it.get("transaction_hash"),
                "method": it.get("method"),
            }
        )
    return rows


def main() -> None:
    seeds = [a.lower() for a in SEEDS]
    start = seeds + [CREATOR]
    log(f"profiling {len(start)} ring wallets (EOA hops only)…")
    profiles = {}
    hop = {a: 0 for a in start}

    for addr in start:
        log(f"  seed {addr}")
        profiles[addr] = profile(addr, max_pages=6)
        time.sleep(0.05)

    # One hop: first native/internal funder, skip contracts and infra.
    extra = []
    for addr in start:
        fi = (profiles[addr].get("first_in") or {})
        src = (fi.get("from") or "").lower()
        if not src or src in hop or src in INFRA:
            continue
        extra.append(src)
        hop[src] = 1

    extra = list(dict.fromkeys(extra))
    log(f"\nwalking {len(extra)} first-funders…")
    for addr in extra:
        log(f"  hop1 {addr}")
        info = addr_info(addr)
        if info.get("is_contract"):
            log(f"    skip contract {info.get('name')}")
            profiles[addr] = {"address": addr, "info": info, "skipped": "contract", "funders": [], "peers": [], "launches": []}
            continue
        profiles[addr] = profile(addr, max_pages=4)
        time.sleep(0.05)
        fi = (profiles[addr].get("first_in") or {})
        src = (fi.get("from") or "").lower()
        if src and src not in hop and src not in INFRA:
            hop[src] = 2

    hop2 = [a for a, d in hop.items() if d == 2 and a not in profiles]
    log(f"\nwalking {len(hop2)} hop-2 first-funders…")
    for addr in hop2:
        log(f"  hop2 {addr}")
        info = addr_info(addr)
        if info.get("is_contract"):
            log(f"    skip contract {info.get('name')}")
            profiles[addr] = {"address": addr, "info": info, "skipped": "contract", "funders": [], "peers": [], "launches": []}
            continue
        profiles[addr] = profile(addr, max_pages=3)
        time.sleep(0.05)

    log("token transfers…")
    xfers = token_transfers(TOKEN)
    watch = set(profiles) | set(SEEDS) | {CREATOR}
    involved = [x for x in xfers if x["from"] in watch or x["to"] in watch]

    # co-buy: any two seeds sharing a non-infra peer
    seedset = set(a.lower() for a in SEEDS) | {CREATOR}
    peer_to_seeds = defaultdict(set)
    for a, p in profiles.items():
        for peer in p.get("peers") or []:
            peer_to_seeds[peer["address"]].add(a)
    shared = [
        {"peer": peer, "wallets": sorted(ws), "n": len(ws)}
        for peer, ws in peer_to_seeds.items()
        if len(ws) >= 2 and peer not in INFRA
    ]
    shared.sort(key=lambda r: -r["n"])

    overlap_instant = sorted(
        a for a in profiles if any(x.get("known_instant_hub") for x in profiles[a].get("peers") or [])
    )

    snapshot = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "token": TOKEN,
        "creator": CREATOR,
        "seeds": [a.lower() for a in SEEDS],
        "profiles": profiles,
        "hop": hop,
        "shared_eth_peers": shared,
        "nexora_xfers_scanned": len(xfers),
        "nexora_xfers_touching_ring": involved[:80],
        "overlap_known_instant_hubs": overlap_instant,
    }
    dest = OUT / "nexora_ring.json"
    dest.write_text(json.dumps(snapshot, indent=2, default=str) + "\n")
    log(f"\nwrote {dest}")

    # stdout brief
    log("\n== FIRST FUNDING ==")
    for a in [CREATOR] + [s.lower() for s in SEEDS]:
        p = profiles.get(a)
        if not p:
            continue
        fi = p.get("first_in") or {}
        ln = ",".join(f"{x['venue']}:{x['eth']}" for x in p.get("launches") or [])
        log(
            f"  {a}  txs={p.get('n_tx')}  first_in={fi.get('eth')} from {(fi.get('from') or '—')}  "
            f"{fi.get('ts')}  launches=[{ln}]"
        )
    log(f"\n== SHARED ETH PEERS ({len(shared)}) ==")
    for s in shared[:20]:
        log(f"  n={s['n']}  {s['peer']}")
        for w in s["wallets"]:
            log(f"      {w}")


if __name__ == "__main__":
    main()
