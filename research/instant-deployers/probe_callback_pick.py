#!/usr/bin/env python3
"""Read-only: Instant callback printers — session shape, creator bag, leftover pick.

Does not arm, paste, retune, or deploy. No callTracer.
"""
from __future__ import annotations

import json
import time
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

from probe_trace_unlabeled import addr_of, http_bs, log, rpc, wei

HERE = Path(__file__).resolve().parent
OUT = HERE / "out" / "callback-pick"
OUT.mkdir(parents=True, exist_ok=True)

PONS = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
EIS = "0x04e45aaf"
C5A = "0xc5a195fc2b73f9b1919f45c03e20d2e3c1f95db2"
ONEF = "0x1f944eeb6ec3ec869959f389cecb69301e20f7ed"

BANKS = {
    "c0e40": "0xc0e40feb41bfd9dd71acb098da0c7755a3ea792a",
    "6ad": "0x6ad398c103c6faae46a33c936acb72895b802d1e",
}
SINKS = {
    "0048236e": "0x0048236efc26147a1f1f61512495f9ad6a9161db",
    "519ff29f": "0x519ff29f70d0709ed1525bc6bb74c368a46bc87a",
    "17258d70": "0x17258d70086afccc54a6c319b6448eed9dd2f633",
    "323ebaf1": "0x323ebaf19eea93701e1930fbea2f43ca379176cd",
    "14a3f4c7": "0x14a3f4c7c2168f9c5dafe6079004b860a9fd18ba",
    "25cb8cd3": "0x25cb8cd350be10b88f921b56681ac4f6fdecc172",
}
SINK_BY = {v: k for k, v in SINKS.items()}
BANK_BY = {v: k for k, v in BANKS.items()}

BATCH_SELS = {"0x72c5f7cd", "0x0edf2120", "0x61134f6a", "0x5b09dd47"}

# 14 live + 2 drained from the 2026-08-16 ~10:43Z snapshot. Prefix only until resolved.
HANDOFF_LIVE = [
    "91bbe24b",
    "59f86047",
    "22916f2b",
    "a6b201c9",
    "3a707495",
    "2ee0ca1d",
    "bb7243bd",
    "40f5ff92",
    "53603342",
    "bdddcf03",
    "cd6e45af",
    "ef976b98",
    "c72a16c6",
    "8b8f4973",
]
HANDOFF_DRAINED = ["0d3fd4a7", "28ace70d"]
KNOWN = {
    "8b8f4973": "0x8b8f497307cd8e6714426f5b11924b40f5cc927a",
    "0d3fd4a7": "0x0d3fd4a7e0c0b9c0ef9cc9b74e4d7d23dadf3a6a",
    "1f944eeb": ONEF,
}

DASH = os.environ.get("PUMP_DASH_URL", "http://127.0.0.1:8081")


def parse_ts(s):
    if not s:
        return None
    return datetime.fromisoformat(s.replace("Z", "+00:00"))


def pages(path, max_pages=30, extra=None):
    params = dict(extra or {})
    n = 0
    while n < max_pages:
        n += 1
        data = http_bs(path, params or None) or {}
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        if not nxt or not items:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)


def addrs_in(inp: str) -> list[str]:
    h = (inp or "").lower().replace("0x", "")
    if len(h) < 8:
        return []
    body = h[8:]
    out = []
    for i in range(0, len(body) - 63, 64):
        a = "0x" + body[i + 24 : i + 64]
        if a != "0x" + "0" * 40:
            out.append(a)
    return out


def decode_leftover_batch(inp: str) -> dict | None:
    h = (inp or "").lower().replace("0x", "")
    if len(h) < 8 + 64 * 4:
        return None
    sel = "0x" + h[:8]
    if sel not in BATCH_SELS:
        return None
    try:
        body = bytes.fromhex(h[8:])
    except ValueError:
        return None

    def word(i: int) -> int:
        return int.from_bytes(body[i * 32 : (i + 1) * 32], "big")

    def addr_at(i: int) -> str:
        return "0x" + body[i * 32 + 12 : i * 32 + 32].hex()

    try:
        off_dests = word(0) // 32
        off_vals = word(1) // 32
        n_dests = word(off_dests)
        n_vals = word(off_vals)
        if n_dests != n_vals or n_dests == 0 or n_dests > 32:
            return None
        hops = []
        for i in range(n_dests):
            dest = addr_at(off_dests + 1 + i)
            val = word(off_vals + 1 + i)
            hops.append({"to": dest, "wei": val, "eth": round(val / 1e18, 6)})
        return {"sel": sel, "hops": hops}
    except Exception:
        return None


