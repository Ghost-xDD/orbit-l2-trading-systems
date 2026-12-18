#!/usr/bin/env python3
"""Sibling RH EOAs that Relay to the same Solana HVY8 wallet."""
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
UA = "degen-bceee-sibs/1.0"

SIBS = {
    "bceee14c": "0xbceee14c42812f2b9d95fd3d42bc9bbfa5837427",
    "dd84b35f": "0xdd84b35f1ba99da28a65850053f0659233503f03",
    "ec2e0941": "0xec2e09415de0f0a82f29a74dd2ea87d5e306a80d",
    "96829581": "0x96829581769ef7c83e34857839fe8e39703656bd",
    "6491c05f": "0x6491c05f38db522eac401326183ac55643ef0723",
    "bd1152b7": "0xbd1152b71c8eedb22658cd3cdc88a0ae7dba0e2c",
}
PONS = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
PARTY = "0x626c3d09b65bf5d1d40e0d5f25e19fa49783b3d4"
RELAY_DEP = "0x4cd00e387622c35bddb9b4c962c136462338bc31"


def log(msg: str) -> None:
    print(msg, flush=True)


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


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or "").lower()
    return (x or "").lower()


def wei(v) -> float:
    try:
        return int(str(v or 0), 0) / 1e18
    except Exception:
        return 0.0


def pages(path, params, max_pages=8):
    items, cur = [], dict(params or {})
    for _ in range(max_pages):
        data = http_bs(path, cur) or {}
        batch = data.get("items") or []
        items.extend(batch)
        nxt = data.get("next_page_params")
        if not batch or not nxt:
            return items
        cur = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)
    return items


def peek(name, addr):
    info = http_bs(f"/addresses/{addr}") or {}
    froms = pages(f"/addresses/{addr}/transactions", {"filter": "from"}, 6)
    methods = Counter()
    launches = []
    relays = []
    for it in froms:
        m = it.get("method") or "transfer"
        methods[m] += 1
        to = addr_of(it.get("to"))
        if m in {"launchToken", "launch"} or to in {PONS, PARTY}:
            launches.append({"ts": it.get("timestamp"), "method": m, "to": to, "hash": it.get("hash")})
        if to == RELAY_DEP:
            relays.append({"ts": it.get("timestamp"), "eth": round(wei(it.get("value")), 4), "hash": it.get("hash")})
    log(f"\n=== {name} {addr} bal={wei(info.get('coin_balance')):.4f} contract={info.get('is_contract')} ===")
    log(f"  methods {methods.most_common(10)}")
    log(f"  launches {launches}")
    log(f"  relay outs {relays[:8]}")
    return {
        "bal": wei(info.get("coin_balance")),
        "methods": methods.most_common(12),
        "launches": launches,
        "relays": relays,
        "n_from": len(froms),
    }


def main():
    out = {"generated": datetime.now(timezone.utc).isoformat(), "sibs": {}}
    for name, addr in SIBS.items():
        out["sibs"][name] = peek(name, addr)
    (OUT / "sibs.json").write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {OUT / 'sibs.json'}")


if __name__ == "__main__":
    main()
