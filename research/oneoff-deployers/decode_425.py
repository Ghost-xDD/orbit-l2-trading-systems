#!/usr/bin/env python3
"""Identify 0x425ef598 and cluster wrapping-tx initiators of e12b internals."""
from __future__ import annotations

import json
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
OUT.mkdir(parents=True, exist_ok=True)

BS = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-oneoff-decode425/1.0"
CONTRACT = "0x425ef5986d221d99a39b98b31ff6e10f66148cf5"
E12B = "0xe12b56419f23f571810c1f30709d3e66fbf893fe"
W155 = "0x1556782f1e08f7fc201727fae3e1fe9e16a15ec0"
UNISWAP = "0xcaf681a66d020601342297493863e78c959e5cb2"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
EXACT_INPUT_SINGLE = "04e45aaf"
SAMPLE_TX = "0x0f704943909373f9412cec2e291034c8e701316ed5b4944fba5119be914aba4d"


def log(msg: str) -> None:
    print(msg, flush=True)


def http(path: str, params=None, retries: int = 6):
    last = None
    for i in range(retries):
        try:
            q = f"?{urllib.parse.urlencode(params)}" if params else ""
            req = urllib.request.Request(
                f"{BS}{path}{q}",
                headers={"User-Agent": UA, "Accept": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=45) as resp:
                return json.loads(resp.read())
        except Exception as e:
            last = e
            time.sleep(0.7 * (i + 1))
    raise RuntimeError(last)


def pages(path: str, max_pages: int):
    params = None
    for _ in range(max_pages):
        data = http(path, params)
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        if not nxt or not items:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)


def wei_eth(v) -> float:
    try:
        return int(str(v)) / 1e18
    except Exception:
        return 0.0


def decode_0273(input_hex: str) -> dict:
    h = (input_hex or "").lower()
    if not h.startswith("0x0273a58c"):
        return {"error": "not 0x0273a58c", "selector": h[:10]}
    data = h[10:]
    if len(data) < 256:
        return {"error": "short", "len": len(data)}
    token = "0x" + data[24:64]
    recipient = "0x" + data[88:128]
    router = "0x" + data[152:192]
    off = int(data[192:256], 16)
    rest = data[off * 2 :]
    nested_len = int(rest[:64], 16) if len(rest) >= 64 else 0
    nested = rest[64 : 64 + nested_len * 2]
    inner_sel = nested[:8] if nested else ""
    inner = {"selector": "0x" + inner_sel, "uniswap_exactInputSingle": inner_sel == EXACT_INPUT_SINGLE}
    if inner_sel == EXACT_INPUT_SINGLE and len(nested) >= 8 + 7 * 64:
        body = nested[8:]
        inner.update(
            {
                "token_in": "0x" + body[24:64],
                "token_out": "0x" + body[88:128],
                "fee": int(body[128:192], 16),
                "swap_recipient": "0x" + body[216:256],
            }
        )
    return {
        "selector": "0x0273a58c",
        "token": token,
        "recipient": recipient,
        "router": router,
        "nested": inner,
    }


def cluster_wallet(wallet: str, max_pages: int = 16) -> dict:
    wallet = wallet.lower()
    calls = []
    for it in pages(f"/addresses/{wallet}/transactions", max_pages):
        to = ((it.get("to") or {}).get("hash") or "").lower() if it.get("to") else ""
        if to != CONTRACT:
            continue
        st = (it.get("status") or "").lower()
        if st and st not in ("ok", "success", "1"):
            continue
        calls.append(
            {
                "eth": round(wei_eth(it.get("value")), 6),
                "ts": it.get("timestamp"),
                "tx": (it.get("hash") or "").lower(),
                "method": it.get("method"),
                "initiator": ((it.get("from") or {}).get("hash") or "").lower(),
            }
        )
    log(f"  {wallet[:10]} txs→425={len(calls)} paging internals…")
    for it in pages(f"/addresses/{wallet}/internal-transactions", max_pages):
        frm = ((it.get("from") or {}).get("hash") or "").lower()
        to = ((it.get("to") or {}).get("hash") or "").lower()
        if to != wallet or frm != CONTRACT:
            continue
        val = wei_eth(it.get("value"))
        if val <= 0:
            continue
        internals.append(
            {
                "eth": round(val, 6),
                "ts": it.get("timestamp"),
                "tx": (it.get("transaction_hash") or it.get("hash") or "").lower(),
            }
        )
    wrap_samples = []
    for rec in internals[:8]:
        txh = rec["tx"]
        try:
            tx = http(f"/transactions/{txh}")
        except Exception as e:
            wrap_samples.append({"tx": txh, "error": str(e)})
            continue
        frm = ((tx.get("from") or {}).get("hash") or "").lower()
        rec["initiator"] = frm
        rec["wrap_to"] = ((tx.get("to") or {}).get("hash") or "").lower() if tx.get("to") else ""
        rec["wrap_method"] = tx.get("method")
        rec["wrap_value"] = round(wei_eth(tx.get("value")), 6)
        wrap_samples.append({"tx": txh, "from": frm, "method": tx.get("method")})
        time.sleep(0.05)
    wrap_init = Counter(r.get("initiator") for r in internals if r.get("initiator"))
    call_init = Counter(c["initiator"] for c in calls)
    call_methods = Counter(str(c["method"]) for c in calls)
    return {
        "wallet": wallet,
        "n_calls_to_425": len(calls),
        "eth_sent_to_425": round(sum(c["eth"] for c in calls), 6),
        "call_initiators": call_init.most_common(),
        "call_methods": call_methods.most_common(),
        "n_internals_from_425": len(internals),
        "eth_from_425": round(sum(r["eth"] for r in internals), 6),
        "wrap_sample_initiators": wrap_init.most_common(),
        "wrap_samples": wrap_samples,
        "sample_calls": calls[:6],
        "sample": internals[:8],
    }


