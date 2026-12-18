#!/usr/bin/env python3
"""Robinhood grinders: repeat profitable traders on tokens that reached $100k.

Discovery is token-first, not the smart-money wallet tag.
  1. Trending 1h / 6h / 24h, historical high >= $100k, bundler rate <= 15%
     when the field is present.
  2. Top 100 traders by profit on each token. A row counts only when profit
     is positive and the wallet is not tagged bundler, sniper, rat, dev,
     dex bot, or sandwich bot on that row.
  3. Keep wallets on 4 or more of those tokens.
  4. portfolio stats 7d and 30d.
  5. Closed-session hold time from activity, only for stats survivors.

Caches every response under this directory so a rerun resumes.
"""
import json
import re
import statistics
import subprocess
import time
from collections import defaultdict
from datetime import datetime, timezone
from html import escape
from pathlib import Path

HERE = Path(__file__).resolve().parent
CHAIN = "robinhood"
MIN_ATH = 100_000
MAX_BUNDLER = 0.15
MIN_TOKENS = 4
INTERVALS = ("1h", "6h", "24h")
MIN_INTERVAL_S = 0.9
DROP_TAGS = {"bundler", "sniper", "rat_trader", "dev", "dex_bot", "sandwich_bot"}
FLEET_PREFIXES = ("0x4337", "0xd71212", "0xd71312", "0x000000")
BIRDEYE = {
    "1k65": HERE.parents[1] / "birdeye" / "rh_7d_1k_wr65.html",
    "5k50": HERE.parents[1] / "birdeye" / "rh_7d_smart.html",
}
HTML_OUT = HERE.parents[1] / "birdeye" / "rh_gmgn_100k.html"

TOKENS = HERE / "tokens.json"
TRADERS = HERE / "traders"
STATS = HERE / "stats"
ACTIVITY = HERE / "activity"
LOG = HERE / "progress.txt"


def say(msg):
    line = datetime.now().strftime("%H:%M:%S") + " " + msg
    print(line, flush=True)
    with LOG.open("a") as f:
        f.write(line + "\n")


def nap_for(err):
    m = re.search(r"resets at (\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2})", err)
    if m:
        reset = datetime.strptime(m.group(1), "%Y-%m-%d %H:%M:%S")
        return max(5, (reset - datetime.now()).total_seconds() + 8)
    m = re.search(r"~(\d+)s remaining", err)
    if m:
        return int(m.group(1)) + 5
    return 60


def cli(args, timeout=60, tries=6):
    last = ""
    for attempt in range(tries):
        try:
            p = subprocess.run(
                ["gmgn-cli", *args, "--raw"],
                capture_output=True, text=True, timeout=timeout,
            )
        except subprocess.TimeoutExpired:
            last = "timeout"
            time.sleep(3)
            continue
        out = (p.stdout or "").strip()
        err = ((p.stderr or "") + "\n" + out)[-500:]
        if p.returncode == 0 and out.startswith(("{", "[")):
            time.sleep(MIN_INTERVAL_S)
            return json.loads(out)
        last = err.replace("\n", " ")
        if "429" in err or "RATE_LIMIT" in err:
            delay = nap_for(err)
            say(f"rate limit, sleeping {int(delay)}s")
            time.sleep(delay)
            continue
        time.sleep(MIN_INTERVAL_S)
        if attempt == tries - 1:
            break
    say("FAIL " + " ".join(args[:6]) + " " + last[:180])
    return None


def load_json(path):
    if path.exists() and path.stat().st_size > 20:
        return json.loads(path.read_text())
    return None


def save_json(path, obj):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj))


def birdeye_sets():
    out = {}
    for name, path in BIRDEYE.items():
        text = path.read_text() if path.exists() else ""
        out[name] = {a.lower() for a in re.findall(r"0x[a-fA-F0-9]{40}", text)}
    return out


def fleet(addr):
    a = (addr or "").lower()
    return any(a.startswith(p) for p in FLEET_PREFIXES)


def num(x, default=0.0):
    try:
        return float(x)
    except (TypeError, ValueError):
        return default


