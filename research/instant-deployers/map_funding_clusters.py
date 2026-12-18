#!/usr/bin/env python3
"""Map Pons + Instant factory-deployer clusters on Robinhood Chain.

Per-address Blockscout history is the ground truth (wallet birth → now, capped
at LOOKBACK_DAYS). Instant 7d census is only a secondary Instant-launch index.

Usage:
    python3 map_funding_clusters.py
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

ROOT = Path(__file__).resolve().parents[2]
OUT = Path(__file__).resolve().parent / "out" / "funding-cluster"
CACHE = OUT / "cache"
OUT.mkdir(parents=True, exist_ok=True)
CACHE.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
ARKHAM = "https://api.arkm.com"

LOOKBACK_DAYS = 24
CUTOFF = datetime.now(timezone.utc) - timedelta(days=LOOKBACK_DAYS)
MIN_FUND_ETH = 0.05
MAX_PAGES = 120  # ~50 txs/page → up to ~6k txs / address
UA = "degen-funding-cluster/1.1"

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
PONS_LOCKER = "0x736d76699c26d0d966744cae304c000d471f7f35"
INSTANT_LAUNCHER = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
INSTANT_STRATEGY = "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
POOL_MANAGER = "0x8366a39cc670b4001a1121b8f6a443a643e40951"
POSITION_MANAGER = "0x58daec3116aae6d93017baaea7749052e8a04fa7"
UERC20_FACTORY = "0x000000e200088d55c39a11f609e5f667729ad49b"

VENUE = {
    PONS_FACTORY: "pons",
    PONS_LOCKER: "pons_locker",
    INSTANT_LAUNCHER: "instant",
    INSTANT_STRATEGY: "instant",
    POOL_MANAGER: "v4_pool",
    POSITION_MANAGER: "v4_pos",
    UERC20_FACTORY: "uerc20",
}
INFRA = set(VENUE) | {
    "0x0000000000000000000000000000000000000000",
    "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
}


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


def http_json(url: str, *, headers: dict | None = None, data: bytes | None = None, retries: int = 6):
    hdrs = {"User-Agent": UA, "Accept": "application/json"}
    if headers:
        hdrs.update(headers)
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                url, data=data, headers=hdrs, method="POST" if data else "GET"
            )
            with urllib.request.urlopen(req, timeout=60) as resp:
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            last = e
            body = e.read()[:240] if e.fp else b""
            if e.code in (401, 403):
                raise RuntimeError(f"{e.code} {url} {body!r}") from e
            wait = float(e.headers.get("Retry-After") or (1.5 * (i + 1)))
            if e.code == 429:
                wait = max(wait, 2.5)
            time.sleep(wait)
        except Exception as e:
            last = e
            time.sleep(0.5 * (i + 1))
    raise RuntimeError(f"HTTP failed {url}: {last}")


def wei_to_eth(v) -> float:
    try:
        return int(str(v)) / 1e18
    except Exception:
        return 0.0


def short(addr: str) -> str:
    a = (addr or "").lower()
    if len(a) < 12:
        return a
    return a[:8] + "…" + a[-4:]


def parse_ts(ts: str | None) -> datetime | None:
    if not ts:
        return None
    try:
        return datetime.fromisoformat(ts.replace("Z", "+00:00"))
    except Exception:
        return None


def in_window(ts: str | None) -> bool:
    dt = parse_ts(ts)
    if dt is None:
        return True
    return dt >= CUTOFF


# --- Blockscout ---

def bs_get(path: str, params: dict | None = None):
    q = f"?{urllib.parse.urlencode(params)}" if params else ""
    return http_json(f"{BLOCKSCOUT}{path}{q}")


def cache_path(kind: str, addr: str) -> Path:
    return CACHE / f"{kind}_{addr.lower()}.json"


def load_or_fetch_txs(addr: str, kind: str = "transactions") -> list[dict]:
    """Paginate Blockscout until LOOKBACK_DAYS, with disk cache."""
    path = cache_path(kind, addr)
    if path.exists():
        cached = json.loads(path.read_text())
        if cached.get("lookback_days") == LOOKBACK_DAYS and cached.get("items"):
            return cached["items"]

    items: list[dict] = []
    params = None
    pages = 0
    hit_cutoff = False
    while pages < MAX_PAGES:
        data = bs_get(f"/addresses/{addr}/{kind}", params)
        batch = data.get("items") or []
        if not batch:
            break
        for it in batch:
            ts = it.get("timestamp")
            if not in_window(ts):
                hit_cutoff = True
                continue
            items.append(it)
        pages += 1
        nxt = data.get("next_page_params")
        if hit_cutoff or not nxt:
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)

    path.write_text(
        json.dumps(
            {
                "address": addr.lower(),
                "kind": kind,
                "lookback_days": LOOKBACK_DAYS,
                "pages": pages,
                "n": len(items),
                "items": items,
            }
        )
    )
    return items


def addr_info(addr: str) -> dict:
    p = cache_path("info", addr)
    if p.exists():
        return json.loads(p.read_text())
    try:
        info = bs_get(f"/addresses/{addr}")
    except Exception as e:
        info = {"error": str(e)}
    slim = {
        "is_contract": info.get("is_contract"),
        "name": info.get("name") or info.get("ens_domain_name"),
        "coin_balance_eth": round(wei_to_eth(info.get("coin_balance") or 0), 6),
        "tx_count": info.get("transactions_count") or info.get("tx_count"),
        "creation_tx": ((info.get("creation_tx_hash") or info.get("creation_transaction_hash"))),
        "error": info.get("error"),
    }
    p.write_text(json.dumps(slim))
    return slim


def classify_tx(frm: str, to: str, method: str | None, val: float, addr: str) -> str | None:
    """Pons = factory / launchToken / launchAndBuy. Instant = launcher or CREATE+ETH."""
    m = (method or "").lower()
    if m in ("launchtoken", "launchandbuy") or to == PONS_FACTORY:
        return "pons"
    if to == INSTANT_LAUNCHER:
        return "instant"
    # Instant launches are contract-creation txs that attach the buy ETH.
    if (not to) and frm == addr and val >= 1.0:
        return "instant"
    return None


def profile_address(addr: str, *, include_internal: bool = True) -> dict:
    addr = addr.lower()
    txs = load_or_fetch_txs(addr, "transactions")
    internals = load_or_fetch_txs(addr, "internal-transactions") if include_internal else []

    edges = defaultdict(
        lambda: {
            "eth_in": 0.0,
            "eth_out": 0.0,
            "n_in": 0,
            "n_out": 0,
            "first": None,
            "last": None,
            "samples": [],
        }
    )
    launches = {"pons": [], "instant": []}
    launch_eth = {"pons": 0.0, "instant": 0.0}

    def bump(peer: str, direction: str, eth: float, ts: str | None, txh: str | None, kind: str):
        if not peer or peer == addr or eth < 1e-9:
            return
        peer = peer.lower()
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
        if len(rec["samples"]) < 5 and txh:
            rec["samples"].append(
                {"dir": direction, "eth": round(eth, 6), "ts": ts, "tx": txh, "kind": kind}
            )

    first_ts = last_ts = None
    n_ok = 0
    for tx in txs:
        status = (tx.get("status") or "").lower()
        if status and status not in ("ok", "success", "1"):
            continue
        n_ok += 1
        ts = tx.get("timestamp")
        if ts:
            first_ts = ts if first_ts is None or ts < first_ts else first_ts
            last_ts = ts if last_ts is None or ts > last_ts else last_ts
        val = wei_to_eth(tx.get("value") or 0)
        frm = ((tx.get("from") or {}).get("hash") or "").lower()
        to = ((tx.get("to") or {}).get("hash") or "").lower() if tx.get("to") else ""
        txh = tx.get("hash")
        method = tx.get("method") or ""
        venue = classify_tx(frm, to, method, val, addr)
        if frm == addr and venue in ("pons", "instant"):
            launches[venue].append(
                {
                    "ts": ts,
                    "eth": round(val, 6),
                    "tx": txh,
                    "method": method,
                    "to": to,
                }
            )
            launch_eth[venue] += val
            continue
        if val <= 0:
            continue
        if to in INFRA or frm in INFRA:
            continue
        if frm == addr:
            bump(to, "out", val, ts, txh, f"ext:{method or 'transfer'}")
        elif to == addr:
            bump(frm, "in", val, ts, txh, f"ext:{method or 'transfer'}")

    for tx in internals:
        val = wei_to_eth(tx.get("value") or 0)
        if val <= 0:
            continue
        frm = ((tx.get("from") or {}).get("hash") or "").lower()
        to = ((tx.get("to") or {}).get("hash") or "").lower()
        ts = tx.get("timestamp")
        txh = tx.get("transaction_hash") or tx.get("hash")
        if to in INFRA or frm in INFRA:
            continue
        if frm == addr:
            bump(to, "out", val, ts, txh, "internal")
        elif to == addr:
            bump(frm, "in", val, ts, txh, "internal")

    peers = []
    for peer, rec in edges.items():
        rec["address"] = peer
        rec["eth_in"] = round(rec["eth_in"], 6)
        rec["eth_out"] = round(rec["eth_out"], 6)
        rec["net_to_us"] = round(rec["eth_in"] - rec["eth_out"], 6)
        rec["is_infra"] = peer in INFRA
        peers.append(rec)
    peers.sort(key=lambda r: -(r["eth_in"] + r["eth_out"]))

    def cadence(rows: list[dict]) -> dict | None:
        if len(rows) < 2:
            return None
        times = sorted(t for t in (parse_ts(r["ts"]) for r in rows) if t)
        if len(times) < 2:
            return None
        gaps = [(b - a).total_seconds() / 60.0 for a, b in zip(times, times[1:])]
        gaps.sort()
        mid = gaps[len(gaps) // 2]
        return {
            "n": len(rows),
            "median_gap_min": round(mid, 2),
            "mean_gap_min": round(sum(gaps) / len(gaps), 2),
            "min_gap_min": round(gaps[0], 2),
            "max_gap_min": round(gaps[-1], 2),
        }

    pons = sorted(launches["pons"], key=lambda r: r["ts"] or "")
    inst = sorted(launches["instant"], key=lambda r: r["ts"] or "")
    pons_vals = [r["eth"] for r in pons if r["eth"] > 0]
    inst_vals = [r["eth"] for r in inst if r["eth"] > 0]

    def median(xs):
        if not xs:
            return None
        s = sorted(xs)
        return s[len(s) // 2]

    return {
        "address": addr,
        "n_ext_scanned": len(txs),
        "n_ext_ok": n_ok,
        "n_int_scanned": len(internals),
        "first_tx_ts": first_ts,
        "last_tx_ts": last_ts,
        "pons": {
            "n": len(pons),
            "eth": round(launch_eth["pons"], 4),
            "median_buy_eth": median(pons_vals),
            "first": pons[0]["ts"] if pons else None,
            "last": pons[-1]["ts"] if pons else None,
            "cadence": cadence(pons),
            "examples": pons[:3] + pons[-2:] if len(pons) > 5 else pons,
        },
        "instant": {
            "n": len(inst),
            "eth": round(launch_eth["instant"], 4),
            "median_buy_eth": median(inst_vals),
            "first": inst[0]["ts"] if inst else None,
            "last": inst[-1]["ts"] if inst else None,
            "cadence": cadence(inst),
            "examples": inst[:3] + inst[-2:] if len(inst) > 5 else inst,
        },
        "peers": peers,
        "funders": [p for p in peers if p["eth_in"] >= MIN_FUND_ETH],
        "sweeps": [p for p in peers if p["eth_out"] >= MIN_FUND_ETH],
        "timeline": [
            {"ts": r["ts"], "venue": "pons", "eth": r["eth"]} for r in pons
        ]
        + [{"ts": r["ts"], "venue": "instant", "eth": r["eth"]} for r in inst],
    }


# --- Arkham ---

def arkham_get(path: str, params: dict | None = None):
    key = load_env_key("ARKHAM_API_KEY")
    if not key:
        raise RuntimeError("ARKHAM_API_KEY missing")
    q = f"?{urllib.parse.urlencode(params, doseq=True)}" if params else ""
    time.sleep(1.15)
    return http_json(f"{ARKHAM}{path}{q}", headers={"API-Key": key})


def arkham_post(path: str, body: dict):
    key = load_env_key("ARKHAM_API_KEY")
    if not key:
        raise RuntimeError("ARKHAM_API_KEY missing")
    time.sleep(1.15)
    return http_json(
        f"{ARKHAM}{path}",
        headers={"API-Key": key, "Content-Type": "application/json"},
        data=json.dumps(body).encode(),
    )


def flatten_counterparties(payload: dict) -> list[dict]:
    out = []
    if not isinstance(payload, dict):
        return out
    for chain, rows in payload.items():
        if not isinstance(rows, list):
            continue
        for row in rows:
            addr_obj = row.get("address") or {}
            addr = (addr_obj.get("address") or "").lower()
            if not addr:
                continue
            ent = addr_obj.get("arkhamEntity") or {}
            lab = addr_obj.get("arkhamLabel") or {}
            out.append(
                {
                    "address": addr,
                    "chain": chain,
                    "chains": row.get("chains") or [chain],
                    "flow": row.get("flow"),
                    "usd": row.get("usd") or 0,
                    "tx_count": row.get("transactionCount") or 0,
                    "entity_id": ent.get("id"),
                    "entity_name": ent.get("name"),
                    "entity_type": ent.get("type"),
                    "label": lab.get("name"),
                    "is_contract": addr_obj.get("contract"),
                }
            )
    out.sort(key=lambda r: -(r["usd"] or 0))
    return out


def summarize_intel(blob) -> dict:
    if not isinstance(blob, dict):
        return {}
    # batch/all can nest per-chain
    if "arkhamEntity" in blob or "arkhamLabel" in blob:
        ent = blob.get("arkhamEntity") or {}
        lab = blob.get("arkhamLabel") or {}
        return {
            "entity_id": ent.get("id"),
            "entity_name": ent.get("name"),
            "entity_type": ent.get("type"),
            "label": lab.get("name"),
            "chain": blob.get("chain"),
        }
    # {chain: intel}
    for v in blob.values():
        if isinstance(v, dict) and (v.get("arkhamEntity") or v.get("arkhamLabel")):
            return summarize_intel(v)
    return {}


def main():
    seeds = [a.lower() for a in SEEDS]
    hint_hubs = [a.lower() for a in HINT_HUBS]
    log(f"lookback={LOOKBACK_DAYS}d cutoff={CUTOFF.isoformat()}")

    infos: dict[str, dict] = {}
    profiles: dict[str, dict] = {}

    scan_order = seeds + hint_hubs
    log("== Seed + hint hub profiles (Pons + Instant + ETH flows) ==")
    for a in scan_order:
        infos[a] = addr_info(a)
        log(
            f"  {short(a)} bal={infos[a].get('coin_balance_eth')} ETH "
            f"txs={infos[a].get('tx_count')} contract={infos[a].get('is_contract')}"
        )
        profiles[a] = profile_address(a, include_internal=True)
        p = profiles[a]
        log(
            f"    pons={p['pons']['n']} ({p['pons']['eth']} ETH, med={p['pons']['median_buy_eth']}) "
            f"{p['pons']['first']} → {p['pons']['last']}"
        )
        log(
            f"    instant={p['instant']['n']} ({p['instant']['eth']} ETH, med={p['instant']['median_buy_eth']}) "
            f"{p['instant']['first']} → {p['instant']['last']}"
        )
        if p["pons"]["cadence"]:
            log(f"    pons cadence median {p['pons']['cadence']['median_gap_min']} min")
        if p["instant"]["cadence"]:
            log(f"    instant cadence median {p['instant']['cadence']['median_gap_min']} min")
        for f in p["funders"][:6]:
            log(f"      IN  {short(f['address'])} {f['eth_in']:.3f} ETH n={f['n_in']} last={f['last']}")
        for s in p["sweeps"][:6]:
            log(f"      OUT {short(s['address'])} {s['eth_out']:.3f} ETH n={s['n_out']} last={s['last']}")

    # Hop-2: capital injectors / shared hubs — skip spray fleets
    # Spray signature: many near-identical outbound peers from a deployer.
    hop2 = []
    for a in scan_order:
        outs = [p for p in profiles[a]["peers"] if p["eth_out"] >= 0.3]
        sprayish = set()
        if len(outs) >= 8:
            # if ≥8 outbound peers, treat the high-n ones as spray
            for p in outs:
                if p["n_out"] >= 8:
                    sprayish.add(p["address"])
        for peer in profiles[a]["peers"]:
            dst = peer["address"]
            if dst in profiles or dst in sprayish:
                continue
            # Prefer: few large inbound (treasury drip) or shared later
            injector = peer["eth_in"] >= 2.0 and peer["n_in"] <= 12
            sweep_hub = peer["eth_out"] >= 5.0 and peer["n_out"] <= 12
            if injector or sweep_hub:
                hop2.append((peer["eth_in"] + peer["eth_out"], dst))
    seen = set()
    hop2_addrs = []
    for vol, a in sorted(hop2, reverse=True):
        if a in seen:
            continue
        seen.add(a)
        hop2_addrs.append(a)
    hop2_addrs = hop2_addrs[:18]
    log(f"\n== Hop-2 scans ({len(hop2_addrs)}) ==")
    for a in hop2_addrs:
        infos[a] = addr_info(a)
        # skip obvious contracts with huge tx counts that aren't launchers
        txc = infos[a].get("tx_count") or 0
        is_c = infos[a].get("is_contract")
        log(f"  {short(a)} txs={txc} contract={is_c} bal={infos[a].get('coin_balance_eth')}")
        include_int = (txc or 0) < 8000
        profiles[a] = profile_address(a, include_internal=include_int)
        p = profiles[a]
        log(
            f"    pons={p['pons']['n']} instant={p['instant']['n']} "
            f"funders={len(p['funders'])} sweeps={len(p['sweeps'])}"
        )

    # Shared counterparties across seeds
    seed_touch: dict[str, set[str]] = defaultdict(set)
    for s in seeds:
        for peer in profiles[s]["peers"]:
            if (peer["eth_in"] + peer["eth_out"]) >= MIN_FUND_ETH:
                seed_touch[peer["address"]].add(s)
                if peer["address"] in seeds:
                    seed_touch[s].add(peer["address"])

    shared = [
        {"address": a, "seeds": sorted(ss), "n_seeds": len(ss)}
        for a, ss in seed_touch.items()
        if len(ss) >= 2
    ]
    shared.sort(key=lambda r: -r["n_seeds"])
    log("\n== Shared counterparties (≥2 seeds) ==")
    if not shared:
        log("  none")
    for s in shared:
        log(f"  {short(s['address'])} n={s['n_seeds']} {[short(x) for x in s['seeds']]}")

    sibling_deployers = []
    for a, p in profiles.items():
        if a in seeds:
            continue
        n_p, n_i = p["pons"]["n"], p["instant"]["n"]
        if n_p + n_i >= 1:
            sibling_deployers.append(
                {
                    "address": a,
                    "pons": n_p,
                    "instant": n_i,
                    "pons_med": p["pons"]["median_buy_eth"],
                    "instant_med": p["instant"]["median_buy_eth"],
                    "pons_first": p["pons"]["first"],
                    "pons_last": p["pons"]["last"],
                    "instant_first": p["instant"]["first"],
                    "instant_last": p["instant"]["last"],
                    "touches_seeds": sorted(seed_touch.get(a, [])),
                    "role_hint": "treasury" if a == hint_hubs[0] else ("relay" if a in hint_hubs else "sibling"),
                }
            )
    sibling_deployers.sort(key=lambda r: -(r["pons"] + r["instant"]))
    log(f"\n== Other launchers in graph: {len(sibling_deployers)} ==")
    for d in sibling_deployers[:30]:
        log(
            f"  {short(d['address'])} pons={d['pons']} instant={d['instant']} "
            f"seeds={[short(x) for x in d['touches_seeds']]}"
        )

    # Venue migration per seed (Pons → Instant or vice versa)
    log("\n== Venue shift ==")
    venue_shift = []
    for s in seeds:
        p = profiles[s]
        pons_last = parse_ts(p["pons"]["last"])
        inst_first = parse_ts(p["instant"]["first"])
        inst_last = parse_ts(p["instant"]["last"])
        pons_first = parse_ts(p["pons"]["first"])
        note = "instant-only"
        if p["pons"]["n"] and p["instant"]["n"]:
            if pons_last and inst_first and pons_last < inst_first:
                note = "pons then instant"
            elif inst_last and pons_first and inst_last < pons_first:
                note = "instant then pons"
            else:
                note = "overlapping both venues"
        elif p["pons"]["n"]:
            note = "pons-only"
        venue_shift.append(
            {
                "address": s,
                "pattern": note,
                "pons_n": p["pons"]["n"],
                "instant_n": p["instant"]["n"],
                "pons_span": [p["pons"]["first"], p["pons"]["last"]],
                "instant_span": [p["instant"]["first"], p["instant"]["last"]],
            }
        )
        log(f"  {short(s)} {note} pons={p['pons']['n']} instant={p['instant']['n']}")

    # Graph
    nodes = {}

    def add_node(addr: str, role: str):
        addr = addr.lower()
        p = profiles.get(addr) or {}
        n = nodes.setdefault(
            addr,
            {
                "id": addr,
                "short": short(addr),
                "role": role,
                "pons": (p.get("pons") or {}).get("n", 0),
                "instant": (p.get("instant") or {}).get("n", 0),
                "balance_eth": (infos.get(addr) or {}).get("coin_balance_eth"),
                "tx_count": (infos.get(addr) or {}).get("tx_count"),
                "is_contract": (infos.get(addr) or {}).get("is_contract"),
            },
        )
        rank = {
            "seed": 0,
            "treasury": 1,
            "relay": 2,
            "sibling_deployer": 3,
            "working_capital": 4,
            "counterparty": 5,
        }
        if rank.get(role, 9) < rank.get(n["role"], 9):
            n["role"] = role
        # refresh launch counts if we profiled later
        if p:
            n["pons"] = p["pons"]["n"]
            n["instant"] = p["instant"]["n"]
        return n

    for a in seeds:
        add_node(a, "seed")
    add_node(hint_hubs[0], "treasury")
    if len(hint_hubs) > 1:
        add_node(hint_hubs[1], "relay")
    for d in sibling_deployers:
        add_node(d["address"], "sibling_deployer")
    for s in shared:
        if s["address"] not in nodes:
            add_node(s["address"], "working_capital")

    edges = []
    seen_e = set()
    interesting = set(nodes)
    for src, p in profiles.items():
        if src not in interesting and src not in seeds and src not in hint_hubs:
            continue
        if src not in nodes:
            add_node(src, "working_capital")
        for peer in p["peers"]:
            vol = peer["eth_in"] + peer["eth_out"]
            if vol < MIN_FUND_ETH:
                continue
            dst = peer["address"]
            keep = (
                dst in interesting
                or dst in seeds
                or vol >= 1.0
                or len(seed_touch.get(dst, ())) >= 2
            )
            if not keep:
                continue
            if dst not in nodes:
                role = "sibling_deployer" if (profiles.get(dst) and (profiles[dst]["pons"]["n"] + profiles[dst]["instant"]["n"]) > 0) else "counterparty"
                add_node(dst, role)
            if peer["eth_in"] >= MIN_FUND_ETH:
                key = (dst, src, "fund")
                if key not in seen_e:
                    seen_e.add(key)
                    edges.append(
                        {
                            "from": dst,
                            "to": src,
                            "eth": round(peer["eth_in"], 4),
                            "n": peer["n_in"],
                            "kind": "fund",
                            "first": peer["first"],
                            "last": peer["last"],
                        }
                    )
            if peer["eth_out"] >= MIN_FUND_ETH:
                key = (src, dst, "sweep")
                if key not in seen_e:
                    seen_e.add(key)
                    edges.append(
                        {
                            "from": src,
                            "to": dst,
                            "eth": round(peer["eth_out"], 4),
                            "n": peer["n_out"],
                            "kind": "sweep",
                            "first": peer["first"],
                            "last": peer["last"],
                        }
                    )

    undirected = defaultdict(set)
    for e in edges:
        undirected[e["from"]].add(e["to"])
        undirected[e["to"]].add(e["from"])

    def component(start: str) -> set[str]:
        seen_c: set[str] = set()
        q = [start]
        while q:
            x = q.pop()
            if x in seen_c:
                continue
            seen_c.add(x)
            q.extend(undirected.get(x, ()))
        return seen_c

    seed_components = []
    assigned = set()
    for s in seeds:
        if s in assigned:
            continue
        comp = component(s)
        seed_hit = [x for x in seeds if x in comp]
        assigned.update(seed_hit)
        seed_components.append(
            {"seeds": seed_hit, "size": len(comp), "members": sorted(comp)}
        )
    log("\n== Seed connected components ==")
    for i, c in enumerate(seed_components, 1):
        log(f"  cluster {i}: seeds={[short(x) for x in c['seeds']]} nodes={c['size']}")

    # Arkham
    roster = list(
        dict.fromkeys(
            seeds
            + hint_hubs
            + [s["address"] for s in shared]
            + [d["address"] for d in sibling_deployers[:15]]
        )
    )[:36]
    log(f"\n== Arkham intel ({len(roster)}) ==")
    arkham_intel = {}
    arkham_cps = {}
    try:
        batch = arkham_post("/intelligence/address/batch/all", {"addresses": roster})
        blob = batch.get("addresses") if isinstance(batch, dict) and "addresses" in batch else batch
        if isinstance(blob, dict):
            for k, v in blob.items():
                if isinstance(k, str):
                    arkham_intel[k.lower()] = summarize_intel(v)
        (OUT / "arkham_intel_raw.json").write_text(json.dumps(batch, indent=2)[:1_500_000])
        labeled = sum(1 for v in arkham_intel.values() if v.get("entity_id") or v.get("label"))
        log(f"  intel keys={len(arkham_intel)} labeled={labeled}")
    except Exception as e:
        log(f"  intel batch failed: {e}")

    for a in seeds + hint_hubs:
        try:
            cps = arkham_get(
                f"/counterparties/address/{a}", {"limit": 40, "usdGte": "50"}
            )
            arkham_cps[a] = flatten_counterparties(cps)
            log(f"  cps {short(a)} n={len(arkham_cps[a])}")
            for c in arkham_cps[a][:5]:
                tag = c["entity_name"] or c["label"] or "unlabeled"
                log(
                    f"      {short(c['address'])} ${c['usd']:.0f} {c['flow']} {c['chain']} {tag}"
                )
        except Exception as e:
            log(f"  cps {short(a)} failed: {e}")
            arkham_cps[a] = []

    # Compact profiles for JSON (drop huge peer lists)
    slim_profiles = {}
    for a, p in profiles.items():
        slim_profiles[a] = {
            **{k: p[k] for k in p if k not in ("peers", "timeline")},
            "top_peers": p["peers"][:20],
            "timeline_n": len(p["timeline"]),
            "daily": _daily(p["timeline"]),
        }

    report = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "lookback_days": LOOKBACK_DAYS,
        "cutoff": CUTOFF.isoformat(),
        "min_fund_eth": MIN_FUND_ETH,
        "seeds": seeds,
        "hint_hubs": hint_hubs,
        "address_info": infos,
        "profiles": slim_profiles,
        "shared_counterparties": shared,
        "sibling_deployers": sibling_deployers,
        "venue_shift": venue_shift,
        "seed_components": [
            {**c, "members_preview": c["members"][:50], "members": None}
            for c in seed_components
        ],
        "graph": {"nodes": list(nodes.values()), "edges": edges},
        "arkham_intel": arkham_intel,
        "arkham_counterparties": arkham_cps,
    }
    (OUT / "cluster.json").write_text(json.dumps(report, indent=2, default=str))
    log(f"\nWrote {OUT / 'cluster.json'}")
    log(f"nodes={len(nodes)} edges={len(edges)} siblings={len(sibling_deployers)} shared={len(shared)}")


def _daily(timeline: list[dict]) -> list[dict]:
    by = defaultdict(lambda: {"pons": 0, "instant": 0, "eth": 0.0})
    for ev in timeline:
        ts = ev.get("ts") or ""
        day = ts[:10]
        if len(day) < 10:
            continue
        by[day][ev["venue"]] += 1
        by[day]["eth"] += ev.get("eth") or 0
    out = []
    for day in sorted(by):
        rec = by[day]
        out.append(
            {
                "day": day,
                "pons": rec["pons"],
                "instant": rec["instant"],
                "eth": round(rec["eth"], 3),
            }
        )
    return out


if __name__ == "__main__":
    main()
