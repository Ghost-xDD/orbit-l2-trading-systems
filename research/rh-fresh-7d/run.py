#!/usr/bin/env python3
"""Robinhood 7d fresh-wallet fire tape.

Universe: GMGN trending ∪ trenches, age ≤7d, no ATH floor.
Event: first GMGN fresh_wallet whose buys on that token reach $250 / $1k.
Outcome: token kline return after the fire (including names that later die).

  python3 research/rh-fresh-7d/run.py              # resume
  python3 research/rh-fresh-7d/run.py --phase traders
  python3 research/rh-fresh-7d/run.py --phase fires
  python3 research/rh-fresh-7d/run.py --phase klines
  python3 research/rh-fresh-7d/run.py --phase score
"""
from __future__ import annotations

import argparse
import csv
import json
import re
import subprocess
import time
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path("/tmp/gmgn_rh_7d")
REPO_OUT = Path(__file__).resolve().parent
SLEEP = 0.9
CHAIN = "robinhood"


def log(msg: str) -> None:
    print(msg, flush=True)


def fnum(x):
    if x is None or x == "":
        return None
    try:
        return float(x)
    except (TypeError, ValueError):
        return None


def gmgn(*args, tries: int = 6):
    last = ""
    for i in range(tries):
        try:
            p = subprocess.run(
                ["gmgn-cli", *args, "--raw"],
                capture_output=True,
                text=True,
                timeout=60,
            )
        except Exception as e:
            last = str(e)
            time.sleep(2.0 + i)
            continue
        if p.returncode == 0:
            try:
                return json.loads(p.stdout)
            except Exception as e:
                last = str(e)
                time.sleep(1.5)
                continue
        err = (p.stderr or p.stdout or "")[-400:]
        last = err
        if "429" in err or "RATE_LIMIT" in err:
            m = re.search(r"~(\d+)s remaining", err)
            nap = int(m.group(1)) + 5 if m else 45
            log(f"  rate-limit sleep {nap}s")
            time.sleep(nap)
            continue
        time.sleep(1.5 + i)
    return {"_err": last}


def load_universe():
    rows = json.loads((ROOT / "universe_raw.json").read_text())
    now = time.time()
    out = []
    for t in rows:
        created = fnum(t.get("created_f") or t.get("created")) or 0
        if created > 1e12:
            created /= 1000
        age_d = (now - created) / 86400 if created else None
        if age_d is None or age_d < 0 or age_d > 7.5:
            continue
        addr = (t.get("address") or "").lower()
        out.append(
            {
                "address": t.get("address"),
                "address_lc": addr,
                "symbol": t.get("symbol") or "?",
                "name": t.get("name") or "",
                "created": created,
                "age_d": age_d,
                "mc": fnum(t.get("mc")) or 0,
                "ath": fnum(t.get("ath")) or 0,
                "launchpad": t.get("launchpad") or "",
            }
        )
    out.sort(key=lambda x: -x["ath"])
    return out


def trader_path(addr: str) -> Path:
    return ROOT / "traders" / f"{addr.lower()}.json"


def fetch_traders(universe):
    (ROOT / "traders").mkdir(parents=True, exist_ok=True)
    n = 0
    for i, t in enumerate(universe, 1):
        p = trader_path(t["address"])
        if p.exists() and p.stat().st_size > 20:
            n += 1
            continue
        d = gmgn(
            "token",
            "traders",
            "--chain",
            CHAIN,
            "--address",
            t["address"],
            "--tag",
            "fresh_wallet",
            "--limit",
            "100",
            "--order-by",
            "buy_volume_cur",
            "--direction",
            "desc",
        )
        time.sleep(SLEEP)
        p.write_text(json.dumps(d))
        n += 1
        if i % 25 == 0 or i == len(universe):
            err = " ERR" if d.get("_err") else ""
            log(f"traders {i}/{len(universe)}{err}")
    return n


def parse_fresh(d: dict):
    rows = []
    if not isinstance(d, dict) or d.get("_err"):
        return rows
    for w in d.get("list") or []:
        buy = fnum(w.get("buy_volume_cur")) or 0
        rows.append(
            {
                "wallet": w.get("address"),
                "buy": buy,
                "sell": fnum(w.get("sell_volume_cur")) or 0,
                "rp": fnum(w.get("realized_profit")) or 0,
                "up": fnum(w.get("unrealized_profit")) or 0,
                "txs": int(w.get("buy_tx_count_cur") or 0),
                "start": fnum(w.get("start_holding_at")),
                "is_new": bool(w.get("is_new")),
            }
        )
    return rows