def decode_eis_token(inp: str) -> str | None:
    h = (inp or "").lower().replace("0x", "")
    if len(h) < 8 + 64 * 2 or not h.startswith(EIS[2:]):
        return None
    body = h[8:]
    token_in = "0x" + body[24:64]
    token_out = "0x" + body[64 + 24 : 128]
    if token_in == WETH:
        return token_out
    if token_out == WETH:
        return token_in
    return token_out


def eis_is_buy(inp: str) -> bool | None:
    h = (inp or "").lower().replace("0x", "")
    if len(h) < 8 + 64 * 2 or not h.startswith(EIS[2:]):
        return None
    body = h[8:]
    token_in = "0x" + body[24:64]
    return token_in == WETH


def dash_senders() -> list[dict]:
    import urllib.request

    try:
        req = urllib.request.Request(
            f"{DASH}/senders",
            headers={"User-Agent": "degen-callback-pick/1.0", "Accept": "application/json"},
        )
        with urllib.request.urlopen(req, timeout=15) as resp:
            return json.loads(resp.read())
    except Exception as e:
        log(f"  dashboard /senders failed: {type(e).__name__}")
        return []


def discover_births() -> list[dict]:
    log("\n=== bank → leftover hops (decode input, no tracer) ===")
    births = []
    seen_hash = set()
    for bname, baddr in BANKS.items():
        n = 0
        for tx in pages(f"/addresses/{baddr}/transactions", 40, {"filter": "from"}):
            n += 1
            to = addr_of(tx.get("to"))
            if to not in SINK_BY:
                continue
            h = (tx.get("hash") or "").lower()
            if not h or h in seen_hash:
                continue
            raw = tx.get("raw_input") or ""
            if not raw or raw == "0x":
                raw_tx = rpc("eth_getTransactionByHash", [h]) or {}
                raw = raw_tx.get("input") or ""
                time.sleep(0.04)
            dec = decode_leftover_batch(raw)
            if not dec:
                continue
            seen_hash.add(h)
            printers = [hop for hop in dec["hops"] if hop["eth"] >= 3]
            row = {
                "ts": tx.get("timestamp"),
                "bank": bname,
                "sink": SINK_BY[to],
                "outer_eth": round(wei(tx.get("value")), 4),
                "sel": dec["sel"],
                "hash": h,
                "hops": dec["hops"],
                "printers": printers,
                "all_addrs": addrs_in(raw),
            }
            births.append(row)
            dests = ",".join(f"{p['to'][:10]}={p['eth']:.2f}" for p in printers) or "none≥3"
            log(f"  {row['ts']} {bname} {dec['sel']} → {row['sink']} outer={row['outer_eth']:.2f} {dests}")
        log(f"  {bname} from-pages={n} leftover-txs={sum(1 for r in births if r['bank']==bname)}")
    births.sort(key=lambda r: r.get("ts") or "")
    return births


def resolve_targets(births: list[dict], senders: list[dict]) -> dict[str, str]:
    found = dict(KNOWN)
    for s in senders:
        addr = (s.get("address") or "").lower()
        src = (s.get("source") or "").lower()
        if src and src != "callback":
            continue
        for pfx in HANDOFF_LIVE + HANDOFF_DRAINED:
            if addr.startswith("0x" + pfx):
                found[pfx] = addr
    for row in births:
        for hop in row["printers"]:
            dest = hop["to"]
            for pfx in HANDOFF_LIVE + HANDOFF_DRAINED:
                if dest.startswith("0x" + pfx):
                    found[pfx] = dest
    return found


