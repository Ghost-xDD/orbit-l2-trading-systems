#!/usr/bin/env python3
"""Read-only: da4bcee inbound tokens vs pump-leader ≥3 ETH buys."""
from __future__ import annotations

import json
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-da4bcee-probe/1.0"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
SINK = "0xda4bcee76b29efec9697fcf663601c2042043968"

LEADERS = {
    "f4d15": "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d",
    "2b9d16": "0x2b9d165a8b126690ef59390bee41ee44d8043b7e",
    "f1d247": "0xf1d2479f96da5c77c3aae78a0d05f6e668e64e4b",
    "c75f9": "0xc75f9de181e6cb4bd89aa657f28141364309d013",
    "7f29": "0x7f29800f4e1548446ad19159e47b0be5adac1adf",
    "8569": "0x8569b6806ac5e569a2cbeba2ef20c99915747279",
}

OUT = Path(__file__).resolve().parent / "out" / "da4bcee"
OUT.mkdir(parents=True, exist_ok=True)


def http_json(url: str, retries: int = 6):
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA, "Accept": "application/json"})
            with urllib.request.urlopen(req, timeout=45) as resp:
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            last = e
            time.sleep(float(e.headers.get("Retry-After") or (1.4 * (i + 1))))
        except Exception as e:
            last = e
            time.sleep(1.4 * (i + 1))
    raise last


def pages(path: str, max_pages: int):
    params = None
    for _ in range(max_pages):
        q = f"?{urllib.parse.urlencode(params)}" if params else ""
        data = http_json(f"{BLOCKSCOUT}{path}{q}") or {}
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        if not nxt or not items:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or x.get("address") or "").lower()
    return (x or "").lower()


def wei_eth(v) -> float:
    try:
        return int(v or 0) / 1e18
    except Exception:
        return 0.0


def parse_ts(s: str) -> datetime | None:
    if not s:
        return None
    return datetime.fromisoformat(s.replace("Z", "+00:00"))


def token_from_tx(it) -> tuple[str | None, str | None]:
    for tt in it.get("token_transfers") or []:
        tok = tt.get("token") or {}
        h = (tok.get("address") or tok.get("hash") or "").lower()
        if h and h != "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee" and h != WETH:
            return h, tok.get("symbol") or tok.get("name")
    dec = it.get("decoded_input") or {}
    for p in dec.get("parameters") or []:
        name = (p.get("name") or "").lower()
        if name in ("tokenout", "token", "token_out"):
            v = (p.get("value") or "").lower()
            if v and v != WETH:
                return v, None
    return None, None


