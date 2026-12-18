#!/usr/bin/env python3
"""Tonight launch + July Pons token ids + 9efdc/626c identity."""
from __future__ import annotations

import json
import time
import urllib.parse
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out" / "bceee14c"
BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-bceee-trace/1.0"

TXS = {
    "tonight_launch": "0xd3b7f3f220409a2398dade4a6f90d64e10e2359602a65f56eba547bfbedfe891",
    "buy1": "0x6eae3bdeb8",  # will resolve from recent
    "pons1": "0xfc30be4f8261c2c49263af846c114a8f44079ddd2e32002a031e3f535e867a87",
    "pons2": "0x11535bbef626247bfa842be0b05aad71a46eb9f9d4f4eb88e8860b901412c090",
    "pons3": "0xd715aef5f574201e45b5607e8434f901ab37ccbc8c0758c223a5e97e71394720",
    "buy_a": "0x5426fcbf7e",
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


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or "").lower()
    return (x or "").lower()


def dump_tx(label, h):
    if len(h) < 66:
        log(f"skip short {label} {h}")
        return None
    tx = http_bs(f"/transactions/{h}") or {}
    log(f"\n== {label} {h[:12]} {tx.get('timestamp')} method={tx.get('method')} to={addr_of(tx.get('to'))}")
    dec = tx.get("decoded_input") or {}
    if dec:
        log(f"  decoded {dec.get('method_call')}")
        for p in dec.get("parameters") or []:
            log(f"    {p.get('name')}={p.get('value')}")
    tokens = []
    for lg in tx.get("decoded_logs") or []:
        d = lg.get("decoded") or {}
        params = {p.get("name"): p.get("value") for p in (d.get("parameters") or [])}
        log(f"  log {d.get('method_call')} @{addr_of(lg.get('address'))} { {k:params[k] for k in params if k in ('token','tokenAddress','memecoin','name','symbol','asset','currency0','currency1')} }")
        for k in ("token", "tokenAddress", "memecoin", "asset"):
            if params.get(k):
                tokens.append(str(params[k]).lower())
    # raw logs token contracts
    for lg in tx.get("logs") or []:
        a = addr_of(lg.get("address"))
        if a and a not in tokens:
            pass
    created = []
    for c in tx.get("created_contract") and [tx.get("created_contract")] or []:
        created.append(addr_of(c))
        log(f"  created {addr_of(c)}")
    # token transfers on the tx
    xfers = tx.get("token_transfers") or []
    for x in xfers[:12]:
        tok = x.get("token") or {}
        log(f"  xfer {tok.get('symbol')} {tok.get('address') or tok.get('address_hash')} {x.get('from',{}).get('hash') if isinstance(x.get('from'), dict) else x.get('from')} -> {x.get('to',{}).get('hash') if isinstance(x.get('to'), dict) else x.get('to')}")
        ta = (tok.get("address") or tok.get("address_hash") or "").lower()
        if ta:
            tokens.append(ta)
    return {"tx": tx.get("hash"), "ts": tx.get("timestamp"), "method": tx.get("method"), "to": addr_of(tx.get("to")), "tokens": list(dict.fromkeys(tokens)), "decoded": dec}


def addr_info(a):
    info = http_bs(f"/addresses/{a}") or {}
    log(f"ADDR {a[:10]} name={info.get('name')} contract={info.get('is_contract')} bal={info.get('coin_balance')}")
    return info


def main():
    out = {}
    out["tonight"] = dump_tx("tonight_launch", TXS["tonight_launch"])
    for k in ("pons1", "pons2", "pons3"):
        out[k] = dump_tx(k, TXS[k])

    # also fetch the two 65050 buys by hash from trace3
    t3 = json.loads((OUT / "trace3.json").read_text())
    for r in t3.get("recent_from") or []:
        if r.get("ts", "").startswith("2026-08-15T19:48"):
            out.setdefault("buys", []).append(dump_tx("buy", r["hash"]))

    for a in [
        "0x626c3d09b65bf5d1d40e0d5f25e19fa49783b3d4",
        "0x9efdc1a8e6e94f16a228e44f3025e1f346ee0417",
        "0xfdea0be9a93253143be52c09efc895cf4b526781",
        "0xeff166aaf189323c58dc27ed1206eb2c37faacdf",
        "0x224bbe6b7a89e365db7f9d991e16f91440b433ce",
        "0x0817b4bae4d153126405c2995cb94afa5987bc48",
    ]:
        addr_info(a)

    # token pages for extracted
    toks = []
    for v in out.values():
        if isinstance(v, dict):
            toks.extend(v.get("tokens") or [])
        elif isinstance(v, list):
            for x in v:
                if x:
                    toks.extend(x.get("tokens") or [])
    for ta in list(dict.fromkeys(toks + ["0x0817b4bae4d153126405c2995cb94afa5987bc48"])):
        t = http_bs(f"/tokens/{ta}") or {}
        log(f"TOKEN {t.get('symbol')} {t.get('name')} holders={t.get('holders_count')} {ta}")

    (OUT / "trace4.json").write_text(json.dumps(out, indent=2, default=str))
    log(f"wrote {OUT / 'trace4.json'}")


if __name__ == "__main__":
    main()
