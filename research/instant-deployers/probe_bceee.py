#!/usr/bin/env python3
"""Read-only trace of 0xbceee14c… — first-fund, leftover, launches, prints.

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
OUT = HERE / "out" / "bceee14c"
OUT.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-bceee-trace/1.0"
TARGET = "0xbceee14c42812f2b9d95fd3d42bc9bbfa5837427"
PONS = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
INSTANT = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
EIS = "0x04e45aaf"

INFRA = {
    CAF,
    PONS,
    INSTANT,
    "0x23f8209572b4a1c2ad88a42749e830791fb027f1",
    "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f",
    "0x0000000000000000000000000000000000000000",
    "0x8366a39c3a2b0d0c1354852045ba873110484185",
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
    "0xf47a150692e4d4223ff7d85150e17cf5cf105be8": "f47a1506",
    "0xc62c16c8f4cbbfa321996f17182637feeaf29c7e": "c62c16c8",
    "0x7bbc85867877e2da9215299f5c7386c4bb57454e": "7bbc8586",
    "0x453ed01b1b2f1bab741b00d692fe9aea41335aad": "453ed01b",
    "0xf1d2479f96da5c77c3aae78a0d05f6e668e64e4b": "f1d247",
    "0x7f29800f4e1548446ad19159e47b0be5adac1adf": "7f29",
    "0xc0e40feb41bfd9dd71acb098da0c7755a3ea792a": "c0e40",
    "0x476b594d4e88a5e7c096809c9f389795523be251": "476b",
    "0xda4bcee76b29efec9697fcf663601c2042043968": "da4bcee",
    "0xe3c1fb149f6061605f82a2509cf1d6141af32c3b": "e3c1fb",
    "0xb064e1daf2ef6211be1f9cd9f185273b66cc5dfe": "b064e1",
    "0x1f944eeb6ec3ec869959f389cecb69301e20f7ed": "1f944eeb",
    TARGET: "bceee14c",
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
    if a in LABELS:
        return LABELS[a]
    return a[:10]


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


def pages(path, params, max_pages=40):
    items = []
    cur = dict(params or {})
    exhausted = False
    for i in range(max_pages):
        data = http_bs(path, cur) or {}
        batch = data.get("items") or []
        items.extend(batch)
        nxt = data.get("next_page_params")
        if not batch:
            exhausted = True
            break
        if not nxt:
            exhausted = True
            break
        cur = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)
    return items, exhausted


def alchemy_xfers(addr, direction, category, pages_n=8, min_eth=0.0, to_addr=None):
    key = "toAddress" if direction == "in" else "fromAddress"
    params = {
        "fromBlock": "0x0",
        "toBlock": "latest",
        key: addr,
        "category": category,
        "excludeZeroValue": True,
        "order": "asc",
        "maxCount": "0x64",
        "withMetadata": True,
    }
    if to_addr:
        params["toAddress"] = to_addr
        if direction == "in":
            params["fromAddress"] = addr
            del params["toAddress"]
            # keep both
            params["toAddress"] = to_addr
    rows, page, cur = [], 0, dict(params)
    while page < pages_n:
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
        if eth < min_eth:
            continue
        frm = (x.get("from") or "").lower()
        to = (x.get("to") or "").lower()
        out.append(
            {
                "eth": round(eth, 6),
                "from": frm,
                "to": to,
                "from_lab": lab(frm),
                "to_lab": lab(to) if to else "CREATE",
                "ts": (x.get("metadata") or {}).get("blockTimestamp"),
                "hash": x.get("hash"),
                "cat": x.get("category"),
            }
        )
    return out


def main():
    addr = TARGET.lower()
    log(f"=== bceee14c {addr} ===")
    info = http_bs(f"/addresses/{addr}") or {}
    bal = wei(info.get("coin_balance"))
    nonce = info.get("nonce")
    is_contract = info.get("is_contract")
    log(f"bal={bal:.4f} nonce={nonce} contract={is_contract}")

    txs, exh = pages(f"/addresses/{addr}/transactions", {}, max_pages=50)
    log(f"txs={len(txs)} exhausted={exh}")

    methods = Counter()
    eis = []
    creates = []
    pons = []
    native_in = []
    native_out = []
    for it in txs:
        status = str(it.get("status") or "ok").lower()
        if status in ("error", "failed", "0"):
            continue
        m = it.get("method") or ("CREATE" if not it.get("to") else "transfer")
        methods[m] += 1
        frm, to = addr_of(it.get("from")), addr_of(it.get("to"))
        val = wei(it.get("value"))
        ts = it.get("timestamp")
        raw = it.get("raw_input") or it.get("decoded_input") or ""
        inp = ""
        if isinstance(raw, str):
            inp = raw.lower()
        elif isinstance(raw, dict):
            inp = str(raw.get("method_id") or "").lower()
        row = {
            "ts": ts,
            "eth": round(val, 6),
            "from": frm,
            "to": to,
            "from_lab": lab(frm),
            "to_lab": lab(to) if to else "CREATE",
            "method": m,
            "hash": it.get("hash"),
        }
        if frm == addr:
            if not to:
                creates.append(row)
            elif to == PONS:
                pons.append(row)
            elif to == CAF and (m == "exactInputSingle" or inp.startswith(EIS)):
                eis.append(row)
            if val >= 0.05 and to not in INFRA:
                native_out.append(row)
        if to == addr and val >= 0.05 and frm not in INFRA:
            native_in.append(row)

    native_in.sort(key=lambda r: r.get("ts") or "")
    native_out.sort(key=lambda r: r.get("ts") or "")
    eis.sort(key=lambda r: r.get("ts") or "")
    pons.sort(key=lambda r: r.get("ts") or "")
    creates.sort(key=lambda r: r.get("ts") or "")

    log(f"methods={methods.most_common(15)}")
    log(f"native in ≥0.05 n={len(native_in)}  out n={len(native_out)}")
    log(f"eis={len(eis)} pons={len(pons)} create={len(creates)}")

    log("\n-- first / fat native IN --")
    for r in native_in[:20]:
        log(f"  {r['ts']}  {r['eth']:8.3f}  from {r['from_lab']:12} {r['from']}")
    fat_in = [r for r in native_in if r["eth"] >= 1]
    log(f"  ≥1 in n={len(fat_in)}")
    for r in fat_in:
        log(f"  {r['ts']}  {r['eth']:8.3f}  from {r['from_lab']:12} {r['from']}")

    log("\n-- native OUT ≥0.5 --")
    for r in [x for x in native_out if x["eth"] >= 0.5][:30]:
        log(f"  {r['ts']}  {r['eth']:8.3f}  to {r['to_lab']:12} {r['to']}  {r['method']}")

    log("\n-- EIS --")
    for r in eis[:20]:
        log(f"  {r['ts']}  {r['eth']:8.3f}  {r['hash']}")

    log("\n-- Pons --")
    for r in pons[:8]:
        log(f"  {r['ts']}  {r['eth']:8.3f}  {r['hash']}")
    if pons:
        log(f"  first={pons[0]['ts']} last={pons[-1]['ts']} n={len(pons)}")

    log("\n-- CREATE --")
    for r in creates[:10]:
        log(f"  {r['ts']}  {r['eth']:8.3f}  {r['hash']}")

    # Alchemy internals + token txs for birth if native first-in is late/dust
    internals = alchemy_xfers(addr, "in", ["internal"], pages_n=6, min_eth=0.5)
    log("\n-- internals IN ≥0.5 --")
    for r in internals[:15]:
        log(f"  {r['ts']}  {r['eth']:8.3f}  from {r['from_lab']} {r['from']}")

    tokens, tok_exh = pages(f"/addresses/{addr}/tokens", {"type": "ERC-20"}, max_pages=5)
    log(f"\n-- token holdings n={len(tokens)} exh={tok_exh}")
    for t in tokens[:15]:
        tok = t.get("token") or {}
        log(f"  {tok.get('symbol')} {tok.get('address') or tok.get('address_hash')} value={t.get('value')}")

    # token transfers out (launches / sells)
    xfers, x_exh = pages(f"/addresses/{addr}/token-transfers", {}, max_pages=15)
    created = []
    for x in xfers:
        tok = x.get("token") or {}
        if (x.get("type") or "").lower() in ("token_minting", "mint") or addr_of(x.get("from")) in {
            "0x0000000000000000000000000000000000000000",
            addr,
        }:
            created.append(
                {
                    "ts": x.get("timestamp"),
                    "symbol": tok.get("symbol"),
                    "name": tok.get("name"),
                    "token": (tok.get("address") or tok.get("address_hash") or "").lower(),
                    "method": x.get("method"),
                }
            )
    # unique tokens seen as from=target mint-ish
    seen_tokens = []
    seen = set()
    for x in reversed(xfers):
        tok = x.get("token") or {}
        ta = (tok.get("address") or tok.get("address_hash") or "").lower()
        if not ta or ta in seen:
            continue
        seen.add(ta)
        seen_tokens.append(
            {
                "token": ta,
                "symbol": tok.get("symbol"),
                "name": tok.get("name"),
                "first_seen": x.get("timestamp"),
            }
        )
    log(f"token-transfers={len(xfers)} unique_tokens={len(seen_tokens)} exh={x_exh}")
    for t in seen_tokens[:25]:
        log(f"  {t['first_seen']}  {t['symbol']:12} {t['token']}")

    # hop first-fund counterparties one level
    hops = {}
    cps = []
    if fat_in:
        cps = list(dict.fromkeys(r["from"] for r in fat_in))
    elif native_in:
        cps = list(dict.fromkeys(r["from"] for r in native_in[:5]))
    if internals:
        cps = list(dict.fromkeys(cps + [r["from"] for r in internals if r["eth"] >= 1]))
    for cp in cps[:6]:
        if cp in INFRA or cp == addr:
            continue
        log(f"\n=== hop {lab(cp)} {cp} ===")
        cinfo = http_bs(f"/addresses/{cp}") or {}
        ctxs, _ = pages(f"/addresses/{cp}/transactions", {"filter": "to"}, max_pages=8)
        cins = []
        for it in ctxs:
            status = str(it.get("status") or "ok").lower()
            if status in ("error", "failed", "0"):
                continue
            to = addr_of(it.get("to"))
            frm = addr_of(it.get("from"))
            val = wei(it.get("value"))
            if to != cp or val < 1 or frm in INFRA:
                continue
            cins.append(
                {
                    "ts": it.get("timestamp"),
                    "eth": round(val, 4),
                    "from": frm,
                    "from_lab": lab(frm),
                    "hash": it.get("hash"),
                }
            )
        cins.sort(key=lambda r: r.get("ts") or "")
        hops[cp] = {
            "lab": lab(cp),
            "bal": wei(cinfo.get("coin_balance")),
            "contract": cinfo.get("is_contract"),
            "nonce": cinfo.get("nonce"),
            "fat_in": cins[:12],
        }
        log(f"  bal={hops[cp]['bal']:.3f} contract={hops[cp]['contract']} nonce={hops[cp]['nonce']}")
        for r in cins[:8]:
            log(f"  {r['ts']}  {r['eth']:8.3f}  from {r['from_lab']} {r['from']}")

    # join known print deployers / pons launches if present
    join = {}
    pd = HERE / "out" / "leader-pick" / "print_deployers.json"
    pl = HERE / "out" / "funding-cluster" / "pons_launches_24d.json"
    if pd.exists():
        data = json.loads(pd.read_text())
        hits = []
        blob = data if isinstance(data, list) else data.get("prints") or data.get("items") or []
        if isinstance(data, dict) and not blob:
            # maybe map token -> deployer
            for k, v in data.items():
                dep = ""
                if isinstance(v, dict):
                    dep = (v.get("deployer") or v.get("from") or "").lower()
                elif isinstance(v, str):
                    dep = v.lower()
                if dep == addr:
                    hits.append({"token": k, "row": v})
        else:
            for row in blob:
                if not isinstance(row, dict):
                    continue
                dep = (row.get("deployer") or row.get("from") or "").lower()
                if dep == addr:
                    hits.append(row)
        join["print_deployers"] = hits
        log(f"\nprint_deployers hits={len(hits)}")
        for h in hits[:15]:
            log(f"  {h}")
    if pl.exists():
        data = json.loads(pl.read_text())
        rows = data if isinstance(data, list) else data.get("launches") or data.get("items") or []
        hits = [r for r in rows if isinstance(r, dict) and (r.get("deployer") or "").lower() == addr]
        join["pons_launches_24d"] = {"n": len(hits), "first": hits[0] if hits else None, "last": hits[-1] if hits else None}
        log(f"pons_launches_24d n={len(hits)}")

    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "address": addr,
        "info": {"bal": bal, "nonce": nonce, "contract": is_contract},
        "methods": methods.most_common(20),
        "tx_pages_exhausted": exh,
        "native_in": native_in,
        "native_out_ge05": [r for r in native_out if r["eth"] >= 0.5],
        "eis": eis,
        "pons": pons,
        "creates": creates,
        "internals_in_ge05": internals,
        "tokens_seen": seen_tokens,
        "hops": hops,
        "join": join,
    }
    path = OUT / "trace.json"
    path.write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
