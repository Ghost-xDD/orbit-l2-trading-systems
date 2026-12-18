#!/usr/bin/env python3
"""Peek live hub outs + hot wallet method mix. Read-only, few pages each."""
from __future__ import annotations

import json
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-sleeper-peek/1.0"
PONS = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
INSTANT = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
STRATEGY = "0x23f8209572b4a1c2ad88a42749e830791fb027f1"

HUBS = {
    "8afa": ("0x8afa869e6fc12a9b93d672cf0b06c87415cac421", 3.0),
    "7e35": ("0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6", 8.0),
    "5432": ("0x5432c5b33248a2e35b805c2d920d93ed63e68124", 2.0),
}
HOT = [
    "0x3a92eb68ba58822d6be5d09ca5727fa7796c9823",
    "0xa8855064d7701171dfd50e84752fc0fa226bf5d1",
    "0x6f1cc57493141de0cca795a998b08622b9db2e27",
    "0x8fbe8f057a0c3ba62aff9f63fd6037719d2fb68a",
    "0xaa89854a44706b4d55430e2246a5ce843a280624",
    "0x89fa3b313b75eb49ccf11b199c7f20600cf873a0",
    "0xf49356718ece3cc8cd6fee3d0ba93385d96dc707",
    "0x8569b6806ac5e569a2cbeba2ef20c99915747279",
    "0xb1c0fa7fe8db38e3e0ddc1b8963e5693d1ec767d",
    "0x7e0666203f28ce60af317480e9dd1f13cf5ae2b6",
    "0x619b26184ea96b3df7b2da39e36f345876bf03f4",
    "0xa38cf0b86e919867336d4d8ba447c45e53d98043",
    "0x7537f316cbe6157e4cdaf869b7a2992291253999",
    "0xe8733123d7fe7d10d189f7ba3431818ef3bc50e3",
    "0x086defa005905678c3ae01b08980998699910bfb",
]


def http_json(url: str, retries: int = 6):
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA, "Accept": "application/json"})
            with urllib.request.urlopen(req, timeout=45) as resp:
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            last = e
            time.sleep(float(e.headers.get("Retry-After") or (1.4 * (i + 1))))
        except Exception as e:
            last = e
            time.sleep(1.4 * (i + 1))
    raise last


def pages(path: str, max_pages: int):
    params = None
    for _ in range(max_pages):
        q = f"?{urllib.parse.urlencode(params)}" if params else ""
        data = http_json(f"{BLOCKSCOUT}{path}{q}") or {}
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        if not nxt or not items:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)


def wei_eth(v) -> float:
    try:
        return int(v or 0) / 1e18
    except Exception:
        return 0.0


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or "").lower()
    return (x or "").lower()


def peek_hub(name, addr, min_eth, max_pages=8):
    outs = []
    last_ts = None
    for tx in pages(f"/addresses/{addr}/transactions", max_pages):
        ts = tx.get("timestamp") or ""
        if last_ts is None:
            last_ts = ts
        if not ts.startswith("2026-08-1"):
            # keep going a bit into Aug 13
            if ts < "2026-08-12":
                break
        if addr_of(tx.get("from")) != addr:
            continue
        val = wei_eth(tx.get("value"))
        if val < min_eth:
            continue
        to = addr_of(tx.get("to"))
        outs.append({"ts": ts, "eth": round(val, 4), "to": to, "hash": tx.get("hash"), "status": tx.get("status")})
    return {"last_tx": last_ts, "outs": outs}


def peek_hot(addr, max_pages=6):
    info = {}
    try:
        info = http_json(f"{BLOCKSCOUT}/addresses/{addr}") or {}
    except Exception as e:
        info = {"error": str(e)}
    methods = {}
    n = 0
    last_ts = None
    native_in = []
    native_out = []
    for tx in pages(f"/addresses/{addr}/transactions", max_pages):
        n += 1
        ts = tx.get("timestamp") or ""
        if last_ts is None:
            last_ts = ts
        m = ((tx.get("method") or "") or "").split("(")[0][:40] or "transfer"
        methods[m] = methods.get(m, 0) + 1
        val = wei_eth(tx.get("value"))
        frm = addr_of(tx.get("from"))
        to = addr_of(tx.get("to"))
        if to == addr and val >= 1:
            native_in.append({"ts": ts, "eth": round(val, 4), "from": frm[:10], "from_full": frm})
        if frm == addr and val >= 1:
            native_out.append({"ts": ts, "eth": round(val, 4), "to": to[:10], "to_full": to, "method": m})
        to_full = to
        if to_full == PONS:
            methods["_pons_factory"] = methods.get("_pons_factory", 0) + 1
        if to_full in (INSTANT, STRATEGY):
            methods["_instant"] = methods.get("_instant", 0) + 1
    bal = wei_eth(info.get("coin_balance"))
    return {
        "balance_eth": round(bal, 4),
        "last_tx": last_ts,
        "pages_txs": n,
        "methods": dict(sorted(methods.items(), key=lambda x: -x[1])[:12]),
        "in_ge1": native_in[:8],
        "out_ge1": native_out[:8],
        "info_err": info.get("error"),
    }


def main():
    out = {"as_of": datetime.now(timezone.utc).isoformat(), "hubs": {}, "hot": {}}
    for name, (addr, min_eth) in HUBS.items():
        print(f"hub {name}", flush=True)
        try:
            out["hubs"][name] = {"addr": addr, **peek_hub(name, addr, min_eth)}
        except Exception as e:
            out["hubs"][name] = {"addr": addr, "error": str(e)}
        time.sleep(0.4)
    for a in HOT:
        print(f"hot {a[:10]}", flush=True)
        try:
            out["hot"][a] = peek_hot(a)
        except Exception as e:
            out["hot"][a] = {"error": str(e)}
        time.sleep(0.35)
    out_dir = Path(__file__).resolve().parent / "out" / "sleeper-network"
    out_dir.mkdir(parents=True, exist_ok=True)
    path = str(out_dir / "live_peek.json")
    with open(path, "w") as f:
        json.dump(out, f, indent=2)
    print("wrote", path)
    # compact stdout
    for name, h in out["hubs"].items():
        print(f"\n=== {name} last={h.get('last_tx')} ===")
        for o in h.get("outs") or []:
            print(f"  {o['ts']}  {o['eth']:>8.3f}  {o['to']}")
    for a, p in out["hot"].items():
        print(f"\n{a[:10]} bal={p.get('balance_eth')} last={p.get('last_tx')} methods={p.get('methods')}")


if __name__ == "__main__":
    main()
