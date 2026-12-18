#!/usr/bin/env python3
"""Expand the 8e5b desk from seeds into a full watchlist + mirror roster.

A wallet is a TRADER if it spends ETH into the GMGN / MetaMask routers at least
MIN_BUYS times. A wallet is a FUNDER if it is not a trader but moves 0.02-6 ETH
with at least two cluster members. Wallets with huge transfer counts are RAILS
(public funders, bridges, solvers) and are never followed.

Never prints RPC URLs or keys.
"""
from __future__ import annotations

import json
import os
import sys
import time
import urllib.request
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = Path(__file__).resolve().parent / "out"
OUT.mkdir(parents=True, exist_ok=True)

SEEDS = [
    "0x8e5be88bc7b89db9b50722e04c459c78f83ee3eb",
    "0xc6dd11e2139be11c4224f2e295a9c77153da8614",
    "0x84e87b1b557f4d08930a933d5aff9f109c924390",
    "0xf1299ea0f174092fd67986e52d3e1206c35098b5",
]
ROUTERS = {
    "0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc",
    "0xfd1b271f235e5230eaee9d914ccb1af495bfb758",
    "0xf5307745c61de69bf033edfe6a8771256275a323",
}
IGNORE = {
    "0x0000000000000000000000000000000000000000",
    "0x4cd00e387622c35bddb9b4c962c136462338bc31",  # RelayDepository
    "0xf70da97812cb96acdf810712aa562db8dfa3dbef",  # Relay solver
}

REJECT = {
    "0x3d90e59212b2382de80eca721efbda673574253a",
    "0x6a1e3ffebad7fbb62c754f5b0e9b0ed6d7cce3f0",
    "0x209e8af5d8c21d900d0b8cd777dbe6bf8f9cfe86",
    "0x9e7042a50c55fdb64eb267aa5815291e2c1f7cdd",
    "0xa9047b5bc6bb89e2e935abc3a7461526ac551882",
    "0x8139bcc3ab093f1c2fe8359256e3443864f31816",
    "0x65cf4ed02cebbffcbbc0878762ebeb18070a39a5",
}

TRUSTED = {
    "0xc6dd11e2139be11c4224f2e295a9c77153da8614",
    "0x8e5be88bc7b89db9b50722e04c459c78f83ee3eb",
}

GROUP = "cabal-8e5b"
QUORUM = 3
MAX_HOLD_SECS = 720

FROM_BLOCK = 55_000_000
MIN_BUYS = 3
MIN_BUY_ETH = 0.005
LINK_MIN, LINK_MAX = 0.02, 6.0
RAIL_PAGES = 4
MAX_NODES = 400
MAX_DEPTH = 3
ACTIVE_DAYS = 14


ENDPOINT = "https://robinhood-mainnet.g.alchemy.com/v2/"


def load_rpc() -> str:
    """Research only: uses the local-only key so Desk B's quota is never touched."""
    key = os.environ.get("ALCHEMY_KEY_LOCAL_ONLY", "").strip()
    if not key:
        p = ROOT / "docs/superpowers/.env"
        if p.is_file():
            for line in p.read_text().splitlines():
                if line.startswith("ALCHEMY_KEY_LOCAL_ONLY="):
                    key = line.split("=", 1)[1].strip().strip('"').strip("'")
    if not key:
        raise SystemExit("ALCHEMY_KEY_LOCAL_ONLY not set. Do not print it.")
    return ENDPOINT + key


RPC = load_rpc()


def post(payload):
    body = json.dumps(payload).encode()
    last = None
    for i in range(6):
        try:
            req = urllib.request.Request(
                RPC,
                data=body,
                headers={"Content-Type": "application/json", "User-Agent": "cabal-8e5b/1"},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=60) as resp:
                return json.loads(resp.read())
        except Exception as e:  # noqa: BLE001
            last = e
            time.sleep(0.5 * (i + 1))
    raise RuntimeError(f"rpc failed: {type(last).__name__}")


