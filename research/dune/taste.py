#!/usr/bin/env python3
"""Find wallets that trade the seed's tokens — not just the e492 router.

Walk the seed's recent buys, pull profit-ranked traders on those tokens
(no smart_degen tag), keep wallets that show up on several of his names,
then reuse the session scorer.

    python3 taste.py
    python3 taste.py --tokens 40 --min-hits 3 --top 28
"""
from __future__ import annotations

import argparse
import json
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor

from common import OUT, SEED, ensure_out, log
from score import cli, fetch_activity, profile_one, stats, style_distance, verdict

KNOWN_SKIP = {
    SEED,
    "0xf90c30e87a3cef74b8be2cdd1c4d1407e27df92f",  # proven same-tape clone
    "0x8366a39cc670b4001a1121b8f6a443a643e40951",  # V4 PoolManager
    "0xe492912f37c2a4eca45d42dc67548f4c6cd7ce2b",
    "0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc",  # GMGN router
}
SKIP_TAGS = {"sandwich_bot", "bundler", "dex_bot"}


def seed_tokens(pages: int) -> list[str]:
    acts = fetch_activity(SEED, max_pages=pages, kind=["buy"])
    seen, ordered = set(), []
    for a in acts:
        tok = ((a.get("token") or {}).get("address") or "").lower()
        if not tok or tok in seen:
            continue
        seen.add(tok)
        ordered.append(tok)
    return ordered


def token_traders(token: str, limit: int) -> list[str]:
    d = cli(
        "token",
        "traders",
        "--chain",
        "robinhood",
        "--address",
        token,
        "--limit",
        str(limit),
        "--order-by",
        "profit",
        "--direction",
        "desc",
    )
    if not d:
        return []
    rows = d.get("list") or (d.get("data") or {}).get("list") or []
    out = []
    for r in rows:
        if r.get("addr_type") not in (0, None):
            continue
        tags = {str(t).lower() for t in (r.get("tags") or [])}
        if tags & SKIP_TAGS:
            continue
        addr = (r.get("address") or r.get("wallet_address") or r.get("wallet") or "").lower()
        if addr.startswith("0x") and len(addr) == 42:
            out.append(addr)
    return out