def main() -> None:
    log("address info…")
    info = http(f"/addresses/{CONTRACT}")
    log(f"  contract={info.get('is_contract')} verified={info.get('is_verified')} name={info.get('name')}")
    log(f"  creator={info.get('creator_address_hash')} create_tx={info.get('creation_transaction_hash')}")

    log("sample wrap tx…")
    sample = http(f"/transactions/{SAMPLE_TX}")
    raw = sample.get("raw_input") or ""
    decoded = decode_0273(raw)
    log(f"  from={(sample.get('from') or {}).get('hash')} method={sample.get('method')} value={sample.get('value')}")
    log(f"  decoded {json.dumps(decoded)}")

    log("cluster e12b…")
    e12b = cluster_wallet(E12B, max_pages=16)
    log(
        f"  calls={e12b['n_calls_to_425']} sent={e12b['eth_sent_to_425']} "
        f"int={e12b['n_internals_from_425']} eth_back={e12b['eth_from_425']} "
        f"wrap_init={e12b['wrap_sample_initiators'][:8]}"
    )

    log("cluster 155678…")
    w155 = cluster_wallet(W155, max_pages=10)
    log(
        f"  calls={w155['n_calls_to_425']} sent={w155['eth_sent_to_425']} "
        f"int={w155['n_internals_from_425']} eth_back={w155['eth_from_425']} "
        f"wrap_init={w155['wrap_sample_initiators'][:8]}"
    )

    snapshot = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "contract": CONTRACT,
        "identity": {
            "is_contract": info.get("is_contract"),
            "is_verified": info.get("is_verified"),
            "name": info.get("name"),
            "creator": (info.get("creator_address_hash") or "").lower(),
            "creation_tx": info.get("creation_transaction_hash"),
            "balance": info.get("coin_balance"),
            "has_logs": info.get("has_logs"),
        },
        "selectors": {
            "0x0273a58c": "buy wrapper: (token, recipient, uniswapRouter, exactInputSingle calldata)",
            "0x70a08231": "balanceOf(address) — ERC20 probe",
            "0x4300081c": "unknown (not on 4byte)",
            "0x48585604": "unknown (not on 4byte)",
        },
        "verdict": (
            "Thin Uniswap V3 buy helper, not a treasury. Callers send ETH + 0x0273a58c; "
            "contract forwards to 0xcaf681 (Uniswap) via exactInputSingle(WETH→token). "
            "Internals FROM 425ef598 are leftover ETH refunds to tx.from. "
            "Same selector as the NEXORA T+7s swarm."
        ),
        "sample_tx": {
            "hash": SAMPLE_TX,
            "from": ((sample.get("from") or {}).get("hash") or "").lower(),
            "to": ((sample.get("to") or {}).get("hash") or "").lower() if sample.get("to") else None,
            "method": sample.get("method"),
            "value": sample.get("value"),
            "timestamp": sample.get("timestamp"),
            "decoded": decoded,
            "known": {"uniswap": UNISWAP, "weth": WETH},
        },
        "e12b": e12b,
        "w155678": w155,
    }
    dest = OUT / "425ef598_decode.json"
    dest.write_text(json.dumps(snapshot, indent=2, default=str) + "\n")
    log(f"wrote {dest}")


if __name__ == "__main__":
    main()