def rpc(method, params):
    d = post({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    if d.get("error"):
        raise RuntimeError(str(d["error"])[:200])
    return d.get("result")


def transfers(addr: str, direction: str):
    """Returns (rows, hit_cap). direction is fromAddress or toAddress."""
    rows, page, pages = [], None, 0
    while True:
        params = {
            direction: addr,
            "category": ["external"],
            "order": "asc",
            "maxCount": "0x3e8",
            "fromBlock": hex(FROM_BLOCK),
            "toBlock": "latest",
            "withMetadata": True,
            "excludeZeroValue": False,
        }
        if page:
            params["pageKey"] = page
        res = rpc("alchemy_getAssetTransfers", [params]) or {}
        rows.extend(res.get("transfers") or [])
        pages += 1
        page = res.get("pageKey")
        if not page:
            return rows, False
        if pages >= RAIL_PAGES:
            return rows, True
        time.sleep(0.03)


def is_contract_batch(addrs: list[str]) -> dict[str, bool]:
    out = {}
    for i in range(0, len(addrs), 50):
        chunk = addrs[i : i + 50]
        payload = [
            {"jsonrpc": "2.0", "id": j, "method": "eth_getCode", "params": [a, "latest"]}
            for j, a in enumerate(chunk)
        ]
        data = post(payload)
        by_id = {x.get("id"): x for x in data if isinstance(x, dict)}
        for j, a in enumerate(chunk):
            code = (by_id.get(j) or {}).get("result") or "0x"
            out[a] = code not in ("0x", "0x0")
    return out


def ts(row) -> str:
    return ((row.get("metadata") or {}).get("blockTimestamp") or "")


def val(row) -> float:
    try:
        return float(row.get("value") or 0)
    except (TypeError, ValueError):
        return 0.0


def profile(addr: str):
    outs, cap_o = transfers(addr, "fromAddress")
    ins, cap_i = transfers(addr, "toAddress")
    rail = cap_o or cap_i
    buys, links = [], defaultdict(lambda: {"in": 0.0, "out": 0.0, "n": 0})
    for r in outs:
        to = (r.get("to") or "").lower()
        v = val(r)
        if to in ROUTERS:
            if v >= MIN_BUY_ETH:
                buys.append((ts(r), v, r.get("hash")))
            continue
        if to in IGNORE or not to:
            continue
        if LINK_MIN <= v <= LINK_MAX:
            links[to]["out"] += v
            links[to]["n"] += 1
    for r in ins:
        frm = (r.get("from") or "").lower()
        v = val(r)
        if frm in ROUTERS or frm in IGNORE or not frm:
            continue
        if LINK_MIN <= v <= LINK_MAX:
            links[frm]["in"] += v
            links[frm]["n"] += 1
    buys.sort()
    return {
        "addr": addr,
        "rail": rail,
        "n_out": len(outs),
        "n_in": len(ins),
        "buys": buys,
        "links": dict(links),
    }


def main():
    prof: dict[str, dict] = {}
    depth: dict[str, int] = {s: 0 for s in SEEDS}
    queue = list(SEEDS)
    t0 = time.time()
    while queue and len(prof) < MAX_NODES:
        a = queue.pop(0)
        if a in prof:
            continue
        p = profile(a)
        prof[a] = p
        trader = len(p["buys"]) >= MIN_BUYS
        p["trader"] = trader or a in SEEDS
        print(
            f"[{len(prof):3}] d{depth[a]} {a[:10]} "
            f"{'RAIL ' if p['rail'] else ''}"
            f"{'TRADER' if p['trader'] else '      '} buys={len(p['buys']):3} "
            f"links={len(p['links']):3} t={int(time.time()-t0)}s",
            flush=True,
        )
        if p["rail"]:
            continue
        if depth[a] >= MAX_DEPTH:
            continue
        for n in p["links"]:
            if n not in depth and n not in prof:
                depth[n] = depth[a] + 1
                queue.append(n)

    codes = is_contract_batch(list(prof))
    members = {a for a, p in prof.items() if not p["rail"] and not codes.get(a) and a not in REJECT}
    trader_set = {a for a in members if prof[a]["trader"]}

    # funders: non-traders linked to >=2 distinct traders
    funders = {}
    for a in members - trader_set:
        linked = [n for n in prof[a]["links"] if n in trader_set]
        if len(linked) >= 2:
            funders[a] = linked

    now = datetime.now(timezone.utc)
    rows = []
    for a in sorted(trader_set):
        p = prof[a]
        b = p["buys"]
        last = b[-1][0] if b else ""
        first = b[0][0] if b else ""
        try:
            age = (now - datetime.fromisoformat(last.replace("Z", "+00:00"))).days if last else None
        except ValueError:
            age = None
        eth = sum(x[1] for x in b)
        med = sorted(x[1] for x in b)[len(b) // 2] if b else 0.0
        seed_links = [n for n in p["links"] if n in SEEDS or n in funders or n in trader_set]
        rows.append(
            {
                "address": a,
                "seed": a in SEEDS,
                "depth": depth.get(a),
                "buys": len(b),
                "eth_spent": round(eth, 4),
                "median_clip": round(med, 4),
                "first_buy": first,
                "last_buy": last,
                "days_since_last": age,
                "linked_members": len(seed_links),
            }
        )

    rows.sort(key=lambda r: (r["days_since_last"] is None, r["days_since_last"] or 0))
    rails = sorted(a for a, p in prof.items() if p["rail"])
    result = {
        "generated": now.isoformat(),
        "traders": rows,
        "funders": [{"address": a, "linked_traders": sorted(l)} for a, l in funders.items()],
        "rails": rails,
        "contracts": sorted(a for a, c in codes.items() if c),
        "scanned": len(prof),
    }
    (OUT / "watchlist.json").write_text(json.dumps(result, indent=2))

    roster = []
    for r in rows:
        if r["days_since_last"] is None or r["days_since_last"] > ACTIVE_DAYS:
            continue
        entry = {
            "address": r["address"],
            "min_leader_wei": "0",
            "first_buy_wins": True,
            "reentries": False,
            "exit_mode": "mirror_proportion",
            "match_leader": False,
            "patched_copy": False,
            "size_by_asset": {},
            "group": GROUP,
            "quorum": QUORUM,
            "max_hold_secs": MAX_HOLD_SECS,
        }
        if r["address"] in TRUSTED:
            entry["trusted"] = True
        roster.append(entry)
    (OUT / "roster.json").write_text(json.dumps(roster, indent=2))

    print("\n=== SUMMARY ===")
    print(f"scanned {len(prof)}  traders {len(rows)}  funders {len(funders)}  rails {len(rails)}")
    print(f"active in last {ACTIVE_DAYS}d: {len(roster)}")
    print("\nTRADERS (newest first)")
    for r in rows:
        tag = "SEED " if r["seed"] else "     "
        print(
            f" {tag}{r['address']} buys={r['buys']:3} eth={r['eth_spent']:7.3f} "
            f"clip={r['median_clip']:.3f} last={r['last_buy'][:10]} ({r['days_since_last']}d) d{r['depth']}"
        )
    print("\nFUNDERS")
    for a, l in funders.items():
        print(f" {a} -> {len(l)} traders")
    print("\nRAILS skipped:", len(rails))
    return 0


if __name__ == "__main__":
    sys.exit(main())