def fetch_tokens():
    cached = load_json(TOKENS)
    if cached:
        say(f"tokens cache {len(cached)}")
        return cached
    seen = {}
    for iv in INTERVALS:
        d = cli([
            "market", "trending", "--chain", CHAIN, "--interval", iv,
            "--order-by", "volume", "--direction", "desc", "--limit", "100",
        ])
        rank = ((d or {}).get("data") or {}).get("rank") or []
        say(f"trending {iv} {len(rank)}")
        for t in rank:
            addr = (t.get("address") or "").lower()
            ath = num(t.get("history_highest_market_cap"))
            if not addr or ath < MIN_ATH:
                continue
            br = t.get("bundler_rate")
            if br is not None and br != "" and num(br) > MAX_BUNDLER:
                continue
            prev = seen.get(addr)
            row = {
                "address": addr,
                "symbol": t.get("symbol") or "",
                "ath": ath,
                "volume": num(t.get("volume")),
                "bundler_rate": num(br) if br not in (None, "") else None,
                "intervals": [iv],
            }
            if prev:
                prev["intervals"] = sorted(set(prev["intervals"] + [iv]))
                if ath > prev["ath"]:
                    prev["ath"] = ath
                    prev["symbol"] = row["symbol"] or prev["symbol"]
            else:
                seen[addr] = row
    tokens = sorted(seen.values(), key=lambda r: -r["ath"])
    save_json(TOKENS, tokens)
    say(f"tokens kept {len(tokens)}")
    return tokens


def row_tags(row):
    tags = set()
    for key in ("tags", "maker_token_tags"):
        val = row.get(key) or []
        if isinstance(val, str):
            val = [val]
        for t in val:
            if isinstance(t, str):
                tags.add(t)
    v2 = row.get("wallet_tag_v2")
    if isinstance(v2, dict):
        tags.update(k for k, on in v2.items() if on)
    elif isinstance(v2, list):
        tags.update(t for t in v2 if isinstance(t, str))
    return tags


def fetch_traders(tokens):
    TRADERS.mkdir(parents=True, exist_ok=True)
    hits = defaultdict(lambda: {"tokens": {}, "name": "", "tags": set()})
    for i, t in enumerate(tokens, 1):
        path = TRADERS / f"{t['address']}.json"
        d = load_json(path)
        if d is None:
            d = cli([
                "token", "traders", "--chain", CHAIN, "--address", t["address"],
                "--order-by", "profit", "--direction", "desc", "--limit", "100",
            ])
            if d is None:
                continue
            save_json(path, d)
        rows = d.get("list") or (d.get("data") or {}).get("list") or []
        if i % 25 == 0 or i == len(tokens):
            say(f"traders {i}/{len(tokens)}")
        for row in rows:
            if num(row.get("profit")) <= 0:
                continue
            addr = (row.get("address") or "").lower()
            if not addr or fleet(addr):
                continue
            tags = row_tags(row)
            if tags & DROP_TAGS:
                continue
            slot = hits[addr]
            slot["tokens"][t["address"]] = {
                "symbol": t["symbol"],
                "ath": t["ath"],
                "profit": num(row.get("profit")),
            }
            if row.get("name") or row.get("twitter_username"):
                slot["name"] = row.get("twitter_username") or row.get("name") or slot["name"]
            slot["tags"] |= tags
    out = []
    for addr, slot in hits.items():
        n = len(slot["tokens"])
        if n < MIN_TOKENS:
            continue
        out.append({
            "address": addr,
            "name": slot["name"],
            "n_tokens": n,
            "tags": sorted(slot["tags"]),
            "profit_sum": sum(x["profit"] for x in slot["tokens"].values()),
            "tokens": [
                {"address": a, **v}
                for a, v in sorted(slot["tokens"].items(), key=lambda kv: -kv[1]["profit"])
            ],
        })
    out.sort(key=lambda r: (-r["n_tokens"], -r["profit_sum"]))
    save_json(HERE / "repeaters.json", out)
    hist = defaultdict(int)
    for slot in hits.values():
        hist[len(slot["tokens"])] += 1
    say("token-count hist " + " ".join(f"{k}:{hist[k]}" for k in sorted(hist) if k >= 2))
    say(f"repeaters >={MIN_TOKENS} {len(out)} of {len(hits)} profitable wallets")
    return out


def gpath(blob, *keys, default=0.0):
    cur = blob or {}
    for k in keys:
        if not isinstance(cur, dict):
            return default
        cur = cur.get(k)
        if cur is None:
            return default
    return cur


