#!/usr/bin/env python3
"""Focused: launches, tonight Odin, 9efdc/16cf identity. No router hops."""
from __future__ import annotations

import json
import time
import urllib.parse
import urllib.request
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out" / "bceee14c"
BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-bceee-trace/1.0"
TARGET = "0xbceee14c42812f2b9d95fd3d42bc9bbfa5837427"
ODIN = "0x2c1f6272b41a5a23930bb3df21dac0c76c2db6f8"
PONS = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"

KNOWN = {
    "0xc75f9de181e6cb4bd89aa657f28141364309d013": "C75F9",
    "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d": "f4d15",
    "0x2b9d165a8b126690ef59390bee41ee44d8043b7e": "2b9d16",
    "0xb8d1043ae923a0a440b22b062bd0599380810dc3": "b8d104",
    "0x8569b6806ac5e569a2cbeba2ef20c99915747279": "8569",
    "0x453ed01b1b2f1bab741b00d692fe9aea41335aad": "453ed01b",
    "0xf1d2479f96da5c77c3aae78a0d05f6e668e64e4b": "f1d247",
    "0xa230986051d42d7db1a83a163692e82a9b16245e": "a230",
    "0xfc317aeefbe923cc48f687217b8d16fd0988b995": "fc317",
    "0x476b594d4e88a5e7c096809c9f389795523be251": "476b",
    "0x1f944eeb6ec3ec869959f389cecb69301e20f7ed": "1f944eeb",
    TARGET: "bceee14c",
}


def log(msg: str) -> None:
    print(msg, flush=True)


def http_bs(path, params=None, retries=8):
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
    return KNOWN.get(a, a[:10])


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


def pages(path, params, max_pages=20):
    items, cur = [], dict(params or {})
    for _ in range(max_pages):
        data = http_bs(path, cur) or {}
        batch = data.get("items") or []
        items.extend(batch)
        nxt = data.get("next_page_params")
        if not batch or not nxt:
            return items, True
        cur = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)
    return items, False


def addr_info(a):
    info = http_bs(f"/addresses/{a}") or {}
    return {
        "address": a,
        "lab": lab(a),
        "name": info.get("name") or info.get("ens_domain_name"),
        "contract": info.get("is_contract"),
        "bal": wei(info.get("coin_balance")),
        "impl": [x.get("address") for x in (info.get("implementations") or [])],
    }


