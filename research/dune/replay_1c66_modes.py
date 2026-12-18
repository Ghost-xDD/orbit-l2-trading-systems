#!/usr/bin/env python3
"""Replay copy modes on 1c66's GMGN tape. Research only — no roster writes."""
from __future__ import annotations

import json
import math
from collections import defaultdict
from pathlib import Path

from common import OUT
from score import fetch_activity

W = "0x1c66ae54d5e4ee86980c90edbc55ddb29161b4ea"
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
        "sum": sum(xs),  # equal-weight clip return sum
        "n_2x": sum(1 for x in xs if x >= 1),
        "n_lt_m50": sum(1 for x in xs if x <= -0.5),
    }
    if extra:
        d.update(extra)
    return d


def main():
    OUT.mkdir(exist_ok=True)
    acts_path = OUT / "acts_1c66.json"
    if acts_path.is_file():
        acts = json.loads(acts_path.read_text())
        print(f"loaded {len(acts)} cached acts")
    else:
        print("fetching activity")
        acts = fetch_activity(W, max_pages=120, page_size=20)
        acts_path.write_text(json.dumps(acts))
        print(f"wrote {len(acts)} acts")

    sess = sessions_from(acts)
    closed = [s for s in sess if s["buys"] and s["sells"] and s["buys"][0]["px"] and s["sells"][0]["px"]]
    print(f"sessions {len(sess)} priced {len(closed)}")

    modes = defaultdict(list)
    timing = []
    for s in closed:
        buys, sells = s["buys"], s["sells"]
        t0, p0 = buys[0]["ts"], buys[0]["px"]
        t_sell, p_sell = sells[0]["ts"], sells[0]["px"]
        t_close, p_close = sells[-1]["ts"], sells[-1]["px"]
        dt_sell = t_sell - t0
        dt_close = t_close - t0
        n_buys, n_sells = len(buys), len(sells)
        adds_before_sell = sum(1 for b in buys[1:] if b["ts"] < t_sell)
        dt_add = (buys[1]["ts"] - t0) if len(buys) > 1 else None
        buy_usd = sum(b["usd"] for b in buys)
        sell_usd = sum(x["usd"] for x in sells)
        leader_ret = (sell_usd - buy_usd) / buy_usd if buy_usd > 0 else None
        buy_qty = sum(b["qty"] for b in buys)
        vwap_in = buy_usd / buy_qty if buy_qty else None

        p_n1, n1_how = enter_n1(buys)
        p_exit_fs = p_sell * (1 - EXIT_SLIP)
        p_exit_cl = p_close * (1 - EXIT_SLIP) if p_close else None

        fifo = p_sell / p0 - 1
        fifo_n1 = p_exit_fs / p_n1 - 1 if p_n1 else None
        hold_close = p_close / p0 - 1 if p_close else None
        hold_close_n1 = p_exit_cl / p_n1 - 1 if p_n1 and p_exit_cl else None

        # confirmation: 2nd buy, then first sell (skip if sell before 2nd buy)
        conf = None
        conf_n1 = None
        if len(buys) >= 2 and buys[1]["px"] and buys[1]["ts"] < t_sell:
            conf = p_sell / buys[1]["px"] - 1
            # n1 after 2nd buy: toward 3rd or +50bps
            p2 = buys[1]["px"]
            if len(buys) >= 3 and buys[2]["px"] and buys[2]["ts"] > buys[1]["ts"]:
                dt = buys[2]["ts"] - buys[1]["ts"]
                w = min(1.0, N1_S / max(dt, 1e-9))
                p_ent = p2 * (1 - w) + buys[2]["px"] * w
            else:
                p_ent = p2 * 1.005
            conf_n1 = p_exit_fs / p_ent - 1

        # timer marks from later fills (leader's own path)
        def timer_ret(h, lagged=False):
            t_end = t0 + h
            later = [b for b in buys[1:] if b["ts"] >= t_end and b["px"]] + [
                x for x in sells if x["ts"] >= t_end and x["px"]
            ]
            if not later:
                return None
            mark = min(later, key=lambda x: x["ts"])["px"]
            if lagged:
                return mark * (1 - EXIT_SLIP) / p_n1 - 1 if p_n1 else None
            return mark / p0 - 1

        # hybrid: first sell if it comes before h, else timer
        def hybrid(h, lagged=False):
            if dt_sell <= h:
                return fifo_n1 if lagged else fifo
            return timer_ret(h, lagged=lagged)

        modes["fifo"].append(fifo)
        modes["fifo_n1"].append(fifo_n1)
        modes["first_to_close"].append(hold_close)
        modes["first_to_close_n1"].append(hold_close_n1)
        modes["leader_session"].append(leader_ret)
        modes["confirm_then_fs"].append(conf)
        modes["confirm_then_fs_n1"].append(conf_n1)
        for h, name in [(15, "t15"), (60, "t60"), (180, "t180"), (600, "t600")]:
            modes[name].append(timer_ret(h, False))
            modes[name + "_n1"].append(timer_ret(h, True))
            modes["hyb_" + name].append(hybrid(h, False))
            modes["hyb_" + name + "_n1"].append(hybrid(h, True))

        # vs leader vwap: did first-buy beat their average in?
        beat_vwap = (vwap_in / p0 - 1) if vwap_in and p0 else None

        timing.append(
            {
                "symbol": s["symbol"],
                "lp": s["lp"],
                "n_buys": n_buys,
                "n_sells": n_sells,
                "adds_before_sell": adds_before_sell,
                "dt_add": dt_add,
                "dt_sell": dt_sell,
                "dt_close": dt_close,
                "fifo": fifo,
                "fifo_n1": fifo_n1,
                "first_to_close": hold_close,
                "leader_session": leader_ret,
                "buy_usd": buy_usd,
                "p0": p0,
                "p_n1": p_n1,
                "n1_how": n1_how,
                "beat_vwap": beat_vwap,
                "first_usd": buys[0]["usd"],
            }
        )

    report = {k: summarize(v) for k, v in modes.items()}

    dts = [t["dt_sell"] for t in timing]
    adds = [t["dt_add"] for t in timing if t["dt_add"] is not None]
    spray = sum(1 for t in timing if t["adds_before_sell"] >= 1)
    report["timing"] = {
        "n": len(timing),
        "med_dt_sell": qtile(dts, 0.5),
        "p10_dt_sell": qtile(dts, 0.1),
        "p25_dt_sell": qtile(dts, 0.25),
        "p75_dt_sell": qtile(dts, 0.75),
        "pct_sell_le_1s": sum(1 for x in dts if x <= 1) / len(dts),
        "pct_sell_le_5s": sum(1 for x in dts if x <= 5) / len(dts),
        "pct_sell_le_15s": sum(1 for x in dts if x <= 15) / len(dts),
        "pct_sell_le_60s": sum(1 for x in dts if x <= 60) / len(dts),
        "pct_sell_le_300s": sum(1 for x in dts if x <= 300) / len(dts),
        "pct_spray_before_first_sell": spray / len(timing),
        "med_dt_add": qtile(adds, 0.5),
        "p10_dt_add": qtile(adds, 0.1),
        "pct_add_le_3s": sum(1 for x in adds if x <= 3) / len(adds) if adds else None,
        "med_n_buys": qtile([t["n_buys"] for t in timing], 0.5),
        "med_n_sells": qtile([t["n_sells"] for t in timing], 0.5),
        "med_first_usd": qtile([t["first_usd"] for t in timing], 0.5),
        "pct_fifo_beats_leader": sum(
            1
            for t in timing
            if t["fifo"] is not None
            and t["leader_session"] is not None
            and t["fifo"] > t["leader_session"]
        )
        / len(timing),
        "pct_fifo_n1_beats_leader": sum(
            1
            for t in timing
            if t["fifo_n1"] is not None
            and t["leader_session"] is not None
            and t["fifo_n1"] > t["leader_session"]
        )
        / len(timing),
    }

    # dollar-weighted FIFO vs leader (equal clip $1 vs their actual dollars)
    # also clip-$450 equal weight already in mean.

    dest = OUT / "modes_1c66.json"
    dest.write_text(json.dumps({"modes": report, "n_acts": len(acts), "n_closed": len(closed)}, indent=2))
    print(json.dumps(report, indent=2, default=str))
    print("wrote", dest)


if __name__ == "__main__":
    main()
