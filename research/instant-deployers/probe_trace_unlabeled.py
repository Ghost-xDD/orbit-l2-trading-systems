#!/usr/bin/env python3
"""Read-only hop trace: new senders + Jul-19 banks + unlabeled 2b/b8 creators.

Does not arm or paste.
"""
from __future__ import annotations

import json
import os
import time
import urllib.parse
import urllib.request
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = HERE / "out" / "next-token"
OUT.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-trace-unlabeled/1.0"
PONS = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
EIS = "0x04e45aaf"
MIN = 2.0

LABELS = {
    "0x8afa869e6fc12a9b93d672cf0b06c87415cac421": "8afa",
    "0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6": "7e35",
    "0x5432c5b33248a2e35b805c2d920d93ed63e68124": "5432",
    "0x24f81fed941938f320cdd3aaf5e9301f1665654b": "24f81",
    "0x0eaced04ec017ea0d9985b6bcd16657b5b2dac78": "0eaced",
    "0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff": "777a",
    "0xa230986051d42d7db1a83a163692e82a9b16245e": "a230",
    "0xfc317aeefbe923cc48f687217b8d16fd0988b995": "fc317",
    "0xa8855064d7701171dfd50e84752fc0fa226bf5d1": "a88550",
    "0x3a5796375171ab915a7a7799a95c67769d26ab5b": "3a5796",
    "0x2b9d165a8b126690ef59390bee41ee44d8043b7e": "2b9d16",
    "0xc75f9de181e6cb4bd89aa657f28141364309d013": "C75F9",
    "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d": "f4d15",
    "0xb8d1043ae923a0a440b22b062bd0599380810dc3": "b8d104",
    "0x8569b6806ac5e569a2cbeba2ef20c99915747279": "8569",
    "0x610e95751a3aa0d10d1439662360a93248e206c7": "610e",
    "0x4c1e2f78470491d5aa0ffdb4d52f405fd1221ccf": "4c1e",
    "0x061e69a6187f738846509a1b86731acea59e7fa5": "061e69",
    "0xe1ac2d5200333b9b01602726d3172832aaaaaa8a": "e1ac",
    "0xa37e33748b54a8bf6b2cbd15f81cf6041c9e7e43": "a37e",
    "0x7e0666203f28ce60af317480e9dd1f13cf5ae2b6": "7e066620",
    "0xea2e7125": "ea2e7125",
}

TARGETS = {
    "1f944eeb": "0x1f944eeb6ec3ec869959f389cecb69301e20f7ed",
    "d1f17fc8": "0xd1f17fc8e114b8112b098a8534130bd2744ee828",
    "60699635": "0x60699635e6ec2b764ca67704cc4fb2c4bb3cd1d5",
    "426177f6": "0x426177f69beecd9da403919ab9ea5902dea7a0ee",
    "e3c1fb": "0xe3c1fb149f6061605f82a2509cf1d6141af32c3b",
    "b064e1": "0xb064e1daf2ef6211be1f9cd9f185273b66cc5dfe",
    "7e066620": "0x7e0666203f28ce60af317480e9dd1f13cf5ae2b6",
}


def log(msg: str) -> None:
    print(msg, flush=True)


def load_rpc() -> str:
    for env_path in (ROOT / "pump" / ".env", ROOT / "core" / ".env"):
        if not env_path.exists():
            continue
        for line in env_path.read_text().splitlines():
            if line.startswith("ALCHEMY_RPC="):
                v = line.split("=", 1)[1].strip().strip('"').strip("'")
                if v and "REPLACE" not in v:
                    return v
    raise SystemExit("no RPC")


RPC = load_rpc()


def rpc(method, params, retries=8):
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
            time.sleep((1.5 if getattr(e, "code", None) == 429 else 0.4) * (i + 1))
    raise RuntimeError(last)


def http_bs(path, params=None, retries=6):
    last = None
    for i in range(retries):
        try:
            q = f"?{urllib.parse.urlencode(params)}" if params else ""
            req = urllib.request.Request(
                f"{BLOCKSCOUT}{path}{q}", headers={"User-Agent": UA, "Accept": "application/json"}
            )
            with urllib.request.urlopen(req, timeout=40) as resp:
                return json.loads(resp.read())
        except Exception as e:
            last = e
            time.sleep(1.0 * (i + 1))
    raise last


def lab(a: str) -> str:
    a = (a or "").lower()
    if a in LABELS:
        return LABELS[a]
    for k, v in LABELS.items():
        if len(k) >= 10 and a.startswith(k):
            return v
    return a[:12]


def wei(v) -> float:
    try:
        if isinstance(v, str) and v.startswith("0x"):
            return int(v, 16) / 1e18
        return int(str(v or 0), 0) / 1e18
    except Exception:
        return 0.0


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or "").lower()
    return (x or "").lower()