def earliest(cands, key="start"):
    ok = [c for c in cands if c.get(key)]
    if not ok:
        return None
    return min(ok, key=lambda c: c[key])


def activity_path(wallet: str, token: str) -> Path:
    return ROOT / "activity" / f"{wallet.lower()}_{token.lower()}.json"


def fetch_activity(wallet: str, token: str):
    p = activity_path(wallet, token)
    if p.exists() and p.stat().st_size > 20:
        return json.loads(p.read_text())
    d = gmgn(
        "portfolio",
        "activity",
        "--chain",
        CHAIN,
        "--wallet",
        wallet,
        "--token",
        token,
        "--type",
        "buy",
        "--limit",
        "100",
    )
    time.sleep(SLEEP)
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(json.dumps(d))
    return d


def buys_from_activity(d: dict, token: str):
    acts = (d or {}).get("activities") or []
    out = []
    for a in acts:
        tok = ((a.get("token") or {}).get("address") or "").lower()
        if tok and tok != token.lower():
            continue
        out.append(
            {
                "ts": fnum(a.get("timestamp")),
                "usd": fnum(a.get("cost_usd") or a.get("buy_cost_usd")) or 0,
            }
        )
    out = [b for b in out if b["ts"]]
    out.sort(key=lambda x: x["ts"])
    return out


def t_cross(buys, floor: float):
    if not buys:
        return None, None, None
    cum = 0.0
    for i, b in enumerate(buys, 1):
        cum += b["usd"]
        if cum >= floor:
            return b["ts"], b["usd"], i
    return None, None, None


def resolve_fire(fresh, token: str, floor: float, do_activity: bool):
    ge = [w for w in fresh if w["buy"] >= floor]
    clip = earliest([w for w in ge if w["txs"] == 1])
    anyw = earliest(ge)
    if not anyw:
        return None
    fire_ts = anyw["start"]
    how = "listed-1tx" if anyw["txs"] == 1 else "listed-start"
    wallet = anyw
    if do_activity and anyw["wallet"] and anyw["txs"] != 1:
        d = fetch_activity(anyw["wallet"], token)
        buys = buys_from_activity(d, token)
        ts, usd, n = t_cross(buys, floor)
        first = buys[0]["usd"] if buys else None
        first_ts = buys[0]["ts"] if buys else None
        if ts:
            fire_ts = ts
            how = "first-clip" if (first or 0) >= floor else "scaled"
            if clip and clip["wallet"] != anyw["wallet"] and clip.get("start") and clip["start"] < ts:
                fire_ts = clip["start"]
                how = "other-1tx"
                wallet = clip
        return {
            "wallet": wallet["wallet"],
            "ts": fire_ts,
            "how": how,
            "buy": wallet["buy"],
            "txs": wallet["txs"],
            "rp": wallet["rp"],
            "is_new": wallet["is_new"],
            "n_ge": len(ge),
            "first_clip": first,
            "first_ts": first_ts,
            "n_buys_to_floor": n,
            "capped": len(fresh) >= 100,
        }
    if clip and anyw["txs"] != 1:
        # without activity, 1-tx is the conservative fire (no look-ahead on adds)
        return {
            "wallet": clip["wallet"],
            "ts": clip["start"],
            "how": "listed-1tx",
            "buy": clip["buy"],
            "txs": 1,
            "rp": clip["rp"],
            "is_new": clip["is_new"],
            "n_ge": len(ge),
            "capped": len(fresh) >= 100,
        }
    return {
        "wallet": anyw["wallet"],
        "ts": anyw["start"],
        "how": how,
        "buy": anyw["buy"],
        "txs": anyw["txs"],
        "rp": anyw["rp"],
        "is_new": anyw["is_new"],
        "n_ge": len(ge),
        "capped": len(fresh) >= 100,
    }


