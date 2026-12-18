#!/usr/bin/env python3
"""Profile dormant-pump leader 0xf208… and its a37e funder."""
from __future__ import annotations

import json
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
OUT.mkdir(parents=True, exist_ok=True)
ROSTER = HERE.parent / "cluster-watch" / "roster.json"

WALLET = "0xf2081e1d5e657d63f913f2dfea597a348d4ac239"
FUNDER = "0xa37e33748b54a8bf6b2cbd15f81cf6041c9e7e43"
SEED_E1AC = "0xe1ac2d5200333b9b01602726d3172832aaaaaa8a"
BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-dormant-pump/1.0"


def log(msg: str) -> None:
    print(msg, flush=True)


def cli(*args, tries: int = 4):
    last = None
    for i in range(tries):
        try:
            p = subprocess.run(
                ["gmgn-cli", *args, "--raw"],
                capture_output=True,
                text=True,
                timeout=45,
            )
            if p.returncode != 0:
                last = p.stderr or p.stdout
                time.sleep(2 + i)
                continue
            return json.loads(p.stdout)
        except Exception as e:
            last = e
            time.sleep(2 + i)
    raise RuntimeError(last)


def http_json(url: str, retries: int = 6):
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                url, headers={"User-Agent": UA, "Accept": "application/json"}
            )
            with urllib.request.urlopen(req, timeout=45) as resp:
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            last = e
            time.sleep(float(e.headers.get("Retry-After") or (1.2 * (i + 1))))
        except Exception as e:
            last = e
            time.sleep(0.4 * (i + 1))
    raise RuntimeError(f"HTTP {url}: {last}")


def paginate_activity(wallet: str, kind: str, max_pages: int = 10) -> list[dict]:
    acts = []
    cursor = None
    for n in range(max_pages):
        args = [
            "portfolio",
            "activity",
            "--chain",
            "robinhood",
            "--wallet",
            wallet,
            "--type",
            kind,
            "--limit",
            "20",
        ]
        if cursor:
            args += ["--cursor", cursor]
        d = cli(*args)
        page = (d or {}).get("activities") or []
        if not page:
            log(f"  {kind} page {n+1} empty")
            break
        acts.extend(page)
        cursor = (d or {}).get("next")
        log(f"  {kind} page {n+1}: {len(page)} total {len(acts)} next={bool(cursor)}")
        if not cursor:
            break
        time.sleep(1.1)
    return acts


def token_info(addr: str) -> dict:
    d = cli("token", "info", "--chain", "robinhood", "--address", addr)
    t = d.get("data", d) if isinstance(d, dict) else {}
    dev = t.get("dev") or {}
    price = t.get("price") or {}
    return {
        "symbol": t.get("symbol"),
        "name": t.get("name"),
        "creation_timestamp": t.get("creation_timestamp"),
        "creator": (dev.get("creator_address") or "").lower(),
        "launchpad": t.get("launchpad") or t.get("launchpad_platform"),
        "ath_mc": ((dev.get("ath_token_info") or {}).get("ath_mc")),
        "holder_count": t.get("holder_count"),
        "migrated": t.get("migrated"),
        "price": price.get("price") if isinstance(price, dict) else None,
    }


def page_blockscout(path: str, max_pages: int = 8) -> list[dict]:
    items = []
    url = f"{BLOCKSCOUT}{path}"
    for n in range(max_pages):
        d = http_json(url)
        page = d.get("items") or []
        items.extend(page)
        nxt = d.get("next_page_params")
        log(f"  bs {path.split('?')[0]} p{n+1} {len(page)} total {len(items)}")
        if not nxt or not page:
            break
        qs = urllib.parse.urlencode({k: v for k, v in nxt.items() if v is not None})
        base = path.split("?")[0]
        url = f"{BLOCKSCOUT}{base}?{qs}"
        time.sleep(0.35)
    return items


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or "").lower()
    return (x or "").lower()


def wei_eth(v) -> float:
    try:
        return int(v) / 1e18
    except Exception:
        return 0.0


