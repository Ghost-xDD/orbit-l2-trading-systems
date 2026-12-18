#!/usr/bin/env python3
"""Read-only trace of 0x5bc007c1… — identity, launches, Relay cluster."""
from __future__ import annotations

import json
import time
import urllib.parse
import urllib.request
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out" / "5bc007c1"
OUT.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
RELAY = "https://api.relay.link"
UA = "degen-5bc007-trace/1.0"
TARGET = "0x5bc007c1dd52df804dc0ccb38cf40ef830f914b1"
PONS = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
PARTY = "0x626c3d09b65bf5d1d40e0d5f25e19fa49783b3d4"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
RELAY_DEP = "0x4cd00e387622c35bddb9b4c962c136462338bc31"
INSTANT = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
HVY8 = "hvy8ubp1lus1bl9zrgw5glnhcleopbahprnx8adgmjde"

LABELS = {
    TARGET: "5bc007c1",
    PONS: "pons",
    PARTY: "PartyFactory",
    CAF: "caf681",
    RELAY_DEP: "RelayDep",
    INSTANT: "Instant",
    WETH: "WETH",
    "0xbceee14c42812f2b9d95fd3d42bc9bbfa5837427": "bceee14c",
    "0xdd84b35f1ba99da28a65850053f0659233503f03": "dd84b35f",
    "0xec2e09415de0f0a82f29a74dd2ea87d5e306a80d": "ec2e0941",
    "0xc75f9de181e6cb4bd89aa657f28141364309d013": "C75F9",
    "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d": "f4d15",
    "0x2b9d165a8b126690ef59390bee41ee44d8043b7e": "2b9d16",
    "0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc": "65050",
    "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f": "RelayRouter",
}


def log(msg: str) -> None:
    print(msg, flush=True)


def http(url, retries=6):
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA, "Accept": "application/json"})
            with urllib.request.urlopen(req, timeout=40) as resp:
                return json.loads(resp.read())
        except Exception as e:
            last = e
            time.sleep(1.0 * (i + 1))
    raise last


def bs(path, params=None):
    q = f"?{urllib.parse.urlencode(params)}" if params else ""
    return http(f"{BLOCKSCOUT}{path}{q}")


def lab(a: str) -> str:
    a = (a or "").lower()
    return LABELS.get(a, a[:10])


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or "").lower()
    return (x or "").lower()


def wei(v) -> float:
    try:
        if isinstance(v, str) and v.startswith("0x"):
            return int(v, 16) / 1e18
        return int(str(v or 0), 0) / 1e18
    except Exception:
        return 0.0


def pages(path, params, max_pages=20):
    items, cur = [], dict(params or {})
    for _ in range(max_pages):
        data = bs(path, cur) or {}
        batch = data.get("items") or []
        items.extend(batch)
        nxt = data.get("next_page_params")
        if not batch or not nxt:
            return items, True
        cur = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)
    return items, False


def dump_tx(h):
    tx = bs(f"/transactions/{h}") or {}
    dec = tx.get("decoded_input") or {}
    params = {p.get("name"): p.get("value") for p in (dec.get("parameters") or [])}
    tokens = []
    for x in tx.get("token_transfers") or []:
        tok = x.get("token") or {}
        ta = (tok.get("address") or tok.get("address_hash") or "").lower()
        if ta:
            tokens.append((tok.get("symbol"), ta))
    return {
        "ts": tx.get("timestamp"),
        "method": tx.get("method"),
        "to": addr_of(tx.get("to")),
        "decoded": dec.get("method_call"),
        "params": params,
        "tokens": tokens[:8],
        "hash": h,
    }