def alchemy_native(addr, direction, pages=5, min_eth=MIN):
    key = "toAddress" if direction == "in" else "fromAddress"
    params = {
        "fromBlock": "0x0",
        "toBlock": "latest",
        key: addr,
        "category": ["external"],
        "excludeZeroValue": True,
        "order": "asc" if direction == "in" else "desc",
        "maxCount": "0x64",
        "withMetadata": True,
    }
    rows, page, cur = [], 0, dict(params)
    while page < pages:
        page += 1
        res = rpc("alchemy_getAssetTransfers", [cur]) or {}
        rows.extend(res.get("transfers") or [])
        pk = res.get("pageKey")
        if not pk:
            break
        cur = dict(params)
        cur["pageKey"] = pk
        time.sleep(0.04)
    out = []
    for x in rows:
        eth = float(x.get("value") or 0)
        if eth < min_eth:
            continue
        frm = (x.get("from") or "").lower()
        to = (x.get("to") or "").lower()
        cp = frm if direction == "in" else to
        if cp in {CAF, PONS, addr.lower()}:
            continue
        out.append(
            {
                "dir": direction,
                "eth": round(eth, 4),
                "from": frm,
                "to": to,
                "cp": cp,
                "lab": lab(cp),
                "ts": (x.get("metadata") or {}).get("blockTimestamp"),
                "hash": x.get("hash"),
            }
        )
    return out


def peek_from(addr, max_pages=4):
    methods = Counter()
    last = None
    n = 0
    eis_ge3 = 0
    sel_4d = 0
    params = {"filter": "from"}
    for _ in range(max_pages):
        data = http_bs(f"/addresses/{addr}/transactions", params) or {}
        items = data.get("items") or []
        if not items:
            break
        for it in items:
            n += 1
            if last is None:
                last = it.get("timestamp")
            m = it.get("method") or "transfer"
            methods[m] += 1
            eth = wei(it.get("value"))
            if m == "exactInputSingle" and eth >= 3:
                eis_ge3 += 1
            if m == "0x4d819a2a":
                sel_4d += 1
        nxt = data.get("next_page_params")
        if not nxt:
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)
    info = http_bs(f"/addresses/{addr}") or {}
    return {
        "balance_eth": wei(info.get("coin_balance")),
        "is_contract": info.get("is_contract"),
        "last_tx": last,
        "n_from_seen": n,
        "methods": methods.most_common(12),
        "eis_ge3_in_pages": eis_ge3,
        "sel_4d_in_pages": sel_4d,
    }


def pons_launches(addr):
    params = {
        "fromBlock": "0x0",
        "toBlock": "latest",
        "fromAddress": addr,
        "toAddress": PONS,
        "category": ["external"],
        "order": "asc",
        "maxCount": "0x3e8",
        "withMetadata": True,
        "excludeZeroValue": False,
    }
    rows, page, cur = [], 0, dict(params)
    while page < 6:
        page += 1
        res = rpc("alchemy_getAssetTransfers", [cur]) or {}
        batch = res.get("transfers") or []
        rows.extend(batch)
        pk = res.get("pageKey")
        if not pk:
            break
        cur = dict(params)
        cur["pageKey"] = pk
        time.sleep(0.04)
    first = (rows[0].get("metadata") or {}).get("blockTimestamp") if rows else None
    last = (rows[-1].get("metadata") or {}).get("blockTimestamp") if rows else None
    return {"n": len(rows), "first": first, "last": last}


def one(name, addr):
    log(f"\n=== {name} {addr} ===")
    peek = peek_from(addr)
    log(f"  bal={peek['balance_eth']:.4f} last={peek['last_tx']} methods={peek['methods'][:6]}")
    log(f"  eis_ge3_pages={peek['eis_ge3_in_pages']} 4d={peek['sel_4d_in_pages']}")
    ins = alchemy_native(addr, "in", pages=4, min_eth=1.0)
    outs = alchemy_native(addr, "out", pages=4, min_eth=1.0)
    log("  first ins ≥1:")
    for r in ins[:8]:
        log(f"    {r['ts']} {r['eth']:.2f} from {r['lab']}")
    log("  recent outs ≥1:")
    for r in outs[:8]:
        log(f"    {r['ts']} {r['eth']:.2f} to {r['lab']}")
    launches = pons_launches(addr)
    log(f"  pons launches {launches}")
    return {
        "name": name,
        "addr": addr,
        "peek": peek,
        "ins": ins[:15],
        "outs": outs[:15],
        "pons_launches": launches,
        "first_in": ins[0] if ins else None,
    }


def main():
    out = {"generated": datetime.now(timezone.utc).isoformat(), "targets": {}}
    for name, addr in TARGETS.items():
        out["targets"][name] = one(name, addr)
    (OUT / "trace_unlabeled.json").write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {OUT / 'trace_unlabeled.json'}")


if __name__ == "__main__":
    main()