def main() -> None:
    roster = json.loads(ROSTER.read_text())
    known = set()
    for group in ("hubs", "seeds", "siblings"):
        for row in roster.get(group) or []:
            known.add((row.get("address") or "").lower())

    log("gmgn stats…")
    stats = cli(
        "portfolio",
        "stats",
        "--chain",
        "robinhood",
        "--wallet",
        WALLET,
        "--period",
        "30d",
    )
    log("paging buys…")
    buys = paginate_activity(WALLET, "buy")
    log("paging sells…")
    sells = paginate_activity(WALLET, "sell")

    by_token: dict[str, dict] = defaultdict(lambda: {"buys": [], "sells": []})
    for a in buys:
        tok = ((a.get("token") or {}).get("address") or "").lower()
        if tok:
            by_token[tok]["buys"].append(a)
    for a in sells:
        tok = ((a.get("token") or {}).get("address") or "").lower()
        if tok:
            by_token[tok]["sells"].append(a)

    infos = {}
    toks = sorted(by_token)
    for i, tok in enumerate(toks):
        log(f"  info {i+1}/{len(toks)} {tok[:12]}")
        try:
            infos[tok] = token_info(tok)
        except Exception as e:
            infos[tok] = {"error": str(e)}
        time.sleep(1.15)

    rows = []
    holds = []
    delays = []
    for tok, evs in by_token.items():
        bevs = sorted(evs["buys"], key=lambda x: x.get("timestamp") or 0)
        sevs = sorted(evs["sells"], key=lambda x: x.get("timestamp") or 0)
        first = bevs[0] if bevs else None
        last_sell = sevs[-1] if sevs else None
        info = infos.get(tok) or {}
        created = info.get("creation_timestamp")
        first_ts = first.get("timestamp") if first else None
        delay = (first_ts - created) if created and first_ts else None
        if delay is not None:
            delays.append(delay)
        hold = None
        if first_ts and last_sell and last_sell.get("timestamp"):
            hold = last_sell["timestamp"] - first_ts
            holds.append(hold)
        supply = float((first.get("token") or {}).get("total_supply") or 1e9) if first else 1e9
        px = float(first.get("price_usd") or 0) if first else 0
        creator = (info.get("creator") or "").lower()
        rows.append(
            {
                "token": tok,
                "symbol": ((first or {}).get("token") or {}).get("symbol") or info.get("symbol"),
                "n_buys": len(bevs),
                "n_sells": len(sevs),
                "first_buy_ts": first_ts,
                "first_buy_iso": datetime.fromtimestamp(first_ts, tz=timezone.utc).isoformat()
                if first_ts
                else None,
                "last_sell_ts": last_sell.get("timestamp") if last_sell else None,
                "hold_s": hold,
                "created": created,
                "delay_s": delay,
                "delay_h": (delay / 3600) if delay is not None else None,
                "entry_mc_usd": px * supply if px else None,
                "first_quote_eth": float(first.get("quote_amount") or 0) if first else 0,
                "first_cost_usd": float(first.get("cost_usd") or 0) if first else 0,
                "total_buy_usd": sum(float(e.get("cost_usd") or 0) for e in bevs),
                "total_sell_usd": sum(float(e.get("cost_usd") or e.get("sold_usd") or 0) for e in sevs),
                "creator": creator,
                "creator_in_roster": creator in known if creator else False,
                "launchpad": (first or {}).get("launchpad") or info.get("launchpad"),
                "ath_mc": info.get("ath_mc"),
                "buy_tx": first.get("tx_hash") if first else None,
                "sell_tx": last_sell.get("tx_hash") if last_sell else None,
            }
        )
    rows.sort(key=lambda r: r.get("first_buy_ts") or 0, reverse=True)

    def pct(xs, p):
        if not xs:
            return None
        xs = sorted(xs)
        i = min(len(xs) - 1, int(round((p / 100) * (len(xs) - 1))))
        return xs[i]

    buckets = {
        "<=1m": 0,
        "1-5m": 0,
        "5-30m": 0,
        "30m-2h": 0,
        "2h-24h": 0,
        "1-7d": 0,
        "7-21d": 0,
        ">21d": 0,
        "unknown": 0,
    }
    for r in rows:
        d = r.get("delay_s")
        if d is None:
            buckets["unknown"] += 1
        elif d <= 60:
            buckets["<=1m"] += 1
        elif d <= 300:
            buckets["1-5m"] += 1
        elif d <= 1800:
            buckets["5-30m"] += 1
        elif d <= 7200:
            buckets["30m-2h"] += 1
        elif d <= 86400:
            buckets["2h-24h"] += 1
        elif d <= 7 * 86400:
            buckets["1-7d"] += 1
        elif d <= 21 * 86400:
            buckets["7-21d"] += 1
        else:
            buckets[">21d"] += 1

    log("blockscout native txs f208…")
    f208_txs = page_blockscout(f"/addresses/{WALLET}/transactions")
    log("blockscout native txs a37e…")
    a37e_txs = page_blockscout(f"/addresses/{FUNDER}/transactions")
    log("blockscout internals a37e…")
    a37e_int = page_blockscout(f"/addresses/{FUNDER}/internal-transactions")

    def native_edges(txs, me):
        edges = []
        for t in txs:
            frm = addr_of(t.get("from"))
            to = addr_of(t.get("to"))
            val = wei_eth(t.get("value"))
            if val <= 0:
                continue
            edges.append(
                {
                    "hash": t.get("hash"),
                    "timestamp": t.get("timestamp"),
                    "from": frm,
                    "to": to,
                    "eth": val,
                    "status": t.get("status"),
                    "method": t.get("method"),
                    "direction": "in" if to == me else "out" if frm == me else "other",
                }
            )
        return edges

    f208_eth = native_edges(f208_txs, WALLET)
    a37e_eth = native_edges(a37e_txs, FUNDER)

    a37e_outs = [e for e in a37e_eth if e["direction"] == "out"]
    a37e_ins = [e for e in a37e_eth if e["direction"] == "in"]
    funded = defaultdict(lambda: {"eth": 0.0, "n": 0, "txs": []})
    for e in a37e_outs:
        funded[e["to"]]["eth"] += e["eth"]
        funded[e["to"]]["n"] += 1
        funded[e["to"]]["txs"].append(e["hash"])

    creators = defaultdict(int)
    for r in rows:
        if r.get("creator"):
            creators[r["creator"]] += 1

    summary = {
        "wallet": WALLET,
        "funder": FUNDER,
        "seed_arkham_parent": SEED_E1AC,
        "gmgn_stats": stats,
        "n_buys": len(buys),
        "n_sells": len(sells),
        "n_tokens": len(rows),
        "delay_buckets": buckets,
        "delay_s": {
            "min": min(delays) if delays else None,
            "p25": pct(delays, 25),
            "med": pct(delays, 50),
            "p75": pct(delays, 75),
            "max": max(delays) if delays else None,
        },
        "hold_s": {
            "min": min(holds) if holds else None,
            "p25": pct(holds, 25),
            "med": pct(holds, 50),
            "p75": pct(holds, 75),
            "max": max(holds) if holds else None,
        },
        "first_buy_usd": {
            "min": min((r["first_cost_usd"] for r in rows), default=None),
            "med": pct([r["first_cost_usd"] for r in rows], 50),
            "max": max((r["first_cost_usd"] for r in rows), default=None),
        },
        "creators": sorted(creators.items(), key=lambda x: -x[1]),
        "creators_in_roster": sum(1 for r in rows if r.get("creator_in_roster")),
        "tokens": rows,
        "f208_native": f208_eth,
        "a37e_native_in": a37e_ins,
        "a37e_native_out_recipients": [
            {"to": k, "eth": v["eth"], "n": v["n"], "in_roster": k in known, "txs": v["txs"][:8]}
            for k, v in sorted(funded.items(), key=lambda kv: -kv[1]["eth"])
        ],
        "a37e_internal_n": len(a37e_int),
    }
    dest = OUT / "f208_profile.json"
    dest.write_text(json.dumps(summary, indent=2, default=str) + "\n")

    log("\n== f208 PROFILE ==")
    log(f"tokens {len(rows)} buys {len(buys)} sells {len(sells)}")
    log(f"delay buckets {buckets}")
    if delays:
        log(
            f"delay s min={min(delays):.0f} med={pct(delays,50):.0f} "
            f"p75={pct(delays,75):.0f} max={max(delays):.0f}"
        )
    if holds:
        log(
            f"hold s min={min(holds):.0f} med={pct(holds,50):.0f} "
            f"p75={pct(holds,75):.0f} max={max(holds):.0f}"
        )
    log(f"creators in roster {summary['creators_in_roster']}/{len(rows)}")
    log(f"a37e out recipients {len(funded)}")
    for rec in summary["a37e_native_out_recipients"][:15]:
        log(f"  {rec['to'][:12]}… {rec['eth']:.3f} ETH n={rec['n']} roster={rec['in_roster']}")
    log(
        f"{'when':20} {'age':>10} {'hold':>8} {'mc$':>8} {'usd':>8} {'pad':8} {'sym':12} roster"
    )
    for r in rows:
        age = f"{r['delay_h']:.1f}h" if r.get("delay_h") is not None else "—"
        hold = f"{r['hold_s']/60:.1f}m" if r.get("hold_s") is not None else "—"
        mc = f"{r['entry_mc_usd']:.0f}" if r.get("entry_mc_usd") else "—"
        when = (r.get("first_buy_iso") or "")[:19]
        log(
            f"{when:20} {age:>10} {hold:>8} {mc:>8} {r['first_cost_usd']:8.0f} "
            f"{(r.get('launchpad') or '—'):8} {(r.get('symbol') or '—')[:12]:12} "
            f"{'Y' if r.get('creator_in_roster') else 'n'} {r['token'][:12]}"
        )
    log(f"\nwrote {dest}")


if __name__ == "__main__":
    main()
