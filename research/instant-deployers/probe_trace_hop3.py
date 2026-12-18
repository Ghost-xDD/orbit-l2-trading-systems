#!/usr/bin/env python3
"""Hop 3: 1f944 funders, 5057 first-in, new census repeats, be5ca first-in."""
from __future__ import annotations

import json
import time
from datetime import datetime, timezone

from probe_trace_next import (
    INFRA,
    RELAY,
    alchemy_any,
    decode_tx,
    token_creator,
)
from probe_trace_unlabeled import (
    CAF,
    LABELS,
    OUT,
    addr_of,
    http_bs,
    lab,
    log,
    one,
    rpc,
    wei,
)

LABELS.update(
    {
        "0x0048236efc26147a1f1f61512495f9ad6a9161db": "0048236e",
        "0x519ff29f70d0709ed1525bc6bb74c368a46bc87a": "519ff29f",
        "0xe83b11faa5693e68388785feca3595c6805dfb9a": "e83b11fa",
        "0x4ff6ba2f58": "4ff6ba2f",
        "0xee709c8032e25a549116fd6eeb9316ea76b7b141": "ee709c",
        "0xad597280c94b0f23d18a78037c961df7782d2c2f": "ad597280",
        "0x300fa9d99e4714c5f4a1e7332bfa034c7692af50": "300fa9d9",
        "0xdfea5703b91ef395388792347fd1c4f4fbfdce42": "dfea5703",
        "0xbe5ca661d398e265ba84ed4b7a0887a57c68a39a": "be5ca661",
    }
)

HOP3 = {
    "0048236e": "0x0048236efc26147a1f1f61512495f9ad6a9161db",
    "519ff29f": "0x519ff29f70d0709ed1525bc6bb74c368a46bc87a",
    "e83b11fa": "0xe83b11faa5693e68388785feca3595c6805dfb9a",
    "4ff6ba2f": "0x4ff6ba2f580d62301201e0642141cb3f5d5c3c5e",  # placeholder if wrong
    "ee709c": "0xee709c8032e25a549116fd6eeb9316ea76b7b141",
    "ad597280": "0xad597280c94b0f23d18a78037c961df7782d2c2f",
    "300fa9d9": "0x300fa9d99e4714c5f4a1e7332bfa034c7692af50",
    "dfea5703": "0xdfea5703b91ef395388792347fd1c4f4fbfdce42",
}

FUND_TXS = [
    "0xeae7b7f01cceb2c27d3877bb3672fd2a5424be770d909dcaa0dde9ea15a33957",  # 9 ETH
    "0x76032b78846be78e97e41839735cc6eab38117a128f32847cbb93e9c1d3bc040",  # 2 ETH
]
TOKEN = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
BE5 = "0xbe5ca661d398e265ba84ed4b7a0887a57c68a39a"


def resolve_4ff6():
    """5057 first-in from was truncated in logs; read full from trace_next."""
    raw = json.loads((OUT / "trace_next.json").read_text())
    ins = (raw.get("targets") or {}).get("5057db", {}).get("ins") or []
    for r in ins:
        if (r.get("from") or "").startswith("0x4ff6ba2f"):
            return r["from"]
    return None


def peek_addr(addr: str) -> dict:
    info = http_bs(f"/addresses/{addr}") or {}
    return {
        "addr": addr,
        "is_contract": info.get("is_contract"),
        "name": info.get("name"),
        "balance_eth": wei(info.get("coin_balance")),
        "impl": info.get("implementations") or info.get("implementation_address"),
        "creator": addr_of(info.get("creator_address_hash") or info.get("creator")),
    }


def be5_first_in():
    log("\n=== be5ca661 first-in any size ===")
    ext = alchemy_any(BE5, "in", ["external"], pages=6, min_eth=0.0)
    log(f"  external in any: {len(ext)}")
    for r in ext[:12]:
        log(f"    {r['ts']} {r['eth']:.4f} from {r['lab']} infra={r['infra']}")
    first = next((r for r in ext if not r["infra"]), None)
    return {"ext_in": ext[:20], "first_non_infra": first}


def fund_tx_decode():
    log("\n=== 1f944 fund txs (who called the 9/2) ===")
    rows = []
    for h in FUND_TXS:
        d = decode_tx(h)
        rows.append(d)
        log(
            f"  {d['value_eth']:.2f} from={lab(d['from'])} to={lab(d['to'] or '')} "
            f"sel={d['input_sel']} created={d['contractAddress']}"
        )
        # outer from via bs
        tx = http_bs(f"/transactions/{h}") or {}
        frm = addr_of(tx.get("from"))
        to = addr_of(tx.get("to"))
        d["bs_from"] = frm
        d["bs_to"] = to
        d["bs_method"] = tx.get("method")
        log(f"    bs {tx.get('method')} from {lab(frm)} to {lab(to)}")
    return rows


def main():
    four = resolve_4ff6()
    if four:
        HOP3["4ff6ba2f"] = four
        LABELS[four] = "4ff6ba2f"
        log(f"resolved 4ff6ba2f {four}")
    else:
        log("WARN 4ff6ba2f not resolved; skipping placeholder")
        HOP3.pop("4ff6ba2f", None)

    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "token": token_creator(TOKEN),
        "fund_txs": fund_tx_decode(),
        "be5_first": be5_first_in(),
        "peeks": {},
        "targets": {},
    }
    log(f"\n token {out['token']}")

    for name, addr in list(HOP3.items()):
        out["peeks"][name] = peek_addr(addr)
        log(f"  peek {name} contract={out['peeks'][name]['is_contract']} name={out['peeks'][name]['name']}")

    for name, addr in HOP3.items():
        out["targets"][name] = one(name, addr)

    path = OUT / "trace_hop3.json"
    path.write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
