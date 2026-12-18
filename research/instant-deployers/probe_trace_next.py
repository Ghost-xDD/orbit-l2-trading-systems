#!/usr/bin/env python3
"""Next hop after unlabeled dests. Read-only. Does not arm or paste."""
from __future__ import annotations

import json
import time
from datetime import datetime, timezone
from pathlib import Path

from probe_trace_unlabeled import (
    CAF,
    EIS,
    LABELS,
    OUT,
    PONS,
    addr_of,
    http_bs,
    lab,
    log,
    one,
    rpc,
    wei,
)

WETH = "0x4200000000000000000000000000000000000006"
RELAY = "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f"
INFRA = {
    CAF,
    PONS,
    RELAY,
    "0x0000000000000000000000000000000000000000",
    "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0",
}

LABELS.update(
    {
        "0x619b26184ea96b3df7b2da39e36f345876bf03f4": "619b",
        "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f": "RELAY",
        "0xe3c1fb149f6061605f82a2509cf1d6141af32c3b": "e3c1fb",
        "0xb064e1daf2ef6211be1f9cd9f185273b66cc5dfe": "b064e1",
        "0xd2f0a09c8766724793ec32b0cf67f9f02ab36716": "d2f0",
        "0x5057db132a86726bad56ce9db7da27961b289828": "5057db",
        "0x0957638e146f4094c4c68fb4d6439ef04fb40914": "0957638e",
        "0xbe5ca661d398e265ba84ed4b7a0887a57c68a39a": "be5ca661",
        "0x891d1b80037739918eccb60126599fe772fa0e76": "891d1b80",
        "0x1f944eeb6ec3ec869959f389cecb69301e20f7ed": "1f944eeb",
    }
)

NEXT = {
    "5057db": "0x5057db132a86726bad56ce9db7da27961b289828",
    "0957638e": "0x0957638e146f4094c4c68fb4d6439ef04fb40914",
    "be5ca661": "0xbe5ca661d398e265ba84ed4b7a0887a57c68a39a",
    "891d1b80": "0x891d1b80037739918eccb60126599fe772fa0e76",
}

E3_EMPTY = [
    "0xc38854d1ce78034a79f305304469aea1085badb752c0da138236bbddee7a9a98",
    "0xfb09bda8f92383f577d5de79d40362bf3d2f509a7c67df6a01917ba0e85326b7",
]
ONEF = "0x1f944eeb6ec3ec869959f389cecb69301e20f7ed"


def decode_eis_token(inp: str) -> str | None:
    h = (inp or "").lower().replace("0x", "")
    if len(h) < 8 + 64 * 7 or not h.startswith(EIS[2:]):
        return None
    body = h[8:]
    token_in = "0x" + body[24:64]
    token_out = "0x" + body[64 + 24 : 128]
    return token_out if token_in == WETH else token_in


def decode_tx(h: str) -> dict:
    tx = rpc("eth_getTransactionByHash", [h]) or {}
    rec = rpc("eth_getTransactionReceipt", [h]) or {}
    to = (tx.get("to") or "").lower()
    created = (rec.get("contractAddress") or "").lower()
    logs = rec.get("logs") or []
    topics0 = []
    for lg in logs[:8]:
        tps = lg.get("topics") or []
        if tps:
            topics0.append((tps[0], (lg.get("address") or "").lower()))
    return {
        "hash": h,
        "from": (tx.get("from") or "").lower(),
        "to": to or None,
        "value_eth": wei(tx.get("value")),
        "input_sel": (tx.get("input") or "0x")[:10],
        "input_len": len(tx.get("input") or ""),
        "status": rec.get("status"),
        "contractAddress": created or None,
        "n_logs": len(logs),
        "log0": topics0[:6],
        "type": "CREATE" if not to else "call",
    }


def alchemy_any(addr: str, direction: str, category: list[str], pages=6, min_eth=0.0):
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
        out.append(
            {
                "dir": direction,
                "cat": x.get("category"),
                "eth": round(eth, 6),
                "from": frm,
                "to": to,
                "cp": cp,
                "lab": lab(cp),
                "ts": (x.get("metadata") or {}).get("blockTimestamp"),
                "hash": x.get("hash"),
                "infra": cp in INFRA,
            }
        )
    return out


def token_meta(tok: str) -> dict:
    info = http_bs(f"/tokens/{tok}") or {}
    return {
        "token": tok,
        "name": info.get("name"),
        "symbol": info.get("symbol"),
        "holders": info.get("holders_count") or info.get("holders"),
        "exchange_rate": info.get("exchange_rate"),
    }


def token_creator(tok: str) -> dict:
    info = http_bs(f"/tokens/{tok}") or {}
    # creation via address
    addr = http_bs(f"/addresses/{tok}") or {}
    creator = addr_of(addr.get("creator_address_hash") or addr.get("creator"))
    if not creator:
        cr = addr.get("creation_transaction_hash")
        if cr:
            tx = http_bs(f"/transactions/{cr}") or {}
            creator = addr_of(tx.get("from"))
    return {
        "token": tok,
        "symbol": info.get("symbol") or addr.get("name"),
        "name": info.get("name"),
        "creator": creator or None,
        "creator_lab": lab(creator) if creator else None,
        "creation_tx": addr.get("creation_transaction_hash"),
    }