def token_meta(tok: str) -> dict:
    info = http_bs(f"/tokens/{tok}") or {}
    addr = http_bs(f"/addresses/{tok}") or {}
    creator = addr_of(addr.get("creator_address_hash") or addr.get("creator"))
    cr_tx = addr.get("creation_transaction_hash")
    created = None
    if not creator and cr_tx:
        tx = http_bs(f"/transactions/{cr_tx}") or {}
        creator = addr_of(tx.get("from"))
        created = tx.get("timestamp")
    elif cr_tx:
        tx = http_bs(f"/transactions/{cr_tx}") or {}
        created = tx.get("timestamp")
    return {
        "token": tok,
        "symbol": info.get("symbol") or addr.get("name"),
        "name": info.get("name"),
        "creator": creator or None,
        "creation_tx": cr_tx,
        "created": created,
    }


def creator_pons(creator: str, cache: dict) -> dict:
    if creator in cache:
        return cache[creator]
    launches = []
    for tx in pages(f"/addresses/{creator}/transactions", 20, {"filter": "from"}):
        if addr_of(tx.get("to")) != PONS:
            continue
        launches.append(
            {
                "ts": tx.get("timestamp"),
                "hash": tx.get("hash"),
                "method": tx.get("method"),
            }
        )
    info = http_bs(f"/addresses/{creator}") or {}
    launches = list(reversed(launches))
    row = {
        "creator": creator,
        "n_pons": len(launches),
        "first": launches[0]["ts"] if launches else None,
        "last": launches[-1]["ts"] if launches else None,
        "launches": launches,
        "is_contract": bool(info.get("is_contract")),
        "tx_count": info.get("transactions_count") or info.get("tx_count"),
    }
    cache[creator] = row
    return row


def creator_tokens(creator: str) -> list[dict]:
    """Tokens whose creation tx is from this creator (via Pons)."""
    out = []
    seen = set()
    for tx in pages(f"/addresses/{creator}/transactions", 20, {"filter": "from"}):
        if addr_of(tx.get("to")) != PONS:
            continue
        h = tx.get("hash")
        rec = http_bs(f"/transactions/{h}") or {}
        created = addr_of(rec.get("created_contract"))
        if not created:
            for t in rec.get("created_contracts") or []:
                created = addr_of(t)
                if created:
                    break
        if created and created not in seen:
            seen.add(created)
            meta = http_bs(f"/tokens/{created}") or {}
            out.append(
                {
                    "token": created,
                    "symbol": meta.get("symbol"),
                    "name": meta.get("name"),
                    "ts": tx.get("timestamp"),
                    "hash": h,
                }
            )
        time.sleep(0.08)
    return out