def fetch_stats(wallet, period):
    path = STATS / f"{wallet}_{period}.json"
    d = load_json(path)
    if d is not None:
        return d
    d = cli([
        "portfolio", "stats", "--chain", CHAIN, "--wallet", wallet, "--period", period,
    ])
    if d is None:
        return None
    save_json(path, d)
    return d


def screen_row(rep):
    s7 = fetch_stats(rep["address"], "7d")
    s30 = fetch_stats(rep["address"], "30d")
    if not s7 or not s30:
        return None, "no_stats"

    def side(s):
        pnl = s.get("pnl_stat") or {}
        tokens = num(pnl.get("token_num"))
        bought = num(s.get("bought_cost"))
        profit = num(s.get("realized_profit"))
        winners = num(pnl.get("pnl_0x_2x_num")) + num(pnl.get("pnl_2x_5x_num")) + num(pnl.get("pnl_gt_5x_num"))
        band = num(pnl.get("pnl_0x_2x_num")) + num(pnl.get("pnl_2x_5x_num"))
        rug = num(pnl.get("pnl_lt_nd5_num"))
        return {
            "profit": profit,
            "roi": num(s.get("realized_profit_pnl")),
            "wr": num(pnl.get("winrate")),
            "tokens": tokens,
            "buys": num(s.get("buy")),
            "sells": num(s.get("sell")),
            "bought": bought,
            "rug": (rug / tokens) if tokens else 1,
            "band": band,
            "winners": winners,
            "gt5": num(pnl.get("pnl_gt_5x_num")),
            "last": num(s.get("last_timestamp")),
            "tags": (s.get("common") or {}).get("tags") or [],
            "name": (s.get("common") or {}).get("twitter_username")
                    or (s.get("common") or {}).get("name") or "",
        }

    a, b = side(s7), side(s30)
    reasons = []
    common_tags = {t for t in (a["tags"] + b["tags"]) if isinstance(t, str)}
    if common_tags & DROP_TAGS:
        reasons.append("tag")
    if a["profit"] <= 0 or b["profit"] <= 0:
        reasons.append("red")
    if a["wr"] < 0.50 or b["wr"] < 0.50:
        reasons.append("wr")
    if b["profit"] <= 0 or a["profit"] >= 0.85 * b["profit"]:
        reasons.append("one_week")
    if a["bought"] <= 0 or a["profit"] > a["bought"] or b["bought"] <= 0 or b["profit"] > b["bought"]:
        reasons.append("profit_gt_bought")
    if a["rug"] > 0.15 or b["rug"] > 0.15:
        reasons.append("rug")
    if a["band"] < 3 or b["band"] < 3:
        reasons.append("band")
    if a["tokens"] <= 0 or a["winners"] < 0.5 * a["tokens"] or b["winners"] < 0.5 * b["tokens"]:
        reasons.append("win_share")
    if not (4 <= a["tokens"] <= 80) or b["tokens"] > 200 or b["tokens"] < 4:
        reasons.append("token_n")
    if a["last"] < time.time() - 72 * 3600:
        reasons.append("stale")
    row = {
        **rep,
        "name": a["name"] or b["name"] or rep["name"],
        "tags": sorted(set(rep["tags"]) | common_tags),
        "d7": a,
        "d30": b,
        "reasons": reasons,
    }
    return row, ("pass" if not reasons else ",".join(reasons))


def fetch_activity(wallet, pages=10):
    path = ACTIVITY / f"{wallet}.json"
    cached = load_json(path)
    if cached is not None:
        return cached
    acts, cursor = [], None
    for _ in range(pages):
        args = [
            "portfolio", "activity", "--chain", CHAIN, "--wallet", wallet,
            "--type", "buy", "--type", "sell", "--limit", "20",
        ]
        if cursor:
            args += ["--cursor", cursor]
        d = cli(args)
        if not d:
            break
        page = d.get("activities") or []
        if not page:
            break
        acts.extend(page)
        cursor = d.get("next")
        if not cursor:
            break
    save_json(path, acts)
    return acts


