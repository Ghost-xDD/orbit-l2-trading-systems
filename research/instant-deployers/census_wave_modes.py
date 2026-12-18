#!/usr/bin/env python3
"""Full-book 30s kline census after every paired fat EIS.

Leaders: leftover-follow C75F9 (22) + industrial f4d15 (65) / 2b9d16 (87) / f1d247 (46).
Resume-safe caches under out/swarm-after/.
Does not arm, retune, or deploy.
"""
from __future__ import annotations

import json
import subprocess
import time
import urllib.request
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out" / "swarm-after"
OUT.mkdir(parents=True, exist_ok=True)
CACHE_TX = OUT / "tx_cache"
CACHE_KL = OUT / "klines_all"
CACHE_TX.mkdir(exist_ok=True)
CACHE_KL.mkdir(exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
GMGN = Path.home() / ".nvm/versions/node/v20.19.3/bin/gmgn-cli"

LEADERS = {
    "f4d15": "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d",
    "2b9d16": "0x2b9d165a8b126690ef59390bee41ee44d8043b7e",
    "f1d247": "0xf1d2479f96da5c77c3aae78a0d05f6e668e64e4b",
    "C75F9": "0xc75f9de181e6cb4bd89aa657f28141364309d013",
}
SEGMENT = {
    "C75F9": "leftover-follow",
    "f4d15": "industrial",
    "2b9d16": "industrial",
    "f1d247": "industrial",
}


def http_bs(path: str):
    last = None
    for i in range(4):
        try:
            req = urllib.request.Request(
                f"{BLOCKSCOUT}{path}",
                headers={"User-Agent": "wave-census", "Accept": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=25) as r:
                return json.loads(r.read())
        except Exception as e:
            last = e
            time.sleep(1.2 * (i + 1))
    raise last


def parse_ts(s: str) -> datetime:
    return datetime.fromisoformat(s.replace("Z", "+00:00"))


def load_pairs() -> list[dict]:
    rows = []
    holds = json.loads((HERE / "out/pulse-validate/holds.json").read_text())
    for r in holds:
        rows.append(
            {
                "who": r["who"],
                "segment": SEGMENT[r["who"]],
                "hold_s": r["hold_s"],
                "buy_ts": r["buy_ts"],
                "sell_ts": r.get("sell_ts"),
                "buy_eth": r["buy_eth"],
                "buy_hash": r["buy_hash"],
            }
        )
    extra = json.loads((HERE / "out/pulse-validate/f1_c75.json").read_text())
    for who in ("f1d247", "C75F9"):
        for r in extra[who]["holds"]:
            rows.append(
                {
                    "who": who,
                    "segment": SEGMENT[who],
                    "hold_s": r["hold_s"],
                    "buy_ts": r["buy_ts"],
                    "sell_ts": r.get("sell_ts"),
                    "buy_eth": r["buy_eth"],
                    "buy_hash": r["buy_hash"],
                }
            )
    # de-dupe by buy_hash
    seen = set()
    out = []
    for r in rows:
        h = (r["buy_hash"] or "").lower()
        if not h or h in seen:
            continue
        seen.add(h)
        out.append(r)
    return out


def resolve_token(row: dict) -> str | None:
    h = row["buy_hash"].lower()
    cache = CACHE_TX / f"{h}.json"
    if cache.exists():
        d = json.loads(cache.read_text())
        return d.get("token")
    leader = LEADERS[row["who"]]
    tx = http_bs(f"/transactions/{h}")
    dec = tx.get("decoded_input") or {}
    params = (dec.get("parameters") or [{}])[0].get("value") or []
    skip = {WETH, CAF, leader}
    token = None
    for a in params:
        if isinstance(a, str) and a.startswith("0x") and len(a) == 42 and a.lower() not in skip:
            token = a.lower()
            break
    cache.write_text(
        json.dumps({"token": token, "ts": tx.get("timestamp"), "value": tx.get("value")})
    )
    time.sleep(0.12)
    return token


def fetch_kline(token: str, buy_ts: str, hold_s: float) -> list[dict]:
    t0 = int(parse_ts(buy_ts).timestamp())
    span = min(int(hold_s) + 150, 1500)
    key = CACHE_KL / f"{token}_{t0}.json"
    if key.exists():
        return json.loads(key.read_text()).get("list") or []
    frm, to = t0 - 45, t0 + span
    r = subprocess.run(
        [
            str(GMGN),
            "market",
            "kline",
            "--chain",
            "robinhood",
            "--address",
            token,
            "--resolution",
            "30s",
            "--from",
            str(frm),
            "--to",
            str(to),
            "--raw",
        ],
        capture_output=True,
        text=True,
        timeout=40,
    )
    try:
        data = json.loads(r.stdout or "{}")
    except json.JSONDecodeError:
        data = {"list": [], "err": (r.stdout or r.stderr or "")[:200]}
    key.write_text(json.dumps(data))
    time.sleep(0.2)
    return data.get("list") or []


def analyze(row: dict, token: str, candles: list[dict]) -> dict:
    t0 = parse_ts(row["buy_ts"]).timestamp()
    recs = []
    for x in candles:
        t = int(x["time"]) / 1000
        o, c = float(x["open"]), float(x["close"])
        recs.append(
            {
                "dt": t - t0,
                "o": o,
                "c": c,
                "h": float(x.get("high") or c),
                "v": float(x.get("volume") or 0),
            }
        )
    slam = None
    for r in recs:
        if -40 <= r["dt"] <= 20 and r["v"] >= 2000:
            if slam is None or r["v"] > slam["v"]:
                slam = r
    if slam is None and recs:
        slam = max(recs[:3], key=lambda r: r["v"])
    entry = slam["c"] if slam else None
    post = [r for r in recs if slam is None or r["dt"] > slam["dt"] + 1]
    dump_i = None
    for i, r in enumerate(post):
        if entry and r["c"] <= entry * 0.3:
            dump_i = i
            break
        if r["v"] >= 3000 and r["c"] < r["o"] * 0.4:
            dump_i = i
            break
    live = post[:dump_i] if dump_i is not None else post

    def px_at(secs: float):
        cand = [r for r in post if r["dt"] <= secs]
        return cand[-1]["c"] if cand else None

    def high_by(secs: float):
        cand = [r for r in post if r["dt"] <= secs]
        if not cand or not entry:
            return None
        return max(r["h"] for r in cand)

    def first_hit(pct: float):
        if not entry:
            return None
        tgt = entry * (1 + pct / 100)
        for r in post:
            if r["h"] >= tgt or r["c"] >= tgt:
                return r["dt"]
        return None

    first = post[0] if post else None
    peak = max((r["h"] for r in live), default=None) if live else None
    dump_dt = post[dump_i]["dt"] if dump_i is not None else None
    first30_pct = None
    if entry and first:
        first30_pct = (first["c"] / entry - 1) * 100
    high30 = high_by(35)
    high30_pct = (high30 / entry - 1) * 100 if entry and high30 else None
    second = post[1] if len(post) > 1 else None

    return {
        **row,
        "token": token,
        "n_candles": len(recs),
        "entry": entry,
        "slam_vol": slam["v"] if slam else None,
        "first30_pct": first30_pct,
        "first30_vol": first["v"] if first else None,
        "high30_pct": high30_pct,
        "second30_vol": second["v"] if second else None,
        "second30_pct": ((second["c"] / entry - 1) * 100) if entry and second else None,
        "t_plus18": first_hit(18),
        "t_plus40": first_hit(40),
        "t_plus80": first_hit(80),
        "peak_live_pct": ((peak / entry - 1) * 100) if entry and peak else None,
        "dump_s": dump_dt,
        "live_n": len(live),
        "live_avg_vol": (sum(r["v"] for r in live) / len(live)) if live else None,
        "dead_open_30": bool(high30_pct is not None and high30_pct < 3),
        "second_bid": bool(second and second["v"] >= 300),
        "abortish": bool(row["hold_s"] < 45 or (dump_dt is not None and dump_dt < 45)),
        "popdump": bool(45 <= row["hold_s"] < 90),
    }


def classify(a: dict) -> str:
    if a.get("n_candles", 0) < 2 or a.get("entry") is None:
        return "no_kline"
    if a["hold_s"] < 45:
        return "abort"
    if a["hold_s"] < 90 and (a.get("peak_live_pct") or 0) < 15:
        return "scratch"
    if a["hold_s"] < 90:
        return "popdump"
    if a.get("dead_open_30") and (a.get("t_plus18") or 9999) < 180:
        return "late_wake"
    if a.get("t_plus18") is None and a["hold_s"] >= 90:
        return "grind_no_tp1"
    return "runner"


def main():
    pairs = load_pairs()
    print(f"pairs {len(pairs)} {Counter(r['who'] for r in pairs)}", flush=True)
    analyzed = []
    done_hashes = set()
    prev = OUT / "wave_census.json"
    if prev.exists():
        old = json.loads(prev.read_text()).get("rows") or []
        for r in old:
            h = (r.get("buy_hash") or "").lower()
            if h and r.get("tape") not in {None, "error"}:
                analyzed.append(r)
                done_hashes.add(h)
        print(f"resume {len(analyzed)} already good", flush=True)

    def dump():
        path = OUT / "wave_census.json"
        path.write_text(
            json.dumps(
                {
                    "generated": datetime.now(timezone.utc).isoformat(),
                    "n": len(analyzed),
                    "rows": analyzed,
                }
            )
        )
        return path

    for i, row in enumerate(pairs, 1):
        h = (row["buy_hash"] or "").lower()
        if h in done_hashes:
            continue
        try:
            token = resolve_token(row)
            if not token:
                analyzed.append({**row, "token": None, "tape": "no_token"})
                print(f"  {i}/{len(pairs)} {row['who']} no token", flush=True)
                continue
            candles = fetch_kline(token, row["buy_ts"], row["hold_s"])
            a = analyze(row, token, candles)
            a["tape"] = classify(a)
            analyzed.append(a)
            done_hashes.add(h)
            if i % 10 == 0 or i == len(pairs):
                dump()
                print(f"  {i}/{len(pairs)} {row['who']} {a['tape']} hold={row['hold_s']:.0f}", flush=True)
        except Exception as e:
            analyzed.append({**row, "tape": "error", "error": str(e)})
            print(f"  {i}/{len(pairs)} ERR {e}", flush=True)
            time.sleep(1.5)

    path = dump()
    print(f"wrote {path}", flush=True)

    # compact scoreboard
    by = defaultdict(list)
    for a in analyzed:
        by[a["who"]].append(a)
    print("\n=== tapes ===", flush=True)
    for who, rs in by.items():
        print(who, dict(Counter(r.get("tape") for r in rs)), "n", len(rs), flush=True)


if __name__ == "__main__":
    main()
