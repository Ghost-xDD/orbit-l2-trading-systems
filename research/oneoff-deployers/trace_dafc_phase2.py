#!/usr/bin/env python3
"""Phase 2: abb2/c915/b948/creator/relays/Base — no full Pons rescan."""
from __future__ import annotations

import json
import time
import urllib.request
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

from trace_dafc import (
    ARKHAM,
    B948,
    BASE_BS,
    BASE_RPC,
    C915,
    CREATOR,
    DAFC,
    ENV,
    INSTANT_LAUNCHED,
    INSTANT_LAUNCHER,
    PONS_FACTORY,
    PONS_LAUNCHED,
    RH_BS,
    RH_RPC,
    SEL_COLLECT_NATIVE,
    SEL_NATIVE_DIST,
    X79,
    a,
    arkham_intel,
    bs_pages,
    decode_call,
    http_json,
    log,
    pad_addr,
    parse_ts,
    rpc,
    rpc_batch,
    sel_of,
    topic_addr,
    wei_eth,
)

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
ABB2 = "0xabb2acd3be814a80e502575d6c1dc5f789e9cd10"

# From phase 1 stdout (killed after overlap counts).
PHASE1 = {
    "dafc_txs": 4578,
    "native_dist": 2508,
    "collect_native": 2069,
    "unique_recipients": 1799,
    "unique_callers": 781,
    "unique_sweepers": 1707,
    "unique_sinks": 175,
    "pons_launches_window": 85848,
    "pons_deployers_window": 26990,
    "deployers_received_drip": 126,
    "deployers_swept": 208,
    "deployers_called_dist": 127,
    "instant_overlap": 0,
    "oneoff_884f_overlap": 0,
}


def launches_by(addr: str, factory: str, topic0: str) -> list[dict]:
    latest = int(rpc(RH_RPC, "eth_blockNumber", []), 16)
    logs = rpc(
        RH_RPC,
        "eth_getLogs",
        [{
            "address": factory,
            "fromBlock": "0x0",
            "toBlock": hex(latest),
            "topics": [topic0, None, pad_addr(addr)],
        }],
    )
    out = []
    for lg in logs or []:
        topics = lg.get("topics") or []
        out.append({
            "tx": (lg.get("transactionHash") or "").lower(),
            "block": int(lg.get("blockNumber"), 16),
            "token": topic_addr(topics[1]) if len(topics) > 1 else None,
        })
    return out


def light_profile(addr: str, tx_pages: int = 8, tok_pages: int = 0) -> dict:
    info = http_json(f"{RH_BS}/addresses/{addr}") or {}
    ctr = http_json(f"{RH_BS}/addresses/{addr}/counters") or {}
    txs = []
    for it in bs_pages(RH_BS, f"/addresses/{addr}/transactions", max_pages=tx_pages):
        txs.append(it)
    txs_sorted = sorted(txs, key=lambda t: t.get("timestamp") or "")
    first = txs_sorted[0] if txs_sorted else None
    last = txs_sorted[-1] if txs_sorted else None
    methods = Counter(t.get("method") or "?" for t in txs)
    native_in, native_out = [], []
    to_dafc = []
    from_named = []
    for t in txs:
        val = wei_eth(t.get("value"))
        frm, to = a(t.get("from")), a(t.get("to"))
        row = {"ts": t.get("timestamp"), "eth": val, "from": frm, "to": to,
               "method": t.get("method"), "hash": t.get("hash")}
        if to == DAFC:
            to_dafc.append(row)
        if frm != addr.lower() and to == addr.lower() and val > 0:
            native_in.append(row)
        if frm == addr.lower() and to != addr.lower() and val > 0:
            native_out.append(row)
    # internals: 4 pages only, filter dafc
    dafc_internal_in, dafc_internal_out = [], []
    n_int = 0
    for it in bs_pages(RH_BS, f"/addresses/{addr}/internal-transactions", max_pages=4):
        n_int += 1
        eth = wei_eth(it.get("value"))
        if eth <= 0:
            continue
        frm, to = a(it.get("from")), a(it.get("to"))
        row = {"ts": it.get("timestamp"), "eth": eth, "from": frm, "to": to}
        if frm == DAFC and to == addr.lower():
            dafc_internal_in.append(row)
        if to == DAFC and frm == addr.lower():
            dafc_internal_out.append(row)
    tokens = []
    if tok_pages:
        seen = Counter()
        first_tok = {}
        for it in bs_pages(RH_BS, f"/addresses/{addr}/token-transfers", max_pages=tok_pages):
            tok = it.get("token") or {}
            taddr = (tok.get("address_hash") or tok.get("address") or "").lower()
            if not taddr:
                continue
            seen[taddr] += 1
            first_tok.setdefault(taddr, {
                "symbol": tok.get("symbol"), "name": tok.get("name"),
                "first": it.get("timestamp"),
            })
        tokens = [{"token": k, "n": n, **first_tok[k]} for k, n in seen.most_common(25)]
    return {
        "addr": addr.lower(),
        "is_contract": info.get("is_contract"),
        "eth": wei_eth(info.get("coin_balance")),
        "counters": ctr,
        "n_txs_fetched": len(txs),
        "first_tx": {
            "ts": first.get("timestamp") if first else None,
            "from": a(first.get("from")) if first else None,
            "to": a(first.get("to")) if first else None,
            "method": first.get("method") if first else None,
            "eth": wei_eth(first.get("value")) if first else 0,
            "hash": first.get("hash") if first else None,
        } if first else None,
        "last_tx": {
            "ts": last.get("timestamp") if last else None,
            "method": last.get("method") if last else None,
        } if last else None,
        "methods": methods.most_common(12),
        "native_in_top": sorted(native_in, key=lambda r: -r["eth"])[:10],
        "native_out_top": sorted(native_out, key=lambda r: -r["eth"])[:10],
        "to_dafc": to_dafc[:8],
        "dafc_internal_in": dafc_internal_in[:15],
        "dafc_internal_out": dafc_internal_out[:8],
        "n_int_scanned": n_int,
        "tokens": tokens,
    }


