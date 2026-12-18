#!/usr/bin/env python3
"""Last 5 fat EIS per live leader: deployer, age, spacing, cross-leader overlap."""
from __future__ import annotations

import json
import time
from collections import defaultdict
from datetime import datetime, timezone

from probe_hopper_inventory import decode_eis_token
from probe_next_token import WETH, parse_ts
from probe_trace_next import token_creator
from probe_trace_unlabeled import OUT, addr_of, http_bs, lab, log, wei

LEADERS = {
    "c75f9": "0xc75f9de181e6cb4bd89aa657f28141364309d013",
    "f4d15": "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d",
    "2b9d16": "0x2b9d165a8b126690ef59390bee41ee44d8043b7e",
    "b8d104": "0xb8d1043ae923a0a440b22b062bd0599380810dc3",
    "8569": "0x8569b6806ac5e569a2cbeba2ef20c99915747279",
    "f86e4fd4": "0xf86e4fd40d1ac96d1e7c9244f6ce0821da30702c",
    "f1d247": "0xf1d2479f96da5c77c3aae78a0d05f6e668e64e4b",
}

KNOWN_DEP = {
    "0xfc317aeefbe923cc48f687217b8d16fd0988b995": "fc317",
    "0xad5330c020a8688a3ac7f84c8e93b08f25affd84": "AD5330",
    "0x6017da2d3a521df6e16664058d7d73581b28a1c1": "6017da",
    "0xd9c3ddd1b4f6b8ac252f280786bdbc3bca4a2778": "D9c3dD",
    "0xb5874b2b8eca702450c1eb878a5dc79d7f181a77": "b587",
    "0x610e95751a3aa0d10d1439662360a93248e206c7": "610e",
    "0xa230986051d42d7db1a83a163692e82a9b16245e": "a230",
    "0xc62c16c8f4cbbfa321996f17182637feeaf29c7e": "c62c16c8",
    "0xe3c1fb149f6061605f82a2509cf1d6141af32c3b": "e3c1fb",
    "0xb064e1daf2ef6211be1f9cd9f185273b66cc5dfe": "b064e1",
    "0x4c1e2f78470491d5aa0ffdb4d52f405fd1221ccf": "4c1e",
    "0x061e69a6187f738846509a1b86731acea59e7fa5": "061e69",
    "0x3a5796375171ab915a7a7799a95c67769d26ab5b": "3a5796",
    "0xd2f0a09c8766724793ec32b0cf67f9f02ab36716": "d2f0",
    "0x60699635e6ec2b764ca67704cc4fb2c4bb3cd1d5": "60699635",
    "0x426177f69beecd9da403919ab9ea5902dea7a0ee": "426177f6",
    "0xc5a195fc2b73f9b1919f45c03e20d2e3c1f95db2": "c5a195fc",
    "0x0957638e146f4094c4c68fb4d6439ef04fb40914": "0957638e",
    "0xee709c8032e25a549116fd6eeb9316ea76b7b141": "ee709c",
    "0x4ff6ba2f584f96b910074638559f44c3c8ae2a42": "4ff6ba2f",
}


def dep_lab(a: str) -> str:
    a = (a or "").lower()
    return KNOWN_DEP.get(a) or lab(a)


def last_eis(addr: str, n=5):
    params = {"filter": "from"}
    out = []
    for _ in range(8):
        data = http_bs(f"/addresses/{addr}/transactions", params) or {}
        for it in data.get("items") or []:
            if (it.get("method") or "") != "exactInputSingle":
                continue
            eth = wei(it.get("value"))
            if eth < 3:
                continue
            raw = it.get("raw_input") or ""
            tok = decode_eis_token(raw) if raw else None
            if not tok:
                dec = it.get("decoded_input") or {}
                for p in dec.get("parameters") or []:
                    if p.get("name") == "params" and isinstance(p.get("value"), (list, dict)):
                        v = p["value"]
                        if isinstance(v, list) and len(v) >= 2:
                            tin, tout = (v[0] or "").lower(), (v[1] or "").lower()
                            tok = tout if tin == WETH else tin
                        elif isinstance(v, dict):
                            tin = (v.get("tokenIn") or "").lower()
                            tout = (v.get("tokenOut") or "").lower()
                            tok = tout if tin == WETH else tin
            out.append(
                {
                    "ts": it.get("timestamp"),
                    "eth": round(eth, 4),
                    "token": tok,
                    "hash": it.get("hash"),
                }
            )
            if len(out) >= n:
                return out
        nxt = data.get("next_page_params")
        if not nxt:
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)
    return out


def main():
    by_leader = {}
    token_owners = defaultdict(list)  # token -> [leader]
    dep_owners = defaultdict(list)  # deployer -> [(leader, token, ts)]

    for name, addr in LEADERS.items():
        log(f"\n=== {name} ===")
        rows = last_eis(addr, 5)
        enriched = []
        prev = None
        for r in rows:
            tok = r.get("token")
            meta = token_creator(tok) if tok else {}
            factory = (meta.get("creator") or "").lower()
            launch_tx = meta.get("creation_tx")
            launch_ts = None
            creator = ""
            if launch_tx:
                try:
                    tx = http_bs(f"/transactions/{launch_tx}") or {}
                    launch_ts = tx.get("timestamp")
                    creator = addr_of(tx.get("from"))
                except Exception:
                    pass
            if not creator:
                creator = factory
            pts = parse_ts(r["ts"])
            lts = parse_ts(launch_ts) if launch_ts else None
            age_h = None
            if pts and lts:
                age_h = round((pts - lts).total_seconds() / 3600, 2)
            gap_m = None
            if prev and pts:
                gap_m = round((prev - pts).total_seconds() / 60, 1)
            # rows are newest-first; gap to the newer print
            rec = {
                **r,
                "symbol": meta.get("symbol"),
                "deployer": creator or None,
                "dep_lab": dep_lab(creator) if creator else None,
                "launch_ts": launch_ts,
                "age_h": age_h,
                "age_d": round(age_h / 24, 2) if age_h is not None else None,
                "gap_min_to_newer": gap_m,
            }
            enriched.append(rec)
            prev = pts
            if tok:
                token_owners[tok].append(name)
            if creator:
                dep_owners[creator].append((name, rec.get("symbol"), r["ts"]))
            log(
                f"  {r['ts']} {r['eth']:.2f} {meta.get('symbol') or '?':8} "
                f"dep={dep_lab(creator) if creator else '?'} age_d={rec['age_d']} "
                f"gap={gap_m}"
            )
            time.sleep(0.08)
        by_leader[name] = enriched

    shared_tok = {t: ls for t, ls in token_owners.items() if len(set(ls)) > 1}
    shared_dep = {
        d: v
        for d, v in dep_owners.items()
        if len({x[0] for x in v}) > 1
    }
    log(f"\nshared tokens across leaders: {len(shared_tok)}")
    for t, ls in list(shared_tok.items())[:12]:
        log(f"  {t[:12]} {ls}")
    log(f"shared deployers across leaders: {len(shared_dep)}")
    for d, v in list(shared_dep.items())[:16]:
        log(f"  {dep_lab(d)} {v}")

    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "leaders": by_leader,
        "shared_tokens": {t: ls for t, ls in shared_tok.items()},
        "shared_deployers": {dep_lab(d): v for d, v in shared_dep.items()},
    }
    path = OUT / "last5.json"
    path.write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
