#!/usr/bin/env python3
"""Continue bceee14c trace without Alchemy internals."""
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
OUT.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-bceee-trace/1.0"
TARGET = "0xbceee14c42812f2b9d95fd3d42bc9bbfa5837427"
PONS = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
BANK = "0x4cd00e387622c35bddb9b4c962c136462338bc31"

LABELS = {
    "0x8afa869e6fc12a9b93d672cf0b06c87415cac421": "8afa",
    "0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6": "7e35",
    "0x5432c5b33248a2e35b805c2d920d93ed63e68124": "5432",
    "0x24f81fed941938f320cdd3aaf5e9301f1665654b": "24f81",
    "0x0eaced04ec017ea0d9985b6bcd16657b5b2dac78": "0eaced",
    "0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff": "777a",
    "0xa230986051d42d7db1a83a163692e82a9b16245e": "a230",
    "0xfc317aeefbe923cc48f687217b8d16fd0988b995": "fc317",
    "0x2b9d165a8b126690ef59390bee41ee44d8043b7e": "2b9d16",
    "0xc75f9de181e6cb4bd89aa657f28141364309d013": "C75F9",
    "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d": "f4d15",
    "0xb8d1043ae923a0a440b22b062bd0599380810dc3": "b8d104",
    "0x8569b6806ac5e569a2cbeba2ef20c99915747279": "8569",
    "0xf47a150692e4d4223ff7d85150e17cf5cf105be8": "f47a1506",
    "0xc62c16c8f4cbbfa321996f17182637feeaf29c7e": "c62c16c8",
    "0x453ed01b1b2f1bab741b00d692fe9aea41335aad": "453ed01b",
    "0xf1d2479f96da5c77c3aae78a0d05f6e668e64e4b": "f1d247",
    "0x476b594d4e88a5e7c096809c9f389795523be251": "476b",
    "0x4cd00e387622c35bddb9b4c962c136462338bc31": "4cd00e38",
    TARGET: "bceee14c",
    PONS: "pons",
    CAF: "caf681",
    WETH: "WETH",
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


def lab(a: str) -> str:
    a = (a or "").lower()
    return LABELS.get(a, a[:10])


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
    for _ in range(max_pages):
        data = http_bs(path, cur) or {}
        batch = data.get("items") or []
        items.extend(batch)
        nxt = data.get("next_page_params")
        if not batch or not nxt:
            return items, True
        cur = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)
    return items, False


def summarize_addr(addr, max_to=12, max_from=8):
    info = http_bs(f"/addresses/{addr}") or {}
    to_txs, _ = pages(f"/addresses/{addr}/transactions", {"filter": "to"}, max_pages=max_to)
    from_txs, _ = pages(f"/addresses/{addr}/transactions", {"filter": "from"}, max_pages=max_from)
    methods = Counter()
    fat_in = []
    fat_out = []
    for it in to_txs:
        if str(it.get("status") or "ok").lower() in ("error", "failed", "0"):
            continue
        val = wei(it.get("value"))
        frm = addr_of(it.get("from"))
        methods[it.get("method") or "transfer"] += 0  # don't mix
        if val >= 0.5:
            fat_in.append(
                {
                    "ts": it.get("timestamp"),
                    "eth": round(val, 4),
                    "from": frm,
                    "from_lab": lab(frm),
                    "method": it.get("method"),
                    "hash": it.get("hash"),
                }
            )
    for it in from_txs:
        if str(it.get("status") or "ok").lower() in ("error", "failed", "0"):
            continue
        methods[it.get("method") or "transfer"] += 1
        val = wei(it.get("value"))
        to = addr_of(it.get("to"))
        if val >= 0.5:
            fat_out.append(
                {
                    "ts": it.get("timestamp"),
                    "eth": round(val, 4),
                    "to": to,
                    "to_lab": lab(to) if to else "CREATE",
                    "method": it.get("method"),
                    "hash": it.get("hash"),
                }
            )
    fat_in.sort(key=lambda r: r.get("ts") or "")
    fat_out.sort(key=lambda r: r.get("ts") or "")
    return {
        "address": addr,
        "lab": lab(addr),
        "bal": wei(info.get("coin_balance")),
        "contract": info.get("is_contract"),
        "name": (info.get("name") or info.get("ens_domain_name")),
        "impl": ((info.get("implementations") or [{}])[0].get("address") if info.get("implementations") else None),
        "methods": methods.most_common(12),
        "fat_in": fat_in[:20],
        "fat_out": fat_out[:20],
        "n_to": len(to_txs),
        "n_from": len(from_txs),
    }


