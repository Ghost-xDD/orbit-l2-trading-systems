#!/usr/bin/env python3
"""RH token book from operator wallets' GMGN buys. Research only.

    python3 book.py
    python3 book.py --pages 8
"""
from __future__ import annotations

import argparse
import json

from common import OUT, USDG, WETH, ZERO, ensure_out, log
from score import fetch_activity

SOURCES = [
    "0x547dd6e4b0296446837d15776e1d9318ba20824f",
    "0x2a16e2aaa49774d4446b1b5732872cf932396b00",
    "0xa2d9bc3c7a78b964c71ac22a33a53329d452d000",
]

NATIVE_EEE = "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"
QUOTES = {USDG.lower(), WETH.lower(), ZERO.lower(), NATIVE_EEE}


def is_quote(addr: str) -> bool:
    return (addr or "").lower() in QUOTES


def tokens_from_acts(acts: list) -> list[dict]:
    seen: set[str] = set()
    out: list[dict] = []
    for a in acts:
        tok = ((a.get("token") or {}).get("address") or "").lower()
        if not tok or tok in seen or is_quote(tok):
            continue
        seen.add(tok)
        out.append(
            {
                "address": tok,
                "symbol": ((a.get("token") or {}).get("symbol") or "").strip(),
            }
        )
    return out


def count_trader_hits(
    per_token: list[list[str]],
    skip: set[str],
    min_hits: int,
) -> dict[str, int]:
    skip_l = {s.lower() for s in skip}
    hits: dict[str, int] = {}
    for addrs in per_token:
        seen: set[str] = set()
        for a in addrs:
            w = (a or "").lower()
            if not w or w in skip_l or w in seen:
                continue
            seen.add(w)
            hits[w] = hits.get(w, 0) + 1
    return {a: n for a, n in hits.items() if n >= min_hits}


def union_books(per_wallet: dict[str, list[dict]]) -> list[dict]:
    order: list[str] = []
    by_addr: dict[str, dict] = {}
    for wallet, toks in per_wallet.items():
        w = wallet.lower()
        for t in toks:
            addr = (t.get("address") or "").lower()
            if not addr:
                continue
            if addr not in by_addr:
                order.append(addr)
                by_addr[addr] = {
                    "address": addr,
                    "symbol": t.get("symbol") or "",
                    "sources": [],
                    "n_sources": 0,
                }
            if w not in by_addr[addr]["sources"]:
                by_addr[addr]["sources"].append(w)
                by_addr[addr]["n_sources"] = len(by_addr[addr]["sources"])
            if not by_addr[addr]["symbol"] and t.get("symbol"):
                by_addr[addr]["symbol"] = t["symbol"]
    return [by_addr[a] for a in order]


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--pages", type=int, default=8)
    ap.add_argument("--out", default=str(OUT / "rh_book_tokens.json"))
    ap.add_argument("--walk-shared", action="store_true")
    ap.add_argument("--traders", type=int, default=25)
    ap.add_argument("--min-hits", type=int, default=3)
    ap.add_argument("--from-json", default="")
    args = ap.parse_args()
    ensure_out()

    path = args.out
    if args.from_json:
        dest = json.loads(open(args.from_json).read())
        book = dest["tokens"]
        log(f"loaded {len(book)} tokens from {args.from_json}")
    else:
        per: dict[str, list[dict]] = {}
        for w in SOURCES:
            acts = fetch_activity(w, args.pages, kind=["buy"])
            toks = tokens_from_acts(acts)
            per[w] = toks
            log(f"{w[:10]}… buys={len(acts)} tokens={len(toks)}")

        book = union_books(per)
        dest = {
            "chain": "robinhood",
            "pages": args.pages,
            "sources": SOURCES,
            "n_unique": len(book),
            "tokens": book,
            "per_wallet": {w: len(per[w]) for w in SOURCES},
        }
        with open(path, "w") as f:
            json.dump(dest, f, indent=2)
    shared = [t for t in book if t["n_sources"] >= 2]
    log(f"{len(book)} unique tokens, {len(shared)} on ≥2 source wallets → {path}")
    for t in book:
        src = ",".join(s[:6] for s in t["sources"])
        print(f"{t['n_sources']}  {t['symbol'] or '?':<12} {t['address']}  {src}")

    if not args.walk_shared:
        return

    from taste import token_traders

    per_token = []
    for i, t in enumerate(shared, 1):
        addrs = token_traders(t["address"], args.traders)
        per_token.append(addrs)
        log(f"  traders {i}/{len(shared)} {t['symbol'] or t['address'][:10]} n={len(addrs)}")

    hits = count_trader_hits(per_token, skip=set(SOURCES), min_hits=args.min_hits)
    ranked = sorted(hits.items(), key=lambda kv: (-kv[1], kv[0]))
    walk_path = str(OUT / "rh_book_traders.json")
    with open(walk_path, "w") as f:
        json.dump(
            {
                "chain": "robinhood",
                "tokens": shared,
                "min_hits": args.min_hits,
                "n_wallets": len(ranked),
                "wallets": [{"wallet": a, "hits": n} for a, n in ranked],
            },
            f,
            indent=2,
        )
    log(f"{len(ranked)} wallets with hits>={args.min_hits} on {len(shared)} shared names → {walk_path}")
    for a, n in ranked:
        print(f"{n:>3}  {a}")


if __name__ == "__main__":
    main()