def build_fires(universe, do_activity: bool):
    (ROOT / "activity").mkdir(parents=True, exist_ok=True)
    fires = []
    for i, t in enumerate(universe, 1):
        raw = {}
        p = trader_path(t["address"])
        if p.exists():
            raw = json.loads(p.read_text())
        fresh = parse_fresh(raw)
        rec = {
            **{k: t[k] for k in ["address", "symbol", "name", "created", "age_d", "mc", "ath", "launchpad"]},
            "n_fresh": len(fresh),
            "n_250": sum(1 for w in fresh if w["buy"] >= 250),
            "n_1k": sum(1 for w in fresh if w["buy"] >= 1000),
            "fire_250": resolve_fire(fresh, t["address"], 250, do_activity),
            "fire_1k": resolve_fire(fresh, t["address"], 1000, do_activity),
        }
        fires.append(rec)
        if i % 20 == 0 or i == len(universe):
            log(f"fires {i}/{len(universe)} 1k={sum(1 for r in fires if r['fire_1k'])} 250={sum(1 for r in fires if r['fire_250'])}")
    (ROOT / "fires.json").write_text(json.dumps(fires))
    return fires


def parse_bars(d: dict):
    bars = []
    for b in (d or {}).get("list") or []:
        t = int(b["time"])
        if t > 10**12:
            t = t / 1000.0
        bars.append(
            {
                "t": t,
                "o": fnum(b["open"]),
                "c": fnum(b["close"]),
                "h": fnum(b["high"]),
                "l": fnum(b["low"]),
            }
        )
    bars.sort(key=lambda x: x["t"])
    return bars


def px_at(bars, ts):
    prev = None
    for b in bars:
        if b["t"] <= ts + 30:
            prev = b
        elif prev is None:
            return b
        else:
            return prev
    return prev


def extrema(bars, t0, t1):
    hi = lo = None
    for b in bars:
        if b["t"] < t0 - 1:
            continue
        if b["t"] > t1 + 1:
            break
        if hi is None or b["h"] > hi:
            hi = b["h"]
        if lo is None or b["l"] < lo:
            lo = b["l"]
    return hi, lo


def kline_file(addr: str, kind: str) -> Path:
    return ROOT / "klines" / f"{addr.lower()}_{kind}.json"


def fetch_kline(addr: str, kind: str, res: str, t0: int, t1: int):
    p = kline_file(addr, kind)
    if p.exists() and p.stat().st_size > 20:
        return json.loads(p.read_text())
    d = gmgn(
        "market",
        "kline",
        "--chain",
        CHAIN,
        "--address",
        addr,
        "--resolution",
        res,
        "--from",
        str(int(t0)),
        "--to",
        str(int(t1)),
    )
    time.sleep(SLEEP)
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(json.dumps(d))
    return d


def fwd_from_bars(m1, h1, fire_ts):
    bfire = px_at(m1, fire_ts) or px_at(h1, fire_ts)
    if not bfire or not bfire["c"]:
        return {}
    px = bfire["c"]

    def ret(dt, source, slack):
        b = px_at(source, fire_ts + dt)
        if not b or not b["c"]:
            return None
        if b["t"] < fire_ts + dt - slack:
            return None
        return b["c"] / px - 1

    hi1, lo1 = extrema(m1, fire_ts, fire_ts + 3600)
    hi24, lo24 = extrema(h1, fire_ts, fire_ts + 86400)
    return {
        "px_fire": px,
        "r_5m": ret(300, m1, 120),
        "r_15m": ret(900, m1, 180),
        "r_1h": ret(3600, m1, 300) if m1 else ret(3600, h1, 1800),
        "r_6h": ret(21600, h1, 3600),
        "r_24h": ret(86400, h1, 3600),
        "mfe_1h": (hi1 / px - 1) if hi1 else None,
        "mae_1h": (lo1 / px - 1) if lo1 else None,
        "mfe_24h": (hi24 / px - 1) if hi24 else None,
        "mae_24h": (lo24 / px - 1) if lo24 else None,
    }


def attach_klines(fires, floors=("fire_1k",)):
    by = {t["address"].lower(): dict(t) for t in fires}
    need = []
    for addr, t in by.items():
        for fl in floors:
            ev = t.get(fl)
            if ev and ev.get("ts"):
                need.append((addr, fl, dict(ev)))
    for i, (addr, fl, ev) in enumerate(need, 1):
        t = by[addr]
        ts = ev["ts"]
        tag = f"{fl}_{int(ts)}"
        m1 = parse_bars(
            fetch_kline(t["address"], f"{tag}_1m", "1m", int(ts - 600), int(ts + 5400))
        )
        created = t["created"]
        h1 = parse_bars(
            fetch_kline(
                t["address"],
                f"{int(created)}_1h",
                "1h",
                int(created - 60),
                int(created + 48 * 3600),
            )
        )
        ev.update(fwd_from_bars(m1, h1, ts))
        t[fl] = ev
        if i % 20 == 0 or i == len(need):
            log(f"klines {i}/{len(need)}")
    rows = list(by.values())
    (ROOT / "fires_fwd.json").write_text(json.dumps(rows))
    return rows