def census_printer(pfx: str, addr: str, births: list[dict], creator_cache: dict) -> dict:
    log(f"\n=== {pfx} {addr[:12]} ===")
    info = http_bs(f"/addresses/{addr}") or {}
    txs = list(pages(f"/addresses/{addr}/transactions", 25))
    internals = []
    try:
        for it in pages(f"/addresses/{addr}/internal-transactions", 15):
            val = wei(it.get("value"))
            if val < 0.5:
                continue
            internals.append(
                {
                    "ts": it.get("timestamp"),
                    "eth": round(val, 4),
                    "from": addr_of(it.get("from")),
                    "to": addr_of(it.get("to")),
                    "type": it.get("type"),
                    "hash": it.get("transaction_hash") or it.get("hash"),
                }
            )
    except Exception as e:
        log(f"  internals: {e}")

    eis = []
    approves = []
    native_out = []
    methods = Counter()
    for tx in txs:
        frm = addr_of(tx.get("from"))
        to = addr_of(tx.get("to"))
        val = wei(tx.get("value"))
        raw = tx.get("raw_input") or ""
        sel = (raw or "0x")[:10].lower()
        m = ((tx.get("method") or "") or "").split("(")[0] or "transfer"
        if frm == addr:
            methods[m] += 1
        if frm == addr and sel == EIS:
            tok = decode_eis_token(raw)
            buy = eis_is_buy(raw)
            if not tok:
                dec = tx.get("decoded_input") or {}
                for p in dec.get("parameters") or []:
                    if p.get("name") == "params" and isinstance(p.get("value"), dict):
                        tin = (p["value"].get("tokenIn") or "").lower()
                        tout = (p["value"].get("tokenOut") or "").lower()
                        tok = tout if tin == WETH else tin
                        buy = tin == WETH
            eis.append(
                {
                    "ts": tx.get("timestamp"),
                    "eth": round(val, 4),
                    "hash": tx.get("hash"),
                    "token": tok,
                    "buy": buy,
                    "to": to,
                }
            )
        if frm == addr and m.lower() == "approve":
            approves.append(
                {
                    "ts": tx.get("timestamp"),
                    "to": to,
                    "hash": tx.get("hash"),
                }
            )
        if frm == addr and val >= 0.8:
            native_out.append(
                {
                    "ts": tx.get("timestamp"),
                    "eth": round(val, 4),
                    "to": to,
                    "to_lab": SINK_BY.get(to) or BANK_BY.get(to) or to[:12],
                    "method": m,
                    "hash": tx.get("hash"),
                }
            )

    eis.sort(key=lambda r: r.get("ts") or "")
    buys = [e for e in eis if e.get("buy") is not False]
    sells = [e for e in eis if e.get("buy") is False]
    tokens = []
    seen_tok = []
    for e in buys:
        t = e.get("token")
        if t and t not in seen_tok:
            seen_tok.append(t)
    token_legs = Counter(e["token"] for e in buys if e.get("token"))
    adds = {t: n - 1 for t, n in token_legs.items() if n > 1}

    tok_rows = []
    for t in seen_tok:
        meta = token_meta(t)
        time.sleep(0.1)
        cr = meta.get("creator")
        bag = creator_pons(cr, creator_cache) if cr else None
        created = meta.get("created")
        first_print = next((e["ts"] for e in buys if e.get("token") == t), None)
        age_d = None
        if created and first_print:
            try:
                age_d = round((parse_ts(first_print) - parse_ts(created)).total_seconds() / 86400, 2)
            except Exception:
                age_d = None
        if not created and cr and bag and bag.get("launches"):
            # approximate from first pons if token created ts missing
            created = bag["first"]
        row = {
            **meta,
            "n_legs": token_legs[t],
            "first_print": first_print,
            "age_days": age_d,
            "creator_n_pons": bag["n_pons"] if bag else None,
            "creator_first": bag["first"] if bag else None,
            "creator_last": bag["last"] if bag else None,
        }
        tok_rows.append(row)
        log(
            f"  token {meta.get('symbol')} legs={token_legs[t]} "
            f"creator={(cr or '')[:10]} pons={row['creator_n_pons']} age={age_d}d"
        )

    my_births = [b for b in births if any(h["to"] == addr for h in b["printers"])]
    first_birth = my_births[0] if my_births else None
    first_tok = seen_tok[0] if seen_tok else None
    calldata_hits = []
    for b in my_births:
        hit = first_tok in (b.get("all_addrs") or []) if first_tok else False
        hop = next((h for h in b["hops"] if h["to"] == addr), None)
        calldata_hits.append(
            {
                "hash": b["hash"],
                "ts": b["ts"],
                "sel": b["sel"],
                "sink": b["sink"],
                "printer_eth": hop["eth"] if hop else None,
                "n_addrs": len(b.get("all_addrs") or []),
                "first_token_in_calldata": hit,
                "token_shaped": [a for a in (b.get("all_addrs") or []) if a == first_tok] if first_tok else [],
            }
        )

    drains = [o for o in native_out if o["to"] in SINK_BY and o["eth"] >= 8]
    first_buy = buys[0]["ts"] if buys else None
    first_sell = (sells[0]["ts"] if sells else None) or (approves[0]["ts"] if approves else None)
    hold_s = None
    if first_buy and first_sell:
        try:
            hold_s = round((parse_ts(first_sell) - parse_ts(first_buy)).total_seconds(), 1)
        except Exception:
            hold_s = None

    log(
        f"  eis={len(eis)} buys={len(buys)} names={len(seen_tok)} adds={dict(adds)} "
        f"sells={len(sells)} approve={len(approves)} drain={[(d['eth'], d['to_lab']) for d in drains]}"
    )
    if calldata_hits:
        log(f"  fund token-in-calldata={[c['first_token_in_calldata'] for c in calldata_hits]}")

    return {
        "pfx": pfx,
        "addr": addr,
        "balance": round(wei(info.get("coin_balance")), 4),
        "tx_count": info.get("transactions_count") or info.get("tx_count"),
        "n_from_seen": sum(1 for t in txs if addr_of(t.get("from")) == addr),
        "methods": dict(methods.most_common(16)),
        "eis": eis,
        "buys": buys,
        "sells": sells,
        "n_eis": len(eis),
        "n_buys": len(buys),
        "n_names": len(seen_tok),
        "same_token_adds": adds,
        "approves": approves,
        "native_out": native_out,
        "internals": internals,
        "drains": drains,
        "hold_s": hold_s,
        "tokens": tok_rows,
        "births": my_births,
        "calldata_vs_first": calldata_hits,
        "first_buy": first_buy,
        "first_sell": first_sell,
    }