def main():
    addr = TARGET.lower()
    log("=== inbound all (filter=to) ===")
    ins, exh = pages(f"/addresses/{addr}/transactions", {"filter": "to"}, max_pages=20)
    log(f"in txs={len(ins)} exh={exh}")
    ins_ok = []
    for it in ins:
        if str(it.get("status") or "ok").lower() in ("error", "failed", "0"):
            continue
        frm = addr_of(it.get("from"))
        val = wei(it.get("value"))
        ins_ok.append(
            {
                "ts": it.get("timestamp"),
                "eth": round(val, 6),
                "from": frm,
                "from_lab": lab(frm),
                "method": it.get("method") or "transfer",
                "hash": it.get("hash"),
            }
        )
    ins_ok.sort(key=lambda r: r.get("ts") or "")
    log("earliest inbound (any value):")
    for r in ins_ok[:15]:
        log(f"  {r['ts']}  {r['eth']:8.4f}  {r['from_lab']:12} {r['from']}  {r['method']}")
    log("inbound ≥0.2:")
    for r in [x for x in ins_ok if x["eth"] >= 0.2]:
        log(f"  {r['ts']}  {r['eth']:8.4f}  {r['from_lab']:12} {r['from']}  {r['method']}")

    log("\n=== internals ===")
    ints, i_exh = pages(f"/addresses/{addr}/internal-transactions", {}, max_pages=15)
    log(f"internals={len(ints)} exh={i_exh}")
    int_in = []
    for it in ints:
        to = addr_of(it.get("to"))
        frm = addr_of(it.get("from"))
        val = wei(it.get("value"))
        if to != addr or val < 0.05:
            continue
        int_in.append(
            {
                "ts": it.get("timestamp"),
                "eth": round(val, 6),
                "from": frm,
                "from_lab": lab(frm),
                "type": it.get("type"),
                "hash": (it.get("transaction_hash") or it.get("hash")),
            }
        )
    int_in.sort(key=lambda r: r.get("ts") or "")
    for r in int_in[:25]:
        log(f"  {r['ts']}  {r['eth']:8.4f}  from {r['from_lab']} {r['from']}  {r['type']}")

    log("\n=== token transfers (WETH / mint) ===")
    xfers, x_exh = pages(f"/addresses/{addr}/token-transfers", {}, max_pages=20)
    log(f"xfers={len(xfers)} exh={x_exh}")
    weth_in = []
    tokens = {}
    for x in xfers:
        tok = x.get("token") or {}
        ta = (tok.get("address") or tok.get("address_hash") or "").lower()
        frm = addr_of(x.get("from"))
        to = addr_of(x.get("to"))
        raw = x.get("total") or {}
        dec = int(tok.get("decimals") or 18)
        try:
            amt = int(str(raw.get("value") or 0)) / (10**dec)
        except Exception:
            amt = 0
        rec = {
            "ts": x.get("timestamp"),
            "token": ta,
            "symbol": tok.get("symbol"),
            "from": frm,
            "to": to,
            "amt": amt,
            "method": x.get("method"),
        }
        if ta == WETH and to == addr and amt >= 0.05:
            weth_in.append(rec)
        if ta not in tokens:
            tokens[ta] = {
                "symbol": tok.get("symbol"),
                "name": tok.get("name"),
                "first": x.get("timestamp"),
                "n": 0,
            }
        tokens[ta]["n"] += 1
    weth_in.sort(key=lambda r: r.get("ts") or "")
    log("WETH in ≥0.05:")
    for r in weth_in[:20]:
        log(f"  {r['ts']}  {r['amt']:8.4f}  from {lab(r['from'])} {r['from']}  {r['method']}")
    log("unique tokens:")
    for ta, t in sorted(tokens.items(), key=lambda kv: kv[1]["first"] or "")[:30]:
        log(f"  {t['first']}  n={t['n']:3}  {t['symbol']:12} {ta}")

    log("\n=== 4cd00e38 bank ===")
    bank = summarize_addr(BANK, max_to=8, max_from=10)
    log(f"  bal={bank['bal']:.3f} contract={bank['contract']} name={bank['name']}")
    log(f"  methods={bank['methods']}")
    log("  fat in:")
    for r in bank["fat_in"][:12]:
        log(f"    {r['ts']}  {r['eth']:8.3f}  from {r['from_lab']} {r['from']}")
    log("  fat out:")
    for r in bank["fat_out"][:12]:
        log(f"    {r['ts']}  {r['eth']:8.3f}  to {r['to_lab']} {r['to']}  {r['method']}")

    # hop earliest funders
    funders = []
    for r in ins_ok:
        if r["eth"] >= 0.05 and r["from"] not in {addr, CAF, PONS, WETH}:
            funders.append(r["from"])
    for r in int_in:
        if r["from"] not in {addr, CAF, PONS, WETH}:
            funders.append(r["from"])
    funders = list(dict.fromkeys(funders))
    hops = {}
    for cp in funders[:8]:
        log(f"\n=== hop {lab(cp)} {cp} ===")
        hops[cp] = summarize_addr(cp, max_to=10, max_from=6)
        h = hops[cp]
        log(f"  bal={h['bal']:.3f} contract={h['contract']} methods={h['methods'][:6]}")
        for r in h["fat_in"][:8]:
            log(f"    IN  {r['ts']}  {r['eth']:8.3f}  {r['from_lab']} {r['from']}")
        for r in h["fat_out"][:8]:
            log(f"    OUT {r['ts']}  {r['eth']:8.3f}  {r['to_lab']} {r['to']}")

    # Pons launch receipts → token addresses
    pons_hashes = [
        "0xfc30be4f8261c2c49263af846c114a8f44079ddd2e32002a031e3f535e867a87",
        "0x11535bbef626247bfa842be0b05aad71a46eb9f9d4f4eb88e8860b901412c090",
        "0xd715aef5f574201e45b5607e8434f901ab37ccbc8c0758c223a5e97e71394720",
    ]
    launches = []
    for hsh in pons_hashes:
        tx = http_bs(f"/transactions/{hsh}") or {}
        logs_ = tx.get("decoded_input") or {}
        token_logs = []
        for lg in tx.get("decoded_logs") or tx.get("logs") or []:
            token_logs.append(
                {
                    "addr": addr_of(lg.get("address")),
                    "name": lg.get("decoded") and (lg.get("decoded") or {}).get("method_call"),
                    "topics0": (lg.get("topics") or [None])[0],
                }
            )
        launches.append(
            {
                "hash": hsh,
                "ts": tx.get("timestamp"),
                "method": tx.get("method"),
                "to": addr_of(tx.get("to")),
                "decoded": logs_,
                "log_addrs": token_logs[:8],
            }
        )
        log(f"\nlaunch {hsh[:10]} {tx.get('timestamp')} method={tx.get('method')}")
        for lg in token_logs[:6]:
            log(f"  log {lg['addr']} {lg['name']}")

    # who printed these tokens? scan print_deployers + census if present
    pd_path = HERE / "out" / "leader-pick" / "print_deployers.json"
    print_hits = []
    if pd_path.exists():
        data = json.loads(pd_path.read_text())
        blob = data if isinstance(data, list) else []
        launch_tokens = set()
        for L in launches:
            for lg in L["log_addrs"]:
                launch_tokens.add(lg["addr"])
        for row in blob:
            tok = (row.get("token") or "").lower()
            dep = (row.get("deployer") or "").lower()
            if dep == addr or tok in launch_tokens:
                print_hits.append(row)
        log(f"\nprint_deployers related={len(print_hits)}")
        for r in print_hits[:20]:
            log(f"  {r.get('ts') or r.get('time')} leader={r.get('leader') or r.get('lab')} token={r.get('token')} dep={r.get('deployer')}")

    # 0x4d819a2a / 0x06ec16f8 counterparties
    from_txs, _ = pages(f"/addresses/{addr}/transactions", {"filter": "from"}, max_pages=20)
    sel_to = Counter()
    sel_rows = []
    for it in from_txs:
        m = it.get("method") or ""
        if m in {"0x4d819a2a", "0x06ec16f8", "0x686399cb", "0x1e249585", "collectFees", "withdraw"}:
            to = addr_of(it.get("to"))
            sel_to[(m, to)] += 1
            if len(sel_rows) < 40:
                sel_rows.append(
                    {
                        "ts": it.get("timestamp"),
                        "method": m,
                        "to": to,
                        "to_lab": lab(to),
                        "eth": round(wei(it.get("value")), 6),
                        "hash": it.get("hash"),
                    }
                )
    log("\n=== selector dests ===")
    for (m, to), n in sel_to.most_common(20):
        log(f"  {n:3}  {m:14} -> {lab(to)} {to}")
    log("recent selector txs:")
    sel_rows_sorted = sorted(sel_rows, key=lambda r: r.get("ts") or "", reverse=True)
    for r in sel_rows_sorted[:15]:
        log(f"  {r['ts']}  {r['method']:14} {r['eth']:6.3f} -> {r['to_lab']} {r['hash'][:12]}")

    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "inbound": ins_ok,
        "internals_in": int_in,
        "weth_in": weth_in,
        "tokens": tokens,
        "bank": bank,
        "hops": hops,
        "launches": launches,
        "print_hits": print_hits,
        "selector_dests": [{"method": m, "to": to, "n": n} for (m, to), n in sel_to.most_common()],
        "selector_rows": sel_rows_sorted[:30],
    }
    path = OUT / "trace2.json"
    path.write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