def main():
    sink = SINK.lower()
    info = http_json(f"{BLOCKSCOUT}/addresses/{sink}") or {}
    print("=== address ===")
    print(json.dumps({
        "hash": info.get("hash"),
        "is_contract": info.get("is_contract"),
        "name": info.get("name"),
        "coin_balance": wei_eth(info.get("coin_balance")),
        "tx_count": info.get("transactions_count") or info.get("tx_count"),
        "token_transfers_count": info.get("token_transfers_count"),
        "creation": info.get("creation_transaction_hash") or info.get("creator_address_hash"),
    }, indent=2))

    print("\n=== txs (from/to sink) ===")
    tx_methods = Counter()
    txs_from = 0
    txs_to = 0
    native_in = []
    native_out = []
    tx_items = list(pages(f"/addresses/{sink}/transactions", 20))
    for tx in tx_items:
        method = tx.get("method") or tx.get("tx_types") or ""
        if isinstance(method, list):
            method = ",".join(method)
        frm = addr_of(tx.get("from"))
        to = addr_of(tx.get("to"))
        val = wei_eth(tx.get("value"))
        if frm == sink:
            txs_from += 1
            tx_methods[f"OUT:{method}"] += 1
            if val > 0:
                native_out.append({"ts": tx.get("timestamp"), "eth": val, "to": to, "hash": tx.get("hash")})
        if to == sink:
            txs_to += 1
            tx_methods[f"IN:{method}"] += 1
            if val > 0:
                native_in.append({"ts": tx.get("timestamp"), "eth": val, "from": frm, "hash": tx.get("hash")})
    print(f"tx pages items={len(tx_items)} from={txs_from} to={txs_to}")
    print("methods", tx_methods.most_common(20))
    print("native_in", native_in[:15], "n=", len(native_in))
    print("native_out", native_out[:15], "n=", len(native_out))

    print("\n=== current tokens ===")
    holdings = []
    for t in pages(f"/addresses/{sink}/tokens", 20):
        tok = t.get("token") or {}
        holdings.append({
            "token": addr_of(tok),
            "symbol": tok.get("symbol"),
            "name": tok.get("name"),
            "value": t.get("value"),
            "token_type": tok.get("type"),
        })
    print(f"holdings={len(holdings)}")
    for h in holdings[:30]:
        print(f"  {h['symbol']:12} {h['token']} val={h['value']}")

    print("\n=== token transfers ===")
    inbound = []
    outbound = []
    from_counter = Counter()
    tok_first = {}
    tok_meta = {}
    tts = list(pages(f"/addresses/{sink}/token-transfers", 40))
    for tt in tts:
        tok = tt.get("token") or {}
        token = addr_of(tok)
        if not token or token == WETH:
            continue
        frm = addr_of(tt.get("from"))
        to = addr_of(tt.get("to"))
        row = {
            "ts": tt.get("timestamp"),
            "token": token,
            "symbol": tok.get("symbol"),
            "name": tok.get("name"),
            "from": frm,
            "to": to,
            "value": tt.get("total") or tt.get("value") or (tt.get("total") or {}).get("value") if isinstance(tt.get("total"), dict) else tt.get("total"),
            "tx": tt.get("tx_hash") or (tt.get("transaction_hash")),
            "type": tt.get("type"),
            "method": tt.get("method"),
        }
        tok_meta[token] = {"symbol": tok.get("symbol"), "name": tok.get("name")}
        if to == sink:
            inbound.append(row)
            from_counter[frm] += 1
            if token not in tok_first or (row["ts"] or "") < (tok_first[token]["ts"] or ""):
                tok_first[token] = row
        if frm == sink:
            outbound.append(row)

    print(f"tt items={len(tts)} inbound={len(inbound)} outbound={len(outbound)} unique_in={len(tok_first)}")
    print("top senders", from_counter.most_common(15))
    print("sample inbound:")
    for r in inbound[:12]:
        print(f"  {r['ts']} {r['symbol']:10} from={r['from'][:10]} type={r['type']} method={r['method']} tx={r['tx']}")
    print("sample outbound:")
    for r in outbound[:12]:
        print(f"  {r['ts']} {r['symbol']:10} to={r['to'][:10]} type={r['type']} method={r['method']}")

    print("\n=== leader ≥3 ETH EIS ===")
    leader_buys = []
    for name, addr in LEADERS.items():
        n = 0
        for tx in pages(f"/addresses/{addr}/transactions", 25):
            if addr_of(tx.get("from")) != addr:
                continue
            method = tx.get("method") or ""
            val = wei_eth(tx.get("value"))
            if method != "exactInputSingle" or val < 3:
                continue
            token, symbol = token_from_tx(tx)
            if not token:
                # fetch full tx
                try:
                    full = http_json(f"{BLOCKSCOUT}/transactions/{tx.get('hash')}") or {}
                    token, symbol = token_from_tx(full)
                    time.sleep(0.08)
                except Exception:
                    pass
            n += 1
            leader_buys.append({
                "leader": name,
                "addr": addr,
                "ts": tx.get("timestamp"),
                "eth": round(val, 4),
                "token": token,
                "symbol": symbol,
                "hash": tx.get("hash"),
            })
        print(f"  {name}: {n} EIS>=3 from {addr}")

    by_tok = defaultdict(list)
    for b in leader_buys:
        if b["token"]:
            by_tok[b["token"]].append(b)

    hits = []
    misses_no_token = 0
    for token, first in tok_first.items():
        buys = by_tok.get(token) or []
        if not buys:
            continue
        first_ts = parse_ts(first["ts"])
        for b in buys:
            bts = parse_ts(b["ts"])
            lag_s = (bts - first_ts).total_seconds() if first_ts and bts else None
            hits.append({
                "token": token,
                "symbol": first.get("symbol") or b.get("symbol") or tok_meta.get(token, {}).get("symbol"),
                "recv_ts": first["ts"],
                "recv_from": first["from"],
                "recv_tx": first["tx"],
                "leader": b["leader"],
                "buy_ts": b["ts"],
                "buy_eth": b["eth"],
                "buy_hash": b["hash"],
                "lag_hours": round(lag_s / 3600, 2) if lag_s is not None else None,
                "recv_before_buy": lag_s is not None and lag_s > 0,
            })

    hits.sort(key=lambda x: x.get("buy_ts") or "", reverse=True)
    print(f"\n=== HITS recv-then-leader-buy: {len(hits)} ===")
    before = sum(1 for h in hits if h["recv_before_buy"])
    after = sum(1 for h in hits if h["lag_hours"] is not None and h["lag_hours"] < 0)
    print(f"recv before buy={before} recv after buy={after}")
    for h in hits[:40]:
        print(
            f"  {h['symbol']:10} lag={h['lag_hours']}h  recv={h['recv_ts']} from={h['recv_from'][:12]}  "
            f"{h['leader']} {h['buy_eth']}ETH {h['buy_ts']}  tok={h['token']}"
        )

    # also: recent pulse tokens — did sink receive them?
    pulse_tokens = [
        ("9f5b Pekuu", "0x9f5b0fb0318fdfb7af1ce0d4ceeee931214ae6eb"),
        ("Fan", "0x6c4f535b41c77d9829c92a21737d899562253607"),
        ("d819 Pekuu", "0xd8197f0d0ed092bd4483572d0a73763d5a38bc92"),
        ("arip", "0xbb9e431a831befcee5c53fd6ea1ca84ecaf4c949"),
    ]
    print("\n=== pulse tokens in sink inbound? ===")
    in_set = set(tok_first)
    for name, tok in pulse_tokens:
        print(f"  {name} {tok}  inbound={tok in in_set}  first={tok_first.get(tok)}")

    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "info": {
            "is_contract": info.get("is_contract"),
            "coin_balance": wei_eth(info.get("coin_balance")),
            "tx_count_field": info.get("transactions_count") or info.get("tx_count"),
        },
        "tx_summary": {
            "items": len(tx_items),
            "from": txs_from,
            "to": txs_to,
            "methods": tx_methods.most_common(),
            "native_in": native_in,
            "native_out": native_out,
        },
        "holdings": holdings,
        "inbound_n": len(inbound),
        "outbound_n": len(outbound),
        "unique_tokens_in": len(tok_first),
        "top_senders": from_counter.most_common(30),
        "tok_first": tok_first,
        "leader_buys": leader_buys,
        "hits": hits,
    }
    (OUT / "probe.json").write_text(json.dumps(out, indent=2, default=str))
    print(f"\nwrote {OUT / 'probe.json'}")


if __name__ == "__main__":
    main()