def dummy_row(addr: str, hits: int) -> dict:
    return dict(
        addr=addr,
        n=0,
        n_e492=0,
        days_active=0,
        swaps_per_day=0,
        native_share=0,
        weth_share=0,
        usdg_share=0,
        other_share=0,
        token_hits=hits,
        is_seed=addr == SEED,
    )


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--seed-pages", type=int, default=8)
    ap.add_argument("--tokens", type=int, default=40)
    ap.add_argument("--traders", type=int, default=25)
    ap.add_argument("--min-hits", type=int, default=3)
    ap.add_argument("--min-wr30", type=float, default=0.70)
    ap.add_argument("--near-wr30", type=float, default=0.55)
    ap.add_argument("--min-profit", type=float, default=200)
    ap.add_argument("--min-buys", type=int, default=40)
    ap.add_argument("--top", type=int, default=28)
    ap.add_argument("--pages", type=int, default=12)
    ap.add_argument("--workers", type=int, default=2)
    ap.add_argument("--clone-min", type=int, default=3)
    ap.add_argument("--min-sessions", type=int, default=12)
    ap.add_argument("--min-med-hold", type=float, default=180)
    ap.add_argument("--max-pct-60s", type=float, default=0.25)
    ap.add_argument("--max-lumpy", type=float, default=0.55)
    ap.add_argument("--max-moon", type=float, default=0.15)
    args = ap.parse_args()
    ensure_out()

    toks = seed_tokens(args.seed_pages)[: args.tokens]
    log(f"seed tokens: {len(toks)} from {args.seed_pages} buy pages")

    hits = defaultdict(int)
    for i, tok in enumerate(toks, 1):
        addrs = token_traders(tok, args.traders)
        for a in addrs:
            hits[a] += 1
        if i % 5 == 0 or i == len(toks):
            log(f"  traders {i}/{len(toks)} wallets={len(hits)}")

    co = {a: n for a, n in hits.items() if n >= args.min_hits and a not in KNOWN_SKIP}
    log(f"{len(hits)} traders, {len(co)} with hits>={args.min_hits} (seed/clone dropped)")

    screened = []
    addrs = sorted(co, key=lambda a: -co[a])
    with ThreadPoolExecutor(max_workers=args.workers) as ex:
        for i, (addr, s30) in enumerate(zip(addrs, ex.map(lambda a: stats(a, "30d"), addrs)), 1):
            if not s30:
                continue
            wr = float((s30.get("pnl_stat") or {}).get("winrate") or 0)
            profit = float(s30.get("realized_profit") or 0)
            buys = int(s30.get("buy") or 0)
            screened.append(
                dict(
                    addr=addr,
                    token_hits=co[addr],
                    wr30=wr,
                    profit30_usd=profit,
                    buys30=buys,
                    tokens30=int((s30.get("pnl_stat") or {}).get("token_num") or 0),
                )
            )
            if i % 15 == 0 or i == len(addrs):
                log(f"  stats {i}/{len(addrs)}")

    dest_c = OUT / "taste_candidates.json"
    dest_c.write_text(json.dumps(screened, indent=2))

    elig = [
        r
        for r in screened
        if r["wr30"] >= args.near_wr30
        and r["profit30_usd"] >= args.min_profit
        and r["buys30"] >= args.min_buys
    ]
    elig.sort(key=lambda r: (-r["wr30"], -r["token_hits"], -r["profit30_usd"]))
    # Always keep anyone >= min_wr30, then fill with near-WR by hits.
    hi = [r for r in elig if r["wr30"] >= args.min_wr30]
    rest = [r for r in elig if r["wr30"] < args.min_wr30]
    rest.sort(key=lambda r: (-r["token_hits"], -r["wr30"]))
    picked = (hi + rest)[: args.top]
    log(f"{len(screened)} screened -> {len(elig)} eligible -> profile {len(picked)}")

    seed_row = dummy_row(SEED, 0)
    jobs = [(dummy_row(r["addr"], r["token_hits"]), args.pages) for r in picked]
    jobs.insert(0, (seed_row, args.pages))
    profiles = []
    with ThreadPoolExecutor(max_workers=args.workers) as ex:
        for i, r in enumerate(ex.map(profile_one, jobs), 1):
            if r:
                meta = next((x for x in picked if x["addr"] == r["addr"]), None)
                if meta:
                    r["token_hits"] = meta["token_hits"]
                profiles.append(r)
            log(f"  profiled {i}/{len(jobs)}")

    seed = next((r for r in profiles if r["addr"] == SEED), None)
    seed_sig = (seed or {}).get("buy_sig") or set()
    for r in profiles:
        r["clone_overlap"] = len((r.get("buy_sig") or set()) & seed_sig) if r["addr"] != SEED else 0
        r["verdict"] = verdict(r, args)
        r["style_l1"] = style_distance(r, seed) if seed and r["addr"] != SEED else 0.0
        r.pop("buy_sig", None)

    order = {"SEED": 0, "fit": 1, "near-fit": 2, "too-fast": 3, "thin-sample": 4, "clone-of-seed": 10}
    profiles.sort(
        key=lambda r: (
            order.get(r["verdict"], 8),
            -(r.get("wr30") or 0),
            -(r.get("token_hits") or 0),
        )
    )
    dest = OUT / "taste_scored.json"
    dest.write_text(json.dumps(profiles, indent=2))

    def fmt_pct(v):
        return "-" if v is None else f"{100 * v:.0f}%"

    def fmt_hold(v):
        if v is None:
            return "-"
        if v < 90:
            return f"{v:.0f}s"
        if v < 3600:
            return f"{v / 60:.0f}m"
        return f"{v / 3600:.1f}h"

    fits = [r for r in profiles if r["verdict"] in ("fit", "near-fit")]
    log(f"\n{len(fits)} fit/near / {len(profiles)} -> {dest}\n")
    print(
        f"{'addr':<14}{'verdict':<16}{'hits':>4}{'wr30':>6}{'pnl30':>8}"
        f"{'medH':>6}{'<60s':>5}{'sess':>5}{'clone':>6}  handle"
    )
    for r in profiles:
        print(
            f"{r['addr'][:12]:<14}{r['verdict']:<16}{r.get('token_hits') or 0:>4}"
            f"{fmt_pct(r.get('wr30')):>6}{(r.get('profit30_usd') or 0):>8.0f}"
            f"{fmt_hold(r.get('med_hold_s')):>6}{fmt_pct(r.get('pct_le_60s')):>5}"
            f"{r.get('n_sessions') or 0:>5}{r.get('clone_overlap') or 0:>6}  "
            f"{r.get('handle') or ''}"
        )
    if fits:
        print("\nfits / near-fits:")
        for r in fits:
            print(
                f"  {r['verdict']:<8} {r['addr']}  wr30={fmt_pct(r['wr30'])}  "
                f"hits={r.get('token_hits')}  medHold={fmt_hold(r['med_hold_s'])}  "
                f"clone={r.get('clone_overlap')}"
            )


if __name__ == "__main__":
    main()