def reconstruct(acts):
    by_token = defaultdict(list)
    for a in acts:
        tok = ((a.get("token") or {}).get("address") or "").lower()
        if tok:
            by_token[tok].append(a)
    sessions, n_open = [], 0
    for tok, evs in by_token.items():
        evs.sort(key=lambda e: e.get("timestamp") or 0)
        cur = None
        for e in evs:
            kind = e.get("event_type")
            ts = num(e.get("timestamp"))
            if kind == "buy":
                if cur is None:
                    cur = {"open_ts": ts}
            elif kind == "sell" and cur is not None:
                if int(e.get("is_open_or_close") or 0) == 1:
                    sessions.append(max(0, ts - cur["open_ts"]))
                    cur = None
        if cur is not None:
            n_open += 1
    return sessions, n_open


def hold_screen(row):
    acts = fetch_activity(row["address"])
    holds, n_open = reconstruct(acts)
    holds.sort()
    n = len(holds)
    med = statistics.median(holds) if holds else None
    le60 = (sum(1 for h in holds if h <= 60) / n) if n else None
    reasons = []
    if n < 4:
        reasons.append("few_sessions")
    if med is None or med < 180:
        reasons.append("hold_short")
    if med is not None and med > 12 * 3600:
        reasons.append("hold_long")
    if le60 is not None and le60 > 0.25:
        reasons.append("scalp_share")
    row["hold"] = {
        "n": n,
        "n_open": n_open,
        "med_s": med,
        "le60": le60,
        "events": len(acts),
        "reasons": reasons,
    }
    return not reasons


def fmt_usd(x):
    n = num(x)
    sign = "-" if n < 0 else ""
    return f"{sign}${abs(n):,.0f}"


def fmt_pct(x):
    return f"{100 * num(x):.1f}%"


def fmt_hold(s):
    if s is None:
        return ""
    s = int(s)
    if s < 3600:
        return f"{s // 60}m {s % 60}s"
    return f"{s / 3600:.1f}h"


def fmt_ts(ts):
    if not ts:
        return ""
    return datetime.fromtimestamp(ts, tz=timezone.utc).strftime("%Y-%m-%d %H:%M")


def write_html(passed, hold_fail, meta):
    def tr(r, hold=True):
        d7, d30 = r["d7"], r["d30"]
        sheets = []
        if r.get("on_1k65"):
            sheets.append("1k/65")
        if r.get("on_5k50"):
            sheets.append("5k/50")
        sheet = " ".join(sheets)
        h = r.get("hold") or {}
        hold_cell = ""
        if hold and h:
            le = "" if h.get("le60") is None else fmt_pct(h["le60"])
            hold_cell = (
                f"<td>{fmt_hold(h.get('med_s'))}</td><td>{le}</td>"
                f"<td>{h.get('n')}</td><td>{h.get('n_open')}</td>"
            )
        syms = ", ".join(t["symbol"] or t["address"][:8] for t in r["tokens"][:8])
        return (
            "<tr>"
            f"<td><a href=\"https://gmgn.ai/robinhood/address/{r['address']}\" target=\"_blank\" rel=\"noreferrer\">{r['address']}</a></td>"
            f"<td>{escape(r.get('name') or '')}</td>"
            f"<td>{r['n_tokens']}</td>"
            f"<td>{fmt_usd(d7['profit'])}</td><td>{fmt_pct(d7['roi'])}</td><td>{fmt_pct(d7['wr'])}</td><td>{int(d7['tokens'])}</td>"
            f"<td>{fmt_usd(d30['profit'])}</td><td>{fmt_pct(d30['roi'])}</td><td>{fmt_pct(d30['wr'])}</td><td>{int(d30['tokens'])}</td>"
            f"<td>{fmt_pct(d7['rug'])}</td><td>{int(d7['band'])}</td>"
            f"{hold_cell}"
            f"<td>{escape(sheet)}</td>"
            f"<td>{fmt_ts(d7['last'])}</td>"
            f"<td>{escape(syms)}</td>"
            "</tr>"
        )

    hold_head = "<th>Med hold</th><th>≤60s</th><th>Sessions</th><th>Open</th>" if passed or hold_fail else ""
    # hold columns only on the first table; second table includes them too when present
    def table(rows):
        body = "\n".join(tr(r) for r in rows) or "<tr><td colspan=\"20\">none</td></tr>"
        return f"""<table>
<thead><tr>
<th>Wallet</th><th>Name</th><th>Tokens hit</th>
<th>7d profit</th><th>7d ROI</th><th>7d WR</th><th>7d tokens</th>
<th>30d profit</th><th>30d ROI</th><th>30d WR</th><th>30d tokens</th>
<th>7d rug</th><th>7d 0–5x</th>
<th>Med hold</th><th>≤60s</th><th>Sessions</th><th>Open</th>
<th>Birdeye</th><th>Last trade</th><th>Symbols</th>
</tr></thead>
<tbody>
{body}
</tbody></table>"""

    html = f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Robinhood GMGN 100k repeat traders</title>
