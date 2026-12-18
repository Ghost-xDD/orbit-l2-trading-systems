#!/usr/bin/env python3
"""First-fund + dest peek for census leftovers. Native only."""
from __future__ import annotations

import json
import os
import time
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = HERE / "out" / "parallel-v3"
UA = "degen-parallel-v3-hops/1.0"
BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
MIN = 3.0
INFRA = {
    "0xcaf681a66d020601342297493863e78c959e5cb2",
    "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb",
    "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0",
    "0x23f8209572b4a1c2ad88a42749e830791fb027f1",
    "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f",
    "0x0000000000000000000000000000000000000000",
}
LABELS = {
    "0x8afa869e6fc12a9b93d672cf0b06c87415cac421": "8afa",
    "0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6": "7e35",
    "0x5432c5b33248a2e35b805c2d920d93ed63e68124": "5432",
    "0x24f81fed941938f320cdd3aaf5e9301f1665654b": "24f81",
    "0x0eaced04ec017ea0d9985b6bcd16657b5b2dac78": "0eaced",
    "0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff": "777a",
    "0xa230986051d42d7db1a83a163692e82a9b16245e": "a230",
    "0xfc317aeefbe923cc48f687217b8d16fd0988b995": "fc317",
    "0xecb429d40bde67bac0f3c8806e5a0f402134eb72": "ecb429",
    "0x4e75fa856209c84abf47f5afbb2d4e06dc75dad8": "4e75",
    "0xf49356718ece3cc8cd6fee3d0ba93385d96dc707": "f49356",
    "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d": "f4d15",
    "0xc75f9de181e6cb4bd89aa657f28141364309d013": "C75F9",
    "0xa8855064d7701171dfd50e84752fc0fa226bf5d1": "a88550",
    "0x3a5796375171ab915a7a7799a95c67769d26ab5b": "3a5796",
    "0x2b9d165a8b126690ef59390bee41ee44d8043b7e": "2b9d16",
    "0xf0171e32965c81615b317dc99a0f75964eff8a98": "f017",
    "0x619b26184ea96b3df7b2da39e36f345876bf03f4": "619b",
}

TARGETS = [
    "0x2b9d165a8b126690ef59390bee41ee44d8043b7e",
    "0x3a5796375171ab915a7a7799a95c67769d26ab5b",
    "0xb8d1043ae923a0a440b22b062bd0599380810dc3",
    "0xe1a8720ec410c4b79dcb82cc44342ec2acec5905",
    "0xf86e4fd40d1ac96d1e7c9244f6ce0821da30702c",
    "0x207005458c8448a03633bae233c36689b8a31baf",
    "0xf0171e32965c81615b317dc99a0f75964eff8a98",
    "0x519ff29f70d0709ed1525bc6bb74c368a46bc87a",
    "0x17258d70086afccc54a6c319b6448eed9dd2f633",
    "0x323ebaf19eea93701e1930fbea2f43ca379176cd",
    "0x4c1e2f78470491d5aa0ffdb4d52f405fd1221ccf",
    "0xc75f9de181e6cb4bd89aa657f28141364309d013",
    "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d",
    "0x619b26184ea96b3df7b2da39e36f345876bf03f4",
    "0xfc317aeefbe923cc48f687217b8d16fd0988b995",
    "0xa230986051d42d7db1a83a163692e82a9b16245e",
]


def log(msg: str) -> None:
    print(msg, flush=True)


def load_rpc() -> str:
    for env_path in (ROOT / "pump" / ".env", ROOT / "core" / ".env"):
        if not env_path.exists():
            continue
        for line in env_path.read_text().splitlines():
            if line.startswith("ALCHEMY_RPC="):
                return line.split("=", 1)[1].strip().strip('"').strip("'")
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
            time.sleep(0.7 * (i + 1))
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


def lab(a):
    return LABELS.get((a or "").lower(), "")


def wei(v):
    try:
        if isinstance(v, str) and v.startswith("0x"):
            return int(v, 16) / 1e18
        return int(str(v or 0), 0) / 1e18
    except Exception:
        return 0.0


def xfers(addr, direction, order="asc", pages=6):
    key = "toAddress" if direction == "in" else "fromAddress"
    params = {
        "fromBlock": "0x0",
        "toBlock": "latest",
        key: addr,
        "category": ["external"],
        "excludeZeroValue": True,
        "order": order,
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
        time.sleep(0.05)
    out = []
    for x in rows:
        eth = float(x.get("value") or 0)
        if eth < MIN:
            continue
        frm = (x.get("from") or "").lower()
        to = (x.get("to") or "").lower()
        cp = frm if direction == "in" else to
        if cp in INFRA or cp == addr.lower():
            continue
        out.append(
            {
                "dir": direction,
                "eth": round(eth, 6),
                "from": frm,
                "to": to,
                "cp": cp,
                "label": lab(cp),
                "ts": (x.get("metadata") or {}).get("blockTimestamp"),
                "hash": x.get("hash"),
            }
        )
    return out


def peek_methods(addr, max_pages=3):
    methods = {}
    last = None
    n = 0
    params = None
    for _ in range(max_pages):
        q = {"filter": "from"}
        if params:
            q = params
        data = http_bs(f"/addresses/{addr}/transactions", q)
        items = data.get("items") or []
        if not items:
            break
        for it in items:
            n += 1
            if last is None:
                last = it.get("timestamp")
            m = (it.get("method") or "transfer").split("(")[0][:40]
            methods[m] = methods.get(m, 0) + 1
        nxt = data.get("next_page_params")
        if not nxt:
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)
    return last, n, methods


def main():
    out = {"as_of": datetime.now(timezone.utc).isoformat(), "addrs": {}}
    for addr in TARGETS:
        info = http_bs(f"/addresses/{addr}") or {}
        bal = wei(info.get("coin_balance"))
        ins = xfers(addr, "in", "asc", 8)
        outs = xfers(addr, "out", "desc", 4)
        last, n, methods = peek_methods(addr)
        first = ins[0] if ins else None
        log(
            f"\n== {lab(addr) or addr[:10]} {addr} bal={bal:.4f} last={last} methods={sorted(methods.items(), key=lambda x:-x[1])[:6]}"
        )
        if first:
            log(f"  FIRST≥3 {first['ts']} {first['eth']} from {first['from']} {first['label']}")
        else:
            log("  no ≥3 first-fund")
        for r in outs[:8]:
            log(f"  out {r['ts']} {r['eth']:8.3f} -> {r['to']} {r['label']}")
        out["addrs"][addr] = {
            "label": lab(addr),
            "balance_eth": round(bal, 6),
            "is_contract": info.get("is_contract"),
            "last_tx": last,
            "methods": methods,
            "first_ge3_in": first,
            "ins": ins[:12],
            "outs": outs[:12],
        }
    path = OUT / "hops.json"
    path.write_text(json.dumps(out, indent=2))
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
