#!/usr/bin/env python3
"""Read-only: did 1f944eeb leftover-rotate after the Jul-29 bag prints?"""
from __future__ import annotations

import json
import time
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

from probe_trace_unlabeled import CAF, PONS, addr_of, alchemy_native, http_bs, lab, rpc, wei

HERE = Path(__file__).resolve().parent
OUT = HERE / "out" / "next-token"
OUT.mkdir(parents=True, exist_ok=True)

ADDR = "0x1f944eeb6ec3ec869959f389cecb69301e20f7ed"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
EIS = "0x04e45aaf"
INSTANT_SINKS = {
    "0x0048236e",
    "0x519ff29f",
    "0x17258d70",
    "0x323ebaf1",
}
KNOWN = {
    "0xc0e40": "c0e40",
    "0x6ad398": "6ad398",
    "0xc5a195fc": "c5a195fc",
    "0x1dd58c162a": "1dd58c162a",
}


def log(msg: str) -> None:
    print(msg, flush=True)


def pages(path, max_pages=20):
    params = None
    n = 0
    while n < max_pages:
        n += 1
        data = http_bs(path, params) or {}
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        if not nxt or not items:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)


def peek_addr(a: str) -> dict:
    info = http_bs(f"/addresses/{a}") or {}
    return {
        "is_contract": bool(info.get("is_contract")),
        "balance": round(wei(info.get("coin_balance")), 4),
        "name": info.get("name") or info.get("ens_domain_name"),
        "tx_count": info.get("transactions_count") or info.get("tx_count"),
    }


def pons_count(a: str, max_pages=6) -> int:
    n = 0
    for tx in pages(f"/addresses/{a}/transactions", max_pages):
        if addr_of(tx.get("to")) == PONS:
            n += 1
    return n


def main():
    info = peek_addr(ADDR)
    log(f"balance={info['balance']} contract={info['is_contract']} txs={info['tx_count']}")

    methods = Counter()
    last = None
    n_tx = 0
    eis = []
    native_out = []
    native_in = []
    internals = []

    for tx in pages(f"/addresses/{ADDR}/transactions", 25):
        n_tx += 1
        ts = tx.get("timestamp") or ""
        if last is None:
            last = ts
        m = ((tx.get("method") or "") or "").split("(")[0][:40] or "transfer"
        methods[m] += 1
        val = wei(tx.get("value"))
        frm = addr_of(tx.get("from"))
        to = addr_of(tx.get("to"))
        inp = (tx.get("raw_input") or tx.get("decoded_input") or {})
        sel = ""
        if isinstance(inp, dict):
            sel = (inp.get("method_id") or inp.get("method_call") or "")[:10]
        else:
            sel = str(tx.get("raw_input") or "")[:10]
        if frm == ADDR and sel.lower().startswith(EIS) and val >= 2:
            dec = tx.get("decoded_input") or {}
            token = ""
            params = dec.get("parameters") if isinstance(dec, dict) else None
            if isinstance(params, list):
                for p in params:
                    name = (p.get("name") or "").lower()
                    if "token" in name or name in {"params", "path"}:
                        token = str(p.get("value") or "")[:42]
            eis.append({"ts": ts, "eth": round(val, 4), "to": to, "hash": tx.get("hash"), "token": token})
        if frm == ADDR and val >= 0.8:
            native_out.append({"ts": ts, "eth": round(val, 4), "to": to, "method": m, "hash": tx.get("hash")})
        if to == ADDR and val >= 0.8:
            native_in.append({"ts": ts, "eth": round(val, 4), "from": frm, "method": m, "hash": tx.get("hash")})

    for itx in pages(f"/addresses/{ADDR}/internal-transactions", 15):
        val = wei(itx.get("value"))
        if val < 0.8:
            continue
        internals.append(
            {
                "ts": itx.get("timestamp"),
                "eth": round(val, 4),
                "from": addr_of(itx.get("from")),
                "to": addr_of(itx.get("to")),
                "type": itx.get("type"),
                "hash": itx.get("transaction_hash") or itx.get("hash"),
            }
        )

    alc_in = alchemy_native(ADDR, "in", pages=4, min_eth=0.8)
    alc_out = alchemy_native(ADDR, "out", pages=4, min_eth=0.8)

    dests = []
    seen = set()
    for row in native_out + [{"ts": x["ts"], "eth": x["eth"], "to": x["to"], "method": "alc", "hash": x["hash"]} for x in alc_out]:
        to = (row.get("to") or "").lower()
        if not to or to in seen or to in {ADDR, CAF, PONS, WETH}:
            continue
        seen.add(to)
        peek = peek_addr(to)
        dests.append(
            {
                **row,
                "to": to,
                "lab": lab(to),
                "is_contract": peek["is_contract"],
                "dest_bal": peek["balance"],
                "dest_txs": peek["tx_count"],
                "sinkish": any(to.startswith(s) for s in INSTANT_SINKS),
            }
        )
        time.sleep(0.15)

    for d in dests:
        if d["is_contract"] or d["sinkish"]:
            d["pons"] = 0
            continue
        d["pons"] = pons_count(d["to"], 8)
        time.sleep(0.1)

    out = {
        "as_of": datetime.now(timezone.utc).isoformat(),
        "addr": ADDR,
        "info": info,
        "last_tx": last,
        "pages_txs": n_tx,
        "methods": dict(methods.most_common(16)),
        "eis_ge2": eis,
        "native_in_ge08": native_in,
        "native_out_ge08": native_out,
        "internal_ge08": internals,
        "alc_in": alc_in,
        "alc_out": alc_out,
        "leftover_dests": dests,
    }
    path = OUT / "1f944_rotate.json"
    path.write_text(json.dumps(out, indent=2))
    log(f"last_tx={last} n_tx={n_tx}")
    log(f"methods={dict(methods.most_common(10))}")
    log(f"eis n={len(eis)}")
    for e in eis:
        log(f"  EIS {e['ts']} {e['eth']} {e['hash'][:12]}")
    log(f"native in {len(native_in)} out {len(native_out)} internal {len(internals)}")
    for r in native_in:
        log(f"  IN  {r['ts']} {r['eth']} from {r['from'][:12]}")
    for r in native_out:
        log(f"  OUT {r['ts']} {r['eth']} to {r['to'][:12]} {r['method']}")
    for r in internals:
        log(f"  INT {r['ts']} {r['eth']} {r['from'][:12]} -> {r['to'][:12]}")
    log("dests:")
    for d in dests:
        log(
            f"  {d['ts']} {d['eth']} -> {d['to'][:12]} contract={d['is_contract']} "
            f"bal={d['dest_bal']} pons={d.get('pons')} sink={d['sinkish']}"
        )
    log(f"wrote {path}")


if __name__ == "__main__":
    main()