def main():
    addr = TARGET.lower()
    info = bs(f"/addresses/{addr}") or {}
    log(f"=== 5bc007c1 {addr} bal={wei(info.get('coin_balance')):.4f} contract={info.get('is_contract')} ===")

    froms, _ = pages(f"/addresses/{addr}/transactions", {"filter": "from"}, 15)
    tos, _ = pages(f"/addresses/{addr}/transactions", {"filter": "to"}, 8)
    ints, _ = pages(f"/addresses/{addr}/internal-transactions", {}, 8)
    methods = Counter()
    launches = []
    relays = []
    eis = []
    native_out = []
    for it in froms:
        if str(it.get("status") or "ok").lower() in ("error", "failed", "0"):
            continue
        m = it.get("method") or ("CREATE" if not it.get("to") else "transfer")
        methods[m] += 1
        to = addr_of(it.get("to"))
        val = wei(it.get("value"))
        row = {"ts": it.get("timestamp"), "eth": round(val, 4), "to": to, "to_lab": lab(to) if to else "CREATE", "method": m, "hash": it.get("hash")}
        if m in {"launchToken", "launch"} or to in {PONS, PARTY}:
            launches.append(row)
        if to == RELAY_DEP:
            relays.append(row)
        if m == "exactInputSingle" and val >= 1:
            eis.append(row)
        if val >= 0.3 and to not in {CAF, WETH, PONS}:
            native_out.append(row)

    log(f"from={len(froms)} methods={methods.most_common(12)}")
    log("recent from:")
    for it in froms[:18]:
        log(f"  {it.get('timestamp')} {wei(it.get('value')):7.3f} {(it.get('method') or ''):14} -> {lab(addr_of(it.get('to')))} {it.get('hash')[:12]}")

    log("\nlaunches:")
    for r in launches:
        log(f"  {r['ts']} {r['method']} {r['eth']} -> {r['to_lab']} {r['hash']}")
    log("relay outs:")
    for r in relays:
        log(f"  {r['ts']} {r['eth']} {r['hash']}")
    log("native out ≥0.3:")
    for r in native_out[:15]:
        log(f"  {r['ts']} {r['eth']:7.3f} -> {r['to_lab']} {r['to']}")

    log("\n=== inbound / internals ===")
    ins = []
    for it in tos:
        if str(it.get("status") or "ok").lower() in ("error", "failed", "0"):
            continue
        ins.append({"ts": it.get("timestamp"), "eth": round(wei(it.get("value")), 4), "from": addr_of(it.get("from")), "from_lab": lab(addr_of(it.get("from"))), "method": it.get("method")})
    ins.sort(key=lambda r: r.get("ts") or "")
    log(f"native in n={len(ins)}")
    for r in ins[:12]:
        log(f"  {r['ts']} {r['eth']:7.3f} from {r['from_lab']} {r['from']} {r['method']}")
    int_in = []
    for it in ints:
        if addr_of(it.get("to")) != addr:
            continue
        val = wei(it.get("value"))
        if val < 0.05:
            continue
        int_in.append({"ts": it.get("timestamp"), "eth": round(val, 4), "from": addr_of(it.get("from")), "from_lab": lab(addr_of(it.get("from")))})
    int_in.sort(key=lambda r: r.get("ts") or "")
    log("internals ≥0.05:")
    for r in int_in[:15]:
        log(f"  {r['ts']} {r['eth']:7.3f} from {r['from_lab']} {r['from']}")

    decoded = []
    for r in launches[:8]:
        d = dump_tx(r["hash"])
        decoded.append(d)
        name = None
        p = d.get("params") or {}
        if isinstance(p.get("params"), list) and p["params"]:
            name = p["params"][0]
        elif p.get("name"):
            name = p.get("name")
        log(f"\nLAUNCH {d['ts']} {d['method']} name={name} symbol={p.get('symbol')}")
        if p.get("creator"):
            log(f"  creator={p.get('creator')}")
        for sym, ta in d.get("tokens") or []:
            log(f"  token {sym} {ta}")
        # twitter-ish
        blob = json.dumps(p)
        if "x.com" in blob or "twitter" in blob.lower():
            log(f"  meta has social")

    log("\n=== Relay ===")
    try:
        rel = http(f"{RELAY}/requests/v2?user={addr}&limit=30")
        reqs = rel.get("requests") or []
    except Exception as e:
        reqs = []
        log(f"relay err {e}")
    counterparts = Counter()
    for x in reqs:
        u = (x.get("user") or "")
        rec = (x.get("recipient") or "")
        counterparts[rec] += 1
        log(f"  {x.get('createdAt')} user={u} recip={rec}")
    out_relays = reqs

    # if a Solana/home dest exists, pull its other RH users
    homes = []
    for x in reqs:
        rec = x.get("recipient") or ""
        user = (x.get("user") or "").lower()
        if rec and rec.lower() != addr and not rec.lower().startswith("0x"):
            homes.append(rec)
        if rec.lower().startswith("0x") and rec.lower() != addr and user == addr:
            homes.append(rec)
    cluster = {}
    for home in list(dict.fromkeys(homes))[:3]:
        log(f"\n=== Relay user={home} ===")
        try:
            d = http(f"{RELAY}/requests/v2?user={urllib.parse.quote(home)}&limit=30")
            others = d.get("requests") or []
        except Exception as e:
            others = []
            log(f"  err {e}")
        users = Counter()
        for x in others:
            log(f"  {x.get('createdAt')} user={x.get('user')} recip={x.get('recipient')}")
            users[x.get("user")] += 1
            users[x.get("recipient")] += 1
        cluster[home] = {"n": len(others), "parties": users.most_common()}

    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "info": {"bal": wei(info.get("coin_balance")), "contract": info.get("is_contract")},
        "methods": methods.most_common(),
        "launches": launches,
        "decoded_launches": decoded,
        "relays": relays,
        "native_out": native_out,
        "inbound": ins,
        "internals": int_in,
        "relay_requests": [
            {"ts": x.get("createdAt"), "user": x.get("user"), "recipient": x.get("recipient")}
            for x in out_relays
        ],
        "cluster": cluster,
    }
    path = OUT / "trace.json"
    path.write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