def ath_bucket(ath: float) -> str:
    if ath >= 1_000_000:
        return ">=$1M"
    if ath >= 200_000:
        return "$200k–1M"
    if ath >= 50_000:
        return "$50–200k"
    if ath >= 10_000:
        return "$10–50k"
    return "<$10k"


def med(xs):
    xs = [x for x in xs if x is not None]
    if not xs:
        return None
    xs = sorted(xs)
    return xs[len(xs) // 2]


def pct(x):
    if x is None:
        return "—"
    return f"{x * 100:+.0f}%"


def summarize(rows):
    lines = []

    def block(title, events):
        ev = [e for e in events if e]
        n = len(ev)
        lines.append(f"\n## {title}  n={n}")
        if not n:
            return
        early = [e for e in ev if (e.get("fire_h") is not None and e["fire_h"] <= 1)]
        late = [e for e in ev if (e.get("fire_h") is not None and e["fire_h"] > 1)]
        for col, lab in [
            ("r_5m", "+5m"),
            ("r_1h", "+1h"),
            ("r_6h", "+6h"),
            ("r_24h", "+24h"),
            ("mfe_1h", "best 1h"),
            ("mae_1h", "worst 1h"),
        ]:
            xs = [e.get(col) for e in ev]
            m = med(xs)
            k = sum(x is not None for x in xs)
            pos = sum(1 for x in xs if x is not None and x > 0)
            lines.append(f"  {lab:10} {pos}/{k} up  med={pct(m)}")
        if early:
            lines.append(
                f"  fire≤1h   n={len(early)}  1h med={pct(med([e.get('r_1h') for e in early]))}  24h med={pct(med([e.get('r_24h') for e in early]))}"
            )
        if late:
            lines.append(
                f"  fire>1h   n={len(late)}  1h med={pct(med([e.get('r_1h') for e in late]))}  24h med={pct(med([e.get('r_24h') for e in late]))}"
            )

        # by ATH of token (selection still in universe, not the event)
        by_b = {}
        for e in ev:
            b = e.get("ath_bucket") or "?"
            by_b.setdefault(b, []).append(e)
        order = ["<$10k", "$10–50k", "$50–200k", "$200k–1M", ">=$1M"]
        lines.append("  by token ATH:")
        for b in order:
            xs = by_b.get(b) or []
            if not xs:
                continue
            lines.append(
                f"    {b:12} n={len(xs):3}  1h {sum(1 for e in xs if (e.get('r_1h') or 0)>0)}/{sum(e.get('r_1h') is not None for e in xs)} up med={pct(med([e.get('r_1h') for e in xs]))}  24h med={pct(med([e.get('r_24h') for e in xs]))}"
            )

    ev250, ev1k = [], []
    for t in rows:
        bkt = ath_bucket(t.get("ath") or 0)
        for key, bucket in (("fire_250", ev250), ("fire_1k", ev1k)):
            ev = t.get(key)
            if not ev or not ev.get("ts"):
                continue
            e = dict(ev)
            e["symbol"] = t["symbol"]
            e["ath"] = t.get("ath") or 0
            e["mc"] = t.get("mc") or 0
            e["ath_bucket"] = bkt
            e["fire_h"] = (e["ts"] - t["created"]) / 3600 if t.get("created") else None
            bucket.append(e)

    n = len(rows)
    n1 = sum(1 for t in rows if t.get("fire_1k"))
    n2 = sum(1 for t in rows if t.get("fire_250"))
    lines.append(f"Universe: {n} Robinhood tokens, created ≤7.5d, GMGN trending∪trenches.")
    lines.append(f"Fresh $250 fire: {n2}/{n}.  Fresh $1k fire: {n1}/{n}.")
    from collections import Counter

    c = Counter(ath_bucket(t.get("ath") or 0) for t in rows)
    lines.append("ATH mix: " + ", ".join(f"{k} {v}" for k, v in c.items()))

    block("First fresh $1k — token return after fire", ev1k)
    block("First fresh $250 — token return after fire", ev250)

    # early $1k only, excluding >=$1M to see if edge is just winners
    not_winners = [e for e in ev1k if e.get("ath", 0) < 1_000_000]
    block("First $1k, tokens whose ATH stayed under $1M", not_winners)
    early_1k = [e for e in ev1k if e.get("fire_h") is not None and e["fire_h"] <= 1]
    block("First $1k fired in first hour after create", early_1k)

    text = "\n".join(lines) + "\n"
    (ROOT / "scoreboard.txt").write_text(text)
    (REPO_OUT / "scoreboard.txt").write_text(text)
    log(text)
    return text


def write_csv(rows):
    dest = Path(__file__).resolve().parents[1] / "out" / "rh_fresh_7d_fires.csv"
    dest.parent.mkdir(parents=True, exist_ok=True)
    fields = [
        "symbol",
        "address",
        "launchpad",
        "created_iso",
        "age_d",
        "ath",
        "mc_now",
        "ath_bucket",
        "n_fresh",
        "n_250",
        "n_1k",
        "fire_250_h",
        "fire_250_how",
        "fire_250_wallet",
        "r250_5m",
        "r250_1h",
        "r250_6h",
        "r250_24h",
        "mae250_1h",
        "fire_1k_h",
        "fire_1k_how",
        "fire_1k_wallet",
        "r1k_5m",
        "r1k_1h",
        "r1k_6h",
        "r1k_24h",
        "mae1k_1h",
        "mfe1k_1h",
        "mfe1k_24h",
    ]
    with dest.open("w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=fields)
        w.writeheader()
        for t in rows:
            e2, e1 = t.get("fire_250") or {}, t.get("fire_1k") or {}
            created = t.get("created")
            iso = (
                datetime.fromtimestamp(created, tz=timezone.utc).strftime("%Y-%m-%d %H:%M")
                if created
                else ""
            )
            w.writerow(
                {
                    "symbol": t.get("symbol"),
                    "address": t.get("address"),
                    "launchpad": t.get("launchpad"),
                    "created_iso": iso,
                    "age_d": round(t.get("age_d") or 0, 3),
                    "ath": round(t.get("ath") or 0),
                    "mc_now": round(t.get("mc") or 0),
                    "ath_bucket": ath_bucket(t.get("ath") or 0),
                    "n_fresh": t.get("n_fresh"),
                    "n_250": t.get("n_250"),
                    "n_1k": t.get("n_1k"),
                    "fire_250_h": round((e2["ts"] - created) / 3600, 3) if e2.get("ts") and created else "",
                    "fire_250_how": e2.get("how") or "",
                    "fire_250_wallet": e2.get("wallet") or "",
                    "r250_5m": e2.get("r_5m"),
                    "r250_1h": e2.get("r_1h"),
                    "r250_6h": e2.get("r_6h"),
                    "r250_24h": e2.get("r_24h"),
                    "mae250_1h": e2.get("mae_1h"),
                    "fire_1k_h": round((e1["ts"] - created) / 3600, 3) if e1.get("ts") and created else "",
                    "fire_1k_how": e1.get("how") or "",
                    "fire_1k_wallet": e1.get("wallet") or "",
                    "r1k_5m": e1.get("r_5m"),
                    "r1k_1h": e1.get("r_1h"),
                    "r1k_6h": e1.get("r_6h"),
                    "r1k_24h": e1.get("r_24h"),
                    "mae1k_1h": e1.get("mae_1h"),
                    "mfe1k_1h": e1.get("mfe_1h"),
                    "mfe1k_24h": e1.get("mfe_24h"),
                }
            )
    log(f"csv {dest}")
    return dest


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--phase", choices=["traders", "fires", "klines", "score", "all"], default="all")
    ap.add_argument("--no-activity", action="store_true")
    ap.add_argument("--kline-floors", default="fire_1k", help="comma: fire_1k,fire_250")
    args = ap.parse_args()
    universe = load_universe()
    log(f"universe {len(universe)}")
    phase = args.phase
    if phase in ("traders", "all"):
        fetch_traders(universe)
    if phase in ("fires", "all"):
        build_fires(universe, do_activity=not args.no_activity)
    if phase in ("klines", "all"):
        fires = json.loads((ROOT / "fires.json").read_text())
        floors = tuple(x.strip() for x in args.kline_floors.split(",") if x.strip())
        attach_klines(fires, floors=floors)
    if phase in ("score", "all"):
        src = ROOT / "fires_fwd.json"
        if not src.exists():
            src = ROOT / "fires.json"
        rows = json.loads(src.read_text())
        write_csv(rows)
        summarize(rows)


if __name__ == "__main__":
    main()
