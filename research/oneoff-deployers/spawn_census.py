#!/usr/bin/env python3
"""How often the one-off spawn → Pons launchToken pattern fired in the last N days.

Watch the persistent ring for ≥ min-ETH outs to other EOAs, then match those
recipients (and the watch wallets themselves) against Pons TokenLaunched logs.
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
ROOT = HERE.parents[1]
OUT = HERE / "out"
OUT.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-oneoff-census/1.0"
PONS_FACTORY = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
PONS_LAUNCHED = "0x1461370115e1c2be79cb529f8cfcbd11316e789d9c6099fc83417b0b4c48c62a"

WATCH = [
    "0x8e5461994384861a7d2ff6c0984a1c07dd01cc99",
    "0xb2bf4baebad8930945c98c4e6033117bfb20937a",
    "0xe12b56419f23f571810c1f30709d3e66fbf893fe",
    "0x93a7b03eb0eb95db7cf24babbdd87a43dfb8e74b",
    "0xf30029412c43db46c5b31bef9067c6a1014e5256",
    "0x884f5129095116f0367dfa41af1c495e6b0bbdc2",
    "0x1556782f1e08f7fc201727fae3e1fe9e16a15ec0",
]
INFRA = {
    PONS_FACTORY,
    "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0",
    "0x23f8209572b4a1c2ad88a42749e830791fb027f1",
    "0x8366a39cc670b4001a1121b8f6a443a643e40951",
    "0x58daec3116aae6d93017baaea7749052e8a04fa7",
    "0x000000e200088d55c39a11f609e5f667729ad49b",
    "0x736d76699c26d0d966744cae304c000d471f7f35",
    "0x0000000000000000000000000000000000000000",
    "0x0bd7d308f8e1639fab988df18a8011f41eacad73",
    "0xcaf681a66d020601342297493863e78c959e5cb2",
    "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f",
    "0x425ef5986d221d99a39b98b31ff6e10f66148cf5",
}


def log(msg: str) -> None:
    print(msg, flush=True)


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
            k, v = line.split("=", 1)
            if k in ("ALCHEMY_RPC", "PUBLIC_RPC") and v.strip() and "REPLACE" not in v:
                return v.strip()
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
    raise RuntimeError(last)


def wei_eth(v) -> float:
    try:
        return int(str(v)) / 1e18
    except Exception:
        return 0.0


def parse_ts(ts: str | None) -> datetime | None:
    if not ts:
        return None
    try:
        return datetime.fromisoformat(ts.replace("Z", "+00:00"))
    except Exception:
        return None


def topic_addr(topic: str) -> str:
    return ("0x" + topic[-40:]).lower()


def pad_addr(addr: str) -> str:
    return "0x" + addr.lower().replace("0x", "").rjust(64, "0")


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


def watch_outs(hub: str, skip: set[str], cutoff: datetime, min_eth: float, max_pages: int) -> list[dict]:
    rows = []
    for tx in bs_pages(f"/addresses/{hub}/transactions", max_pages):
        ts = parse_ts(tx.get("timestamp"))
        if ts and ts < cutoff:
            break
        st = (tx.get("status") or "").lower()
        if st and st not in ("ok", "success", "1"):
            continue
        frm = ((tx.get("from") or {}).get("hash") or "").lower()
        if frm != hub:
            continue
        to = ((tx.get("to") or {}).get("hash") or "").lower() if tx.get("to") else ""
        if not to or to in skip:
            continue
        val = wei_eth(tx.get("value"))
        if val < min_eth:
            continue
        rows.append(
            {
                "from": hub,
                "to": to,
                "eth": round(val, 6),
                "ts": tx.get("timestamp"),
                "tx": tx.get("hash"),
            }
        )
    return rows


def pons_launches_for(deployers: list[str], from_block: int, to_block: int) -> list[dict]:
    """TokenLaunched where topic2 (deployer) is in deployers."""
    out = []
    chunk_addrs = 12
    for i in range(0, len(deployers), chunk_addrs):
        group = deployers[i : i + chunk_addrs]
        pads = [pad_addr(a) for a in group]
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
                        "tx": lg.get("transactionHash"),
                        "block": int(lg.get("blockNumber"), 16),
                        "token": topic_addr(topics[1]) if len(topics) > 1 else None,
                        "deployer": topic_addr(topics[2]),
                        "pool": topic_addr(topics[3]) if len(topics) > 3 else None,
                    }
                )
            log(f"  deployers {i}-{i+len(group)-1} blocks {cur}-{end}: {len(logs or [])} logs")
            cur = end + 1
            time.sleep(0.03)
    return out


def main() -> None:
    days = 7
    min_eth = 0.4
    cutoff = datetime.now(timezone.utc) - timedelta(days=days)
    watch = [a.lower() for a in WATCH]
    skip = set(watch) | INFRA

    log(f"spawn census  lookback={days}d  min_eth={min_eth}  watch={len(watch)}")
    drips = []
    for hub in watch:
        log(f"outs {hub}")
        rows = watch_outs(hub, skip, cutoff, min_eth, max_pages=12)
        log(f"  {len(rows)} drips ≥{min_eth} ETH")
        drips.extend(rows)
        time.sleep(0.05)

    by_to: dict[str, list] = defaultdict(list)
    for d in drips:
        by_to[d["to"]].append(d)
    recipients = sorted(by_to)
    log(f"unique drip recipients: {len(recipients)}")

    deployers = list(dict.fromkeys(watch + recipients))
    latest = int(rpc("eth_blockNumber", []), 16)
    from_block = find_block_at_or_before(cutoff)
    log(f"Pons logs blocks {from_block}-{latest}")
    launches = pons_launches_for(deployers, from_block, latest)
    log(f"matched TokenLaunched: {len(launches)}")

    hashes = list(dict.fromkeys(x["tx"] for x in launches if x.get("tx")))
    txmap: dict[str, dict] = {}
    for i in range(0, len(hashes), 40):
        chunk = hashes[i : i + 40]
        results = rpc_batch([("eth_getTransactionByHash", [h]) for h in chunk])
        for h, tx in zip(chunk, results):
            if not tx:
                continue
            txmap[h.lower()] = {
                "value_eth": int(tx.get("value") or "0x0", 16) / 1e18,
                "from": (tx.get("from") or "").lower(),
            }
        time.sleep(0.05)

    blk_ts: dict[int, datetime] = {}
    blocks = sorted({x["block"] for x in launches})
    for i in range(0, len(blocks), 40):
        chunk = blocks[i : i + 40]
        results = rpc_batch([("eth_getBlockByNumber", [hex(b), False]) for b in chunk])
        for b, blk in zip(chunk, results):
            if blk:
                blk_ts[b] = datetime.fromtimestamp(int(blk["timestamp"], 16), tz=timezone.utc)
        time.sleep(0.05)

    hits = []
    for lg in launches:
        dep = lg["deployer"]
        ts = blk_ts.get(lg["block"])
        tv = txmap.get((lg.get("tx") or "").lower()) or {}
        fund = None
        if dep in by_to and ts:
            prior = [d for d in by_to[dep] if parse_ts(d["ts"]) and parse_ts(d["ts"]) <= ts]
            if prior:
                fund = max(prior, key=lambda d: d["ts"] or "")
        gap = None
        if fund and ts:
            ft = parse_ts(fund["ts"])
            if ft:
                gap = (ts - ft).total_seconds()
        kind = "self" if dep in watch else "spawn"
        hits.append(
            {
                "kind": kind,
                "deployer": dep,
                "token": lg["token"],
                "launch_ts": ts.isoformat() if ts else None,
                "launch_eth": round(tv.get("value_eth") or 0, 4),
                "funder": None if kind == "self" else (fund["from"] if fund else None),
                "fund_eth": None if kind == "self" else (fund["eth"] if fund else None),
                "fund_ts": None if kind == "self" else (fund["ts"] if fund else None),
                "gap_sec": None if kind == "self" else gap,
                "tx": lg["tx"],
            }
        )

    hits.sort(key=lambda r: r["launch_ts"] or "")
    now = datetime.now(timezone.utc)
    last3 = [
        h
        for h in hits
        if h["launch_ts"] and datetime.fromisoformat(h["launch_ts"]) >= now - timedelta(days=3)
    ]
    spawn = [h for h in hits if h["kind"] == "spawn"]
    selfs = [h for h in hits if h["kind"] == "self"]
    fast = [h for h in spawn if h.get("gap_sec") is not None and h["gap_sec"] <= 120]
    mid = [h for h in spawn if h.get("gap_sec") is not None and 120 < h["gap_sec"] <= 3600]

    def per_day(rows):
        days_c = defaultdict(int)
        for r in rows:
            if r["launch_ts"]:
                days_c[r["launch_ts"][:10]] += 1
        return dict(sorted(days_c.items()))

    gaps = [h["gap_sec"] for h in spawn if h.get("gap_sec") is not None]
    gaps.sort()
    med_gap = gaps[len(gaps) // 2] if gaps else None

    log("\n== FREQUENCY ==")
    log(f"  7d Pons launches by this ring: {len(hits)}  (spawn {len(spawn)}, self {len(selfs)})")
    log(f"  last 3d: {len(last3)}")
    log(f"  spawn with fund→launch ≤120s: {len(fast)}")
    log(f"  spawn with fund→launch 2m–60m: {len(mid)}")
    log(f"  median fund→launch: {med_gap:.0f}s" if med_gap is not None else "  median gap: n/a")
    log(f"  per day: {per_day(hits)}")
    log(f"  unique deployers: {len({h['deployer'] for h in hits})}")
    log(f"  unique tokens: {len({h['token'] for h in hits})}")

    log("\n== LAUNCHES ==")
    for h in hits:
        gap = f"{h['gap_sec']:.0f}s" if h.get("gap_sec") is not None else "—"
        log(
            f"  {h['launch_ts'] or '?':22} {h['kind']:5} {h['launch_eth']:6.2f} ETH  "
            f"dep={h['deployer'][:10]} tok={h['token'][:10]}  via={((h.get('funder') or 'self'))[:10]}  gap={gap}"
        )

    idle = [a for a in recipients if a not in {h["deployer"] for h in hits}]
    log(f"\nfunded but no Pons launch in window: {len(idle)}")

    dest = OUT / "spawn_census.json"
    dest.write_text(
        json.dumps(
            {
                "generated_at": now.isoformat(),
                "days": days,
                "min_eth": min_eth,
                "watch": watch,
                "n_drips": len(drips),
                "n_recipients": len(recipients),
                "n_hits_7d": len(hits),
                "n_hits_3d": len(last3),
                "n_spawn": len(spawn),
                "n_self": len(selfs),
                "n_fast_120s": len(fast),
                "median_gap_sec": med_gap,
                "per_day": per_day(hits),
                "hits": hits,
                "idle_funded": idle,
            },
            indent=2,
        )
        + "\n"
    )
    log(f"\nwrote {dest}")


if __name__ == "__main__":
    main()