def main():
    # identities
    for a in [
        "0x9efdc1a8e6e94f16a228e44f3025e1f346ee0417",
        "0x16cf6788b762ee8969744586ed16fc5705140dd7",
        "0x8876789976decbfcbbbe364623c63652db8c0904",
        "0xef391eff711ab6dc135afde7fda52d8a8543a4f7",
    ]:
        i = addr_info(a)
        log(f"ID {i['lab']} contract={i['contract']} name={i['name']} bal={i['bal']:.4f} impl={i['impl']}")

    # recent from-txs tonight
    log("\n=== bceee recent from ===")
    froms, _ = pages(f"/addresses/{TARGET}/transactions", {"filter": "from"}, max_pages=6)
    for it in froms[:25]:
        log(
            f"  {it.get('timestamp')}  {wei(it.get('value')):7.3f}  {it.get('method'):14} -> {lab(addr_of(it.get('to')))} {addr_of(it.get('to'))} {it.get('hash')[:12]}"
        )

    # Pons launches
    log("\n=== pons launch receipts ===")
    hashes = [
        "0xfc30be4f8261c2c49263af846c114a8f44079ddd2e32002a031e3f535e867a87",
        "0x11535bbef626247bfa842be0b05aad71a46eb9f9d4f4eb88e8860b901412c090",
        "0xd715aef5f574201e45b5607e8434f901ab37ccbc8c0758c223a5e97e71394720",
    ]
    launches = []
    for h in hashes:
        tx = http_bs(f"/transactions/{h}") or {}
        logs = []
        for lg in tx.get("decoded_logs") or []:
            dec = lg.get("decoded") or {}
            params = {p.get("name"): p.get("value") for p in (dec.get("parameters") or [])}
            logs.append({"method": dec.get("method_call"), "addr": addr_of(lg.get("address")), "params": params})
        token = None
        for lg in logs:
            p = lg["params"]
            for k in ("token", "tokenAddress", "memecoin", "asset"):
                if p.get(k):
                    token = str(p[k]).lower()
        launches.append({"hash": h, "ts": tx.get("timestamp"), "method": tx.get("method"), "logs": logs, "token": token})
        log(f"  {tx.get('timestamp')} {tx.get('method')} token={token}")
        for lg in logs[:8]:
            if lg["method"]:
                log(f"    {lg['method'][:80]} {lg['addr'][:12]}")

    # also 'launch' method (1x)
    log("\n=== other launch-like from ===")
    for it in froms:
        if (it.get("method") or "") in {"launch", "launchToken"}:
            log(f"  {it.get('timestamp')} {it.get('method')} {it.get('hash')}")

    # Odin token
    log("\n=== Odin token ===")
    tok = http_bs(f"/tokens/{ODIN}") or {}
    log(f"  name={tok.get('name')} symbol={tok.get('symbol')} holders={tok.get('holders')} exch={tok.get('exchange_rate')}")
    log(f"  creator? {tok}")
    holders, _ = pages(f"/tokens/{ODIN}/holders", {}, max_pages=3)
    log("  top holders:")
    for h in holders[:12]:
        addr = addr_of(h.get("address"))
        log(f"    {lab(addr):12} {addr} value={h.get('value')}")

    xfers, _ = pages(f"/tokens/{ODIN}/transfers", {}, max_pages=8)
    buyers = Counter()
    fat = []
    for x in xfers:
        frm, to = addr_of(x.get("from")), addr_of(x.get("to"))
        buyers[to] += 1
        fat.append({"ts": x.get("timestamp"), "from": frm, "to": to, "from_lab": lab(frm), "to_lab": lab(to), "method": x.get("method")})
    log(f"  transfers={len(xfers)} unique dests={len(buyers)}")
    log("  first 15 transfers:")
    for r in list(reversed(xfers))[:15] if False else sorted(fat, key=lambda r: r.get("ts") or "")[:15]:
        log(f"    {r['ts']} {r['from_lab']:12} -> {r['to_lab']:12} {r['method']}")
    known_in_odin = [a for a in buyers if a in KNOWN]
    log(f"  known dests in sample: {[(lab(a), buyers[a]) for a in known_in_odin]}")

    # token counters for CRUMBS / Hoodbot / TDIRTY / SBTC — who created
    for label, ta in [
        ("CRUMBS", "0xe0d05ea83582f97599211e9a321449adcbe05573"),
        ("Hoodbot", "0x5d35f7c2b99fcf35de8ca47fd1c80e4ffe32ecde"),
        ("TDIRTY", "0xaaa2a9ff3632b19bca22f175d53d73dc329cfb64"),
        ("SBTC", "0x98e50425dba3777e10bcf6de5baae068ae11bf89"),
        ("Odin", ODIN),
        ("ONGR", "0x0817b4bae4d153126405c2995cb94afa5987bc48"),
    ]:
        t = http_bs(f"/tokens/{ta}") or {}
        log(f"TOKEN {label} {t.get('name')} holders={t.get('holders')} type={t.get('type')}")

    # join print_deployers
    pd = HERE / "out" / "leader-pick" / "print_deployers.json"
    hits = []
    if pd.exists():
        data = json.loads(pd.read_text())
        toks = {ODIN}
        for L in launches:
            if L.get("token"):
                toks.add(L["token"])
        for row in data if isinstance(data, list) else []:
            if (row.get("token") or "").lower() in toks or (row.get("deployer") or "").lower() == TARGET:
                hits.append(row)
        log(f"\nprint_deployers hits={len(hits)}")
        for r in hits[:20]:
            log(f"  {r}")

    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "launches": launches,
        "odin": {"token": tok, "holders": holders[:15], "xfers_n": len(xfers)},
        "print_hits": hits,
        "recent_from": [
            {
                "ts": it.get("timestamp"),
                "method": it.get("method"),
                "to": addr_of(it.get("to")),
                "eth": wei(it.get("value")),
                "hash": it.get("hash"),
            }
            for it in froms[:30]
        ],
    }
    (OUT / "trace3.json").write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {OUT / 'trace3.json'}")


if __name__ == "__main__":
    main()
