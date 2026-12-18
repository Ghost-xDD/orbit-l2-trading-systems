#!/usr/bin/env python3
"""Safe 5bc007c1: owners, execs, launches, funders."""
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
BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
RELAY = "https://api.relay.link"
UA = "degen-5bc007-safe/1.0"
SAFE = "0x5bc007c1dd52df804dc0ccb38cf40ef830f914b1"
PONS = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
PARTY = "0x626c3d09b65bf5d1d40e0d5f25e19fa49783b3d4"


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


def pages(path, params, max_pages=12):
    items, cur = [], dict(params or {})
    for _ in range(max_pages):
        data = bs(path, cur) or {}
        batch = data.get("items") or []
        items.extend(batch)
        nxt = data.get("next_page_params")
        if not batch or not nxt:
            return items
        cur = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)
    return items


def peek_addr(a):
    info = bs(f"/addresses/{a}") or {}
    froms = pages(f"/addresses/{a}/transactions", {"filter": "from"}, 4)
    methods = Counter((it.get("method") or "transfer") for it in froms)
    launches = [
        it
        for it in froms
        if (it.get("method") or "") in {"launch", "launchToken"}
        or addr_of(it.get("to")) in {PONS, PARTY}
    ]
    return {
        "name": info.get("name"),
        "contract": info.get("is_contract"),
        "bal": wei(info.get("coin_balance")),
        "impl": [x.get("address") for x in (info.get("implementations") or [])],
        "methods": methods.most_common(8),
        "launches": [
            {"ts": it.get("timestamp"), "method": it.get("method"), "to": addr_of(it.get("to")), "hash": it.get("hash")}
            for it in launches
        ],
        "recent": [
            {
                "ts": it.get("timestamp"),
                "method": it.get("method"),
                "to": addr_of(it.get("to")),
                "eth": round(wei(it.get("value")), 4),
            }
            for it in froms[:8]
        ],
    }


def main():
    info = bs(f"/addresses/{SAFE}") or {}
    log(f"SAFE name={info.get('name')} impl={[x.get('address') for x in (info.get('implementations') or [])]}")
    log(f"  creator={info.get('creator_address_hash')} creation={info.get('creation_transaction_hash')}")
    log(f"  ens={info.get('ens_domain_name')} tags={info.get('private_tags')}")

    # all txs involving the safe
    txs = pages(f"/addresses/{SAFE}/transactions", {}, 10)
    log(f"txs n={len(txs)}")
    for it in txs[:20]:
        log(
            f"  {it.get('timestamp')} {wei(it.get('value')):7.3f} {(it.get('method') or ''):18} from={addr_of(it.get('from'))[:12]} to={addr_of(it.get('to'))[:12]} {it.get('hash')[:12]}"
        )

    # decode execTransactions
    execs = [it for it in txs if (it.get("method") or "") == "execTransaction"]
    log(f"\nexecTransaction n={len(execs)}")
    decoded = []
    for it in execs[:12]:
        tx = bs(f"/transactions/{it['hash']}") or {}
        dec = tx.get("decoded_input") or {}
        params = {p.get("name"): p.get("value") for p in (dec.get("parameters") or [])}
        inner_to = str(params.get("to") or "")
        data = str(params.get("data") or "")[:20]
        xfers = []
        for x in tx.get("token_transfers") or []:
            tok = x.get("token") or {}
            xfers.append(
                {
                    "sym": tok.get("symbol"),
                    "token": (tok.get("address") or tok.get("address_hash") or "").lower(),
                    "from": addr_of(x.get("from")),
                    "to": addr_of(x.get("to")),
                }
            )
        logs = []
        for lg in (tx.get("decoded_logs") or [])[:8]:
            d = lg.get("decoded") or {}
            logs.append({"m": d.get("method_call"), "addr": addr_of(lg.get("address"))})
        row = {
            "ts": tx.get("timestamp"),
            "hash": it["hash"],
            "from": addr_of(tx.get("from")),
            "inner_to": inner_to.lower() if inner_to else "",
            "value": params.get("value"),
            "data_head": data,
            "xfers": xfers[:8],
            "logs": logs,
        }
        decoded.append(row)
        log(f"  {row['ts']} inner_to={row['inner_to'][:16]} from={row['from'][:12]} xfers={[x['sym'] for x in xfers]}")
        for lg in logs[:5]:
            if lg["m"]:
                log(f"    log {lg['m'][:70]} @{lg['addr'][:12]}")

    # token transfers of the safe
    xfers = pages(f"/addresses/{SAFE}/token-transfers", {}, 8)
    tokens = {}
    for x in xfers:
        tok = x.get("token") or {}
        ta = (tok.get("address") or tok.get("address_hash") or "").lower()
        if not ta:
            continue
        tokens.setdefault(ta, {"sym": tok.get("symbol"), "name": tok.get("name"), "n": 0, "first": x.get("timestamp")})
        tokens[ta]["n"] += 1
    log("\ntokens:")
    for ta, t in list(tokens.items())[:20]:
        log(f"  {t['first']} n={t['n']:3} {t['sym']:12} {t['name']} {ta}")

    funders = {
        "7cffadcd": "0x7cffadcdbb9a739c8699b6aa686a196453f98550",
        "a9d3dc68": "0xa9d3dc682856c979f7eef91fedd78f96e03f697b",
        "d3afeb2a": "0xd3afeb2a57f70ef218aa82451c51b2fb0416ac9e",
        "2ec2a873": "0x2ec2a87375d3f97add8932a6cd5c18b8ecf2f471",
    }
    peeks = {}
    for name, a in funders.items():
        log(f"\n=== {name} {a} ===")
        peeks[name] = peek_addr(a)
        p = peeks[name]
        log(f"  name={p['name']} contract={p['contract']} bal={p['bal']:.4f} methods={p['methods']}")
        log(f"  launches={p['launches']}")
        for r in p["recent"]:
            log(f"    {r['ts']} {r['eth']:7.3f} {r['method']} -> {r['to'][:12]}")

    # Relay for a9d3 and the safe
    log("\n=== Relay a9d3 ===")
    try:
        rel = http(f"{RELAY}/requests/v2?user=0xa9d3dc682856c979f7eef91fedd78f96e03f697b&limit=20")
        for x in rel.get("requests") or []:
            log(f"  {x.get('createdAt')} user={x.get('user')} recip={x.get('recipient')}")
            peeks.setdefault("relay_a9d3", []).append({"ts": x.get("createdAt"), "user": x.get("user"), "recip": x.get("recipient")})
    except Exception as e:
        log(f"  err {e}")

    # Safe creation tx
    cth = info.get("creation_transaction_hash")
    creation = None
    if cth:
        tx = bs(f"/transactions/{cth}") or {}
        creation = {
            "ts": tx.get("timestamp"),
            "from": addr_of(tx.get("from")),
            "to": addr_of(tx.get("to")),
            "method": tx.get("method"),
        }
        log(f"\ncreation {creation}")

    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "safe": {"name": info.get("name"), "creator": info.get("creator_address_hash"), "creation_tx": cth},
        "execs": decoded,
        "tokens": tokens,
        "peeks": peeks,
        "creation": creation,
    }
    (OUT / "safe.json").write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {OUT / 'safe.json'}")


if __name__ == "__main__":
    main()