def onef_eis_and_fund():
    log("\n=== 1f944 first-fund + EIS tokens ===")
    ext_in = alchemy_any(ONEF, "in", ["external"], pages=8, min_eth=0.0)
    ext_out = alchemy_any(ONEF, "out", ["external"], pages=4, min_eth=0.05)
    int_in = []
    try:
        items = (http_bs(f"/addresses/{ONEF}/internal-transactions") or {}).get("items") or []
        for it in items:
            frm = addr_of(it.get("from"))
            to = addr_of(it.get("to"))
            eth = wei(it.get("value"))
            int_in.append(
                {
                    "dir": "in" if to == ONEF else "out",
                    "cat": "internal",
                    "eth": round(eth, 6),
                    "from": frm,
                    "to": to,
                    "cp": frm if to == ONEF else to,
                    "lab": lab(frm if to == ONEF else to),
                    "ts": it.get("timestamp"),
                    "hash": it.get("transaction_hash") or it.get("hash"),
                    "infra": (frm if to == ONEF else to) in INFRA,
                    "type": it.get("type"),
                }
            )
    except Exception as e:
        log(f"  bs internals failed: {e}")
    log(f"  external in any: {len(ext_in)}")
    for r in ext_in[:12]:
        log(f"    {r['ts']} {r['eth']:.4f} from {r['lab']} infra={r['infra']}")
    non_infra_int = [r for r in int_in if not r["infra"] and r["dir"] == "in"]
    log(f"  internal any: {len(int_in)} non-infra-in={len(non_infra_int)}")
    for r in (non_infra_int or int_in)[:12]:
        log(f"    {r['ts']} {r['eth']:.4f} from {r['lab']} infra={r['infra']} {r.get('type')}")
    log(f"  external out ≥0.05: {len(ext_out)}")
    for r in ext_out[:8]:
        log(f"    {r['ts']} {r['eth']:.4f} to {r['lab']}")

    params = {"filter": "from"}
    eis = []
    for _ in range(3):
        data = http_bs(f"/addresses/{ONEF}/transactions", params) or {}
        for it in data.get("items") or []:
            if (it.get("method") or "") != "exactInputSingle":
                continue
            eth = wei(it.get("value"))
            raw = it.get("raw_input") or it.get("decoded_input") or ""
            if isinstance(raw, dict):
                raw = ""
            tok = decode_eis_token(it.get("raw_input") or "")
            if not tok:
                # fallback: token from decoded
                dec = it.get("decoded_input") or {}
                params_d = dec.get("parameters") or []
                for p in params_d:
                    if p.get("name") == "params" and isinstance(p.get("value"), dict):
                        tok = (p["value"].get("tokenOut") or "").lower()
            eis.append(
                {
                    "ts": it.get("timestamp"),
                    "eth": round(eth, 4),
                    "hash": it.get("hash"),
                    "token": tok,
                }
            )
        nxt = data.get("next_page_params")
        if not nxt:
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)

    tokens = []
    for e in eis:
        if not e.get("token"):
            tokens.append({**e, "meta": None})
            continue
        meta = token_creator(e["token"])
        tokens.append({**e, **meta})
        log(
            f"  EIS {e['ts']} {e['eth']:.2f} {meta.get('symbol')} "
            f"creator={meta.get('creator_lab')} {e['token'][:12]}"
        )
        time.sleep(0.1)

    first_ext = next((r for r in ext_in if not r["infra"]), None) or (ext_in[0] if ext_in else None)
    first_int = next((r for r in int_in if not r["infra"]), None)
    return {
        "ext_in": ext_in[:20],
        "int_in_non_infra": non_infra_int[:20],
        "int_in_sample": int_in[:8],
        "ext_out": ext_out[:12],
        "first_ext_non_infra": first_ext,
        "first_int_non_infra": first_int,
        "eis": tokens,
    }


def e3_empty():
    log("\n=== e3c1fb empty dest txs ===")
    rows = []
    for h in E3_EMPTY:
        d = decode_tx(h)
        rows.append(d)
        log(
            f"  {d['type']} {d['value_eth']:.2f} to={d['to']} "
            f"created={d['contractAddress']} sel={d['input_sel']} logs={d['n_logs']}"
        )
        if d.get("contractAddress"):
            info = http_bs(f"/addresses/{d['contractAddress']}") or {}
            d["created_is_contract"] = info.get("is_contract")
            d["created_name"] = info.get("name")
            log(f"    created name={info.get('name')} contract={info.get('is_contract')}")
    return rows


def main():
    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "e3_empty": e3_empty(),
        "onef": onef_eis_and_fund(),
        "targets": {},
    }
    for name, addr in NEXT.items():
        out["targets"][name] = one(name, addr)
    path = OUT / "trace_next.json"
    path.write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