<style>
  body {{ font: 14px/1.45 ui-sans-serif, system-ui, sans-serif; margin: 24px; color: #111; max-width: 1480px; }}
  h1 {{ font-size: 20px; margin: 0 0 8px; }}
  h2 {{ font-size: 16px; margin: 22px 0 8px; }}
  p {{ margin: 0 0 10px; color: #333; }}
  table {{ border-collapse: collapse; width: 100%; margin-top: 8px; }}
  th, td {{ text-align: left; padding: 6px 8px; border-bottom: 1px solid #e5e5e5; white-space: nowrap; }}
  th {{ font-size: 12px; color: #555; }}
  td:nth-child(n+3), th:nth-child(n+3) {{ text-align: right; }}
  td:first-child, th:first-child, td:nth-child(2), th:nth-child(2), td:last-child, th:last-child {{ text-align: left; }}
  a {{ color: #0b57d0; text-decoration: none; font-family: ui-monospace, monospace; font-size: 12px; }}
  a:hover {{ text-decoration: underline; }}
</style>
</head>
<body>
<h1>Robinhood repeat traders on $100k tokens</h1>
<p>{meta}</p>
<p>Trending 1h, 6h, and 24h, historical high at least $100k, bundler rate at most 15% when GMGN reports it. Top 100 traders by profit on each token. A wallet stays when it is profitable on at least 4 of those tokens and the row is not tagged bundler, sniper, rat trader, dev, dex bot, or sandwich bot. Stats: both 7d and 30d net green, win rate at least 50% in both, 7d profit under 85% of 30d profit, realized profit at most the amount bought, rug share at most 15%, at least 3 closes in the 0–5x bands, winners at least half of tokens, 7d token count 4–80, 30d token count at most 200, last trade inside 72h. Hold time is reconstructed from closed sessions (full close flag), and passes when at least 4 closes are in the sample, the median is from 3 minutes to 12 hours, and at most a quarter of those closes are 60 seconds or less.</p>
<h2>Passed stats and hold ({len(passed)})</h2>
{table(passed)}
<h2>Passed stats, failed hold ({len(hold_fail)})</h2>
{table(hold_fail)}
</body>
</html>
"""
    HTML_OUT.write_text(html)
    say(f"html {HTML_OUT} pass {len(passed)} hold_fail {len(hold_fail)}")


def main():
    HERE.mkdir(parents=True, exist_ok=True)
    known = birdeye_sets()
    tokens = fetch_tokens()
    reps = fetch_traders(tokens)
    screened, reasons = [], defaultdict(int)
    for i, rep in enumerate(reps, 1):
        row, why = screen_row(rep)
        reasons[why] += 1
        if row and why == "pass":
            row["on_1k65"] = row["address"] in known["1k65"]
            row["on_5k50"] = row["address"] in known["5k50"]
            screened.append(row)
        if i % 20 == 0 or i == len(reps):
            say(f"stats {i}/{len(reps)} pass {len(screened)}")
    say("reject " + " ".join(f"{k}:{v}" for k, v in sorted(reasons.items(), key=lambda kv: -kv[1])))
    passed, hold_fail = [], []
    for i, row in enumerate(screened, 1):
        ok = hold_screen(row)
        (passed if ok else hold_fail).append(row)
        say(f"hold {i}/{len(screened)} {row['address'][:10]} {'pass' if ok else row['hold']['reasons']}")
    passed.sort(key=lambda r: -r["d30"]["profit"])
    hold_fail.sort(key=lambda r: -r["d30"]["profit"])
    save_json(HERE / "passed.json", passed)
    save_json(HERE / "hold_fail.json", hold_fail)
    meta = (
        f"{len(tokens)} tokens with a historical high of at least $100k. "
        f"{len(reps)} wallets profitable on at least {MIN_TOKENS} of them. "
        f"{len(screened)} passed the 7d and 30d stats screen. "
        f"{len(passed)} also passed hold time."
    )
    write_html(passed, hold_fail, meta)
    say("done " + meta)


if __name__ == "__main__":
    main()