def decode_hashes(hashes: list[str]) -> list[dict]:
    out = []
    for i in range(0, len(hashes), 80):
        chunk = hashes[i:i+80]
        results = rpc_batch(RH_RPC, [("eth_getTransactionByHash", [h]) for h in chunk])
        for h, tx in zip(chunk, results):
            if not tx:
                continue
            d = decode_call(tx.get("input") or "0x")
            d["hash"] = h
            d["from"] = (tx.get("from") or "").lower()
            d["value_eth"] = wei_eth(tx.get("value"))
            d["block"] = int(tx["blockNumber"], 16) if tx.get("blockNumber") else None
            out.append(d)
        time.sleep(0.04)
    return out


def main() -> None:
    log("== targeted launches ==")
    watch = {
        "c915": C915,
        "abb2": ABB2,
        "b948": B948,
        "creator": CREATOR,
        "59ca": "0x59ca7f3a66f8263dc2eb9d63476a93e7ffad3496",
        "fe7a": "0xfe7a46a786048235ae62e189cc5cd955bcb654f7",
        "f6b5": "0xf6b5233612e5436ec4a778474995252b2b8dba3c",
        "f3e8": "0xf3e8518a76d98526cff311a7213271989b687165",
        "4860": "0x486057e346c4a7d8de4c680152eb0f7a09476758",
        "a1db": "0xa1db611d8050a58cd3cb047b0f925c4822ad9e20",
    }
    launch_map = {}
    for name, addr in watch.items():
        pons = launches_by(addr, PONS_FACTORY, PONS_LAUNCHED)
        inst = []
        try:
            inst = launches_by(addr, INSTANT_LAUNCHER, INSTANT_LAUNCHED)
        except Exception as e:
            log(f"  instant logs {name}: {e}")
        launch_map[name] = {"pons": len(pons), "instant": len(inst), "pons_tokens": pons[:6]}
        log(f"  {name} {addr[:12]} pons={len(pons)} instant={len(inst)}")

    log("\n== light profiles ==")
    profiles = {}
    for name, addr in [
        ("c915", C915),
        ("abb2", ABB2),
        ("b948", B948),
        ("creator", CREATOR),
        ("59ca", watch["59ca"]),
        ("fe7a", watch["fe7a"]),
        ("f6b5", watch["f6b5"]),
        ("a1db", watch["a1db"]),
    ]:
        pages = 12 if name in ("abb2", "b948", "59ca") else 6
        tok = 8 if name == "b948" else 0
        log(f"  profile {name}…")
        profiles[name] = light_profile(addr, tx_pages=pages, tok_pages=tok)
        p = profiles[name]
        log(f"    txs={p['n_txs_fetched']} first_from={(p.get('first_tx') or {}).get('from')} "
            f"eth={(p.get('first_tx') or {}).get('eth')} methods={p['methods'][:5]} "
            f"dafc_in={len(p['dafc_internal_in'])} to_dafc={len(p['to_dafc'])}")

    log("\n== c915 collectNative dest + abb2 outs around launch ==")
    c915_txs = list(bs_pages(RH_BS, f"/addresses/{C915}/transactions", max_pages=3))
    collect_hash = None
    for t in c915_txs:
        if t.get("method") == "collectNative" or a(t.get("to")) == DAFC:
            collect_hash = t.get("hash")
            break
    c915_collect = None
    if collect_hash:
        tx = rpc(RH_RPC, "eth_getTransactionByHash", [collect_hash])
        c915_collect = decode_call(tx.get("input") or "0x")
        c915_collect["value_eth"] = wei_eth(tx.get("value"))
        c915_collect["from"] = (tx.get("from") or "").lower()
        log(f"  c915 collectNative to={c915_collect.get('to')} value={c915_collect['value_eth']:.4f}")

    # abb2 native outs: who did it fund besides c915?
    abb2_fundees = [o for o in profiles["abb2"]["native_out_top"]]
    log(f"  abb2 top native outs: {[(o['to'][:12], round(o['eth'],4), o['method'], o['ts']) for o in abb2_fundees[:8]]}")

    log("\n== was c915 / abb2 / b948 in a nativeDist batch? (scan dafc txs involving them) ==")
    # Page dafc txs is too heavy. Instead use internals already fetched + getLogs Distribute
    # Pull last 15 nativeDist from b948 (it called dist) and decode
    b948_dist_hashes = []
    for t in bs_pages(RH_BS, f"/addresses/{B948}/transactions", max_pages=15):
        if t.get("method") in ("0xb1902e28", "nativeDistribute") or a(t.get("to")) == DAFC:
            if (t.get("method") or "").endswith("b1902e28") or t.get("method") == "0xb1902e28":
                b948_dist_hashes.append(t.get("hash"))
    b948_dist_hashes = b948_dist_hashes[:8]
    b948_dists = decode_hashes(b948_dist_hashes) if b948_dist_hashes else []
    for d in b948_dists:
        rec = d.get("recipients") or []
        log(f"  b948 dist {d.get('value_eth'):.3f} n={len(rec)} sample={[r['to'][:10] for r in rec[:4]]}")

    log("\n== 59ca (top caller, 38 pons) funding + sweep ==")
    p59 = profiles["59ca"]
    log(f"  first {p59.get('first_tx')} to_dafc={len(p59['to_dafc'])} dafc_in={p59['dafc_internal_in'][:3]}")

    log("\n== Base 79fc ==")
    base_info = http_json(f"{BASE_BS}/addresses/{X79}") or {}
    base_ctr = http_json(f"{BASE_BS}/addresses/{X79}/counters") or {}
    base_txs = []
    for it in bs_pages(BASE_BS, f"/addresses/{X79}/transactions", max_pages=8):
        base_txs.append({
            "ts": it.get("timestamp"), "from": a(it.get("from")),
            "method": it.get("method"), "eth": wei_eth(it.get("value")),
            "hash": it.get("hash"),
        })
    base_callers = Counter(t["from"] for t in base_txs)
    base_decoded = []
    dist_h = [t["hash"] for t in base_txs if (t.get("method") or "").endswith("b1902e28")][:6]
    for h in dist_h:
        tx = rpc(BASE_RPC, "eth_getTransactionByHash", [h])
        d = decode_call(tx.get("input") or "0x")
        d["from"] = (tx.get("from") or "").lower()
        d["value_eth"] = wei_eth(tx.get("value"))
        d["n"] = len(d.get("recipients") or [])
        base_decoded.append(d)
    log(f"  base counters={base_ctr} callers_on_pages={base_callers.most_common(8)}")
    log(f"  base dist sample {[(d['from'][:10], d['value_eth'], d['n']) for d in base_decoded]}")

    # overlap of Base callers vs RH watch set
    rh_watch = {v.lower() for v in watch.values()}
    base_overlap = [c for c in base_callers if c in rh_watch]
    log(f"  base callers also in RH watch set: {base_overlap}")

    log("\n== Arkham creator + abb2 + 59ca ==")
    arkham = {}
    for label, addr in [("creator", CREATOR), ("abb2", ABB2), ("59ca", watch["59ca"])]:
        info = arkham_intel(addr)
        if not info:
            arkham[label] = {"addr": addr, "note": "empty_or_fail"}
            continue
        ent = info.get("arkhamEntity") if isinstance(info.get("arkhamEntity"), dict) else None
        arkham[label] = {
            "addr": addr,
            "entity": (ent or {}).get("name"),
            "type": (ent or {}).get("type"),
            "label": info.get("populatedTags") or info.get("arkhamLabel"),
            "chain_keys": list(info)[:16],
        }
        log(f"  {label}: entity={arkham[label]['entity']} type={arkham[label]['type']} tags={arkham[label]['label']}")

    # daisy vs dafc for c915 clock
    c915_first = profiles["c915"].get("first_tx") or {}
    launch_ts = None
    for t in c915_txs:
        if t.get("method") == "launchToken":
            launch_ts = parse_ts(t.get("timestamp"))
            break
    fund_ts = parse_ts(c915_first.get("ts"))
    gap_s = (launch_ts - fund_ts).total_seconds() if launch_ts and fund_ts else None
    log(f"\n  c915 fund→launch gap_s={gap_s} (T-120s daisy would be ≤120)")

    dest = OUT / "dafc_phase2.json"
    dest.write_text(json.dumps({
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "phase1_counts": PHASE1,
        "launches": launch_map,
        "profiles": profiles,
        "c915_collect": c915_collect,
        "c915_fund_to_launch_s": gap_s,
        "b948_dists": [
            {"from": d["from"], "eth": d.get("value_eth"), "n": len(d.get("recipients") or []),
             "recips": [r["to"] for r in (d.get("recipients") or [])[:12]]}
            for d in b948_dists
        ],
        "base_79fc": {
            "creator": base_info.get("creator_address_hash"),
            "counters": base_ctr,
            "callers": base_callers.most_common(12),
            "dist_sample": [{"from": d["from"], "eth": d["value_eth"], "n": d["n"]} for d in base_decoded],
            "overlap_rh_watch": base_overlap,
        },
        "arkham": arkham,
    }, indent=2, default=str))
    log(f"\nwrote {dest}")


if __name__ == "__main__":
    main()