def c5a_fourth(printers: dict[str, dict]) -> dict:
    log("\n=== c5a195fc 4-token bag ===")
    launches = creator_pons(C5A, {})
    tokens = creator_tokens(C5A)
    printed = []
    for pfx, row in printers.items():
        for t in row.get("tokens") or []:
            if (t.get("creator") or "") == C5A:
                printed.append({"printer": pfx, "token": t["token"], "symbol": t.get("symbol"), "ts": t.get("first_print")})
    # also scan 1f944 if not in set
    log(f"  pons={launches['n_pons']} tokens_resolved={len(tokens)}")
    for t in tokens:
        log(f"    {t.get('ts')} {t.get('symbol')} {t['token'][:12]}")
    known_printed = {
        "0xb497ffee09298db65a79bf856320e5e06ac7d494",
        "0x90c6f2b40fdeaa7c5bd31e3cd735061877d3e334",
        "0xa004ccc90ff747d5439364625fa453f41ec03091",
    }
    fourth = [t for t in tokens if t["token"] not in known_printed]
    later = []
    for t in fourth:
        # any ≥1.90 EIS into caf681 on this token?
        n = 0
        for xfer in pages(f"/tokens/{t['token']}/transfers", 8):
            n += 1
        later.append({**t, "transfer_pages_seen": n})
    return {
        "creator": C5A,
        "pons": launches,
        "tokens": tokens,
        "printed_by_census": printed,
        "fourth": fourth,
    }


def main():
    senders = dash_senders()
    cb = [s for s in senders if (s.get("source") or "").lower() == "callback"]
    log(f"dashboard callback senders={len(cb)} (all senders={len(senders)})")
    for s in cb:
        addr = (s.get("address") or "").lower()
        log(f"  {(addr or '')[:10]} en={s.get('enabled')} via={s.get('drip_from')} eth={s.get('drip_eth')} {s.get('last_event')}")

    births = discover_births()
    targets = resolve_targets(births, senders)
    missing = [p for p in HANDOFF_LIVE + HANDOFF_DRAINED if p not in targets]
    log(f"\nresolved {len(targets)} missing={missing}")

    # include 1f944 for the 4th-token fixture
    targets.setdefault("1f944eeb", ONEF)

    creator_cache: dict = {}
    printers = {}
    for pfx in HANDOFF_LIVE + HANDOFF_DRAINED + ["1f944eeb"]:
        addr = targets.get(pfx)
        if not addr:
            log(f"\n=== {pfx} UNRESOLVED ===")
            continue
        printers[pfx] = census_printer(pfx, addr, births, creator_cache)
        time.sleep(0.15)

    fourth = c5a_fourth(printers)

    bag_sizes = []
    names = []
    token_in_calldata = []
    for pfx, row in printers.items():
        names.append(row["n_names"])
        for t in row.get("tokens") or []:
            if t.get("creator_n_pons") is not None:
                bag_sizes.append(t["creator_n_pons"])
        token_in_calldata.extend(c["first_token_in_calldata"] for c in row.get("calldata_vs_first") or [])

    summary = {
        "n_printers": len(printers),
        "names_per_session": dict(Counter(names)),
        "creator_bag_sizes": dict(Counter(bag_sizes)),
        "fund_calldata_names_first_token": {
            "true": sum(1 for x in token_in_calldata if x),
            "false": sum(1 for x in token_in_calldata if not x),
        },
        "unresolved": missing,
    }
    log("\n=== summary ===")
    log(json.dumps(summary, indent=2))

    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "note": "research only. do not paste printers/sinks/banks as senders or treasuries.",
        "summary": summary,
        "births": births,
        "targets": targets,
        "printers": printers,
        "c5a195fc": fourth,
        "creators": creator_cache,
    }
    path = OUT / "callback_pick.json"
    path.write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
