#!/usr/bin/env python3
"""Replay FIFO N+1 vs session on GMGN tapes. Research only — no roster writes.

    python3 replay_fifo_modes.py
    python3 replay_fifo_modes.py --in out/fifo_shortlist.json --out out/fifo_replay.json
"""
from __future__ import annotations

import argparse
import json
import math
from collections import defaultdict
from pathlib import Path

from common import OUT
from score import fetch_activity

SEED = "0x1c66ae54d5e4ee86980c90edbc55ddb29161b4ea"
N1_S = 0.1  # ~1 RH block
EXIT_SLIP = 0.005  # 50 bps worse than leader's sell fill (they hit first)


def f(x):
    try:
        if x in (None, ""):
            return None
        return float(x)
    except (TypeError, ValueError):
        return None


def px_of(a):
    usd = f(a.get("cost_usd"))
    qty = f(a.get("token_amount"))
    if usd and qty and qty > 0 and usd > 0:
        return usd / qty
    p = f(a.get("price_usd"))
    return p if p and p > 0 else None


def sessions_from(acts):
    by = defaultdict(list)
    for a in acts:
        tok = ((a.get("token") or {}).get("address") or "").lower()
        if tok:
            by[tok].append(a)
    out = []
    for tok, evs in by.items():
        evs.sort(key=lambda e: e.get("timestamp") or 0)
        cur = None
        for e in evs:
            kind = e.get("event_type")
            ts = e.get("timestamp") or 0
            px = px_of(e)
            usd = f(e.get("cost_usd")) or 0.0
            qty = f(e.get("token_amount")) or 0.0
            if kind == "buy":
                if cur is None:
                    cur = {
                        "token": tok,
                        "symbol": (e.get("token") or {}).get("symbol") or "",
                        "lp": e.get("launchpad_platform") or e.get("launchpad") or "",
                        "first_to": (e.get("to_address") or "").lower(),
                        "buys": [],
                        "sells": [],
                    }
                cur["buys"].append({"ts": ts, "px": px, "usd": usd, "qty": qty})
            elif kind == "sell" and cur is not None:
                cur["sells"].append({"ts": ts, "px": px, "usd": usd, "qty": qty})
                if int(e.get("is_open_or_close") or 0) == 1:
                    out.append(cur)
                    cur = None
    return out


def qtile(xs, p):
    xs = [x for x in xs if x is not None and not (isinstance(x, float) and math.isnan(x))]
    if not xs:
        return None
    ys = sorted(xs)
    i = int(round((len(ys) - 1) * p))
    return ys[max(0, min(len(ys) - 1, i))]


def enter_n1(buys):
    """Price ~100ms after first buy, using the leader's own next fill as the path."""
    p0 = buys[0]["px"]
    if not p0:
        return None, "no_px"
    if len(buys) < 2 or not buys[1]["px"]:
        return p0 * 1.005, "no_add"  # 50 bps: they already moved the curve
    dt = max(0.0, buys[1]["ts"] - buys[0]["ts"])
    p1 = buys[1]["px"]
    if dt <= 0:
        return p1, "same_ts_add"
    w = min(1.0, N1_S / dt)
    return p0 * (1 - w) + p1 * w, "interp"


def summarize(rets, extra=None):
    xs = [r for r in rets if r is not None]
    if not xs:
        return {"n": 0}
    wins = [x for x in xs if x > 0]
    d = {
        "n": len(xs),
        "wr": len(wins) / len(xs),
        "med": qtile(xs, 0.5),
        "p10": qtile(xs, 0.1),
        "p90": qtile(xs, 0.9),
        "mean": sum(xs) / len(xs),
        "sum": sum(xs),
        "n_2x": sum(1 for x in xs if x >= 1),
        "n_lt_m50": sum(1 for x in xs if x <= -0.5),
    }
    if extra:
        d.update(extra)
    return d


def replay_wallet(acts):
    sess = sessions_from(acts)
    closed = [
        s
        for s in sess
        if s["buys"] and s["sells"] and s["buys"][0]["px"] and s["sells"][0]["px"]
    ]
    fifo_n1 = []
    leader_session = []
    dts = []
    for s in closed:
        buys, sells = s["buys"], s["sells"]
        t0 = buys[0]["ts"]
        t_sell, p_sell = sells[0]["ts"], sells[0]["px"]
        buy_usd = sum(b["usd"] for b in buys)
        sell_usd = sum(x["usd"] for x in sells)
        leader_ret = (sell_usd - buy_usd) / buy_usd if buy_usd > 0 else None
        p_n1, _ = enter_n1(buys)
        p_exit_fs = p_sell * (1 - EXIT_SLIP)
        n1 = p_exit_fs / p_n1 - 1 if p_n1 else None
        fifo_n1.append(n1)
        leader_session.append(leader_ret)
        dts.append(t_sell - t0)
    timing = {
        "n": len(dts),
        "pct_sell_le_5s": (sum(1 for x in dts if x <= 5) / len(dts)) if dts else None,
        "med_dt_sell": qtile(dts, 0.5),
    }
    hops = [{"to": s.get("first_to") or "", "lp": s.get("lp") or ""} for s in closed]
    return {
        "n_closed": len(closed),
        "fifo_n1": summarize(fifo_n1),
        "leader_session": summarize(leader_session),
        "timing": timing,
        "hops": hops,
    }


def acts_cache(wallet: str) -> Path:
    w = wallet.lower()
    if w == SEED:
        return OUT / "acts_1c66.json"
    return OUT / f"acts_{w[2:10]}.json"


def load_acts(wallet: str, max_pages: int = 120) -> list:
    path = acts_cache(wallet)
    if path.is_file():
        return json.loads(path.read_text())
    acts = fetch_activity(wallet, max_pages=max_pages, page_size=20)
    path.write_text(json.dumps(acts))
    return acts


def _save(dest: Path, rows: list[dict]):
    dest.write_text(json.dumps({"n": len(rows), "wallets": rows}, indent=2))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--in", dest="src", default=str(OUT / "fifo_shortlist.json"))
    ap.add_argument("--out", default=str(OUT / "fifo_replay.json"))
    ap.add_argument("--pages", type=int, default=120)
    args = ap.parse_args()
    OUT.mkdir(exist_ok=True)
    blob = json.loads(Path(args.src).read_text())
    short = blob["wallets"] if isinstance(blob, dict) and "wallets" in blob else blob
    dest = Path(args.out)
    done = []
    seen = set()
    if dest.is_file():
        prev = json.loads(dest.read_text())
        done = prev["wallets"] if isinstance(prev, dict) and "wallets" in prev else prev
        seen = {r["wallet"].lower() for r in done}
        print(f"resume {len(done)} already in {dest}")
    for i, row in enumerate(short, 1):
        w = (row.get("wallet") or "").lower()
        if not w or w in seen:
            continue
        print(f"{i}/{len(short)} {w[:10]}…", flush=True)
        acts = load_acts(w, max_pages=args.pages)
        report = replay_wallet(acts)
        report["wallet"] = w
        report["n_acts"] = len(acts)
        report["lane_src"] = row.get("lane")
        done.append(report)
        seen.add(w)
        _save(dest, done)
        fn = report["fifo_n1"]
        sm = report["leader_session"]
        pk = (report.get("timing") or {}).get("pct_sell_le_5s")
        print(
            f"  closed={report['n_closed']} fifo_wr={fn.get('wr')} "
            f"sess_wr={sm.get('wr')} packed={pk}",
            flush=True,
        )
    print(f"wrote {len(done)} -> {dest}")


if __name__ == "__main__":
    main()
