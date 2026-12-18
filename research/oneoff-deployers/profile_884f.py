#!/usr/bin/env python3
"""Pull 884f's GMGN buys and measure entry delay vs token creation."""
from __future__ import annotations

import json
import subprocess
import time
from collections import defaultdict
from datetime import datetime, timezone
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
OUT.mkdir(parents=True, exist_ok=True)

WALLET = (sys.argv[1] if len(sys.argv) > 1 else "0x884f5129095116f0367dfa41af1c495e6b0bbdc2").lower()


def cli(*args, tries: int = 4):
    last = None
    for i in range(tries):
        try:
            p = subprocess.run(
                ["gmgn-cli", *args, "--raw"],
                capture_output=True,
                text=True,
                timeout=30,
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


def paginate_buys(max_pages: int = 25) -> list[dict]:
    acts = []
    cursor = None
    for n in range(max_pages):
        args = [
            "portfolio",
            "activity",
            "--chain",
            "robinhood",
            "--wallet",
            WALLET,
            "--type",
            "buy",
            "--limit",
            "20",
        ]
        if cursor:
            args += ["--cursor", cursor]
        d = cli(*args)
        page = (d or {}).get("activities") or []
        if not page:
            print(f"  page {n+1} empty", flush=True)
            break
        acts.extend(page)
        cursor = (d or {}).get("next")
        print(f"  page {n+1}: {len(page)}  total {len(acts)}  next={bool(cursor)}", flush=True)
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
        "price": price.get("price") if isinstance(price, dict) else None,
    }


def main() -> None:
    print("paging 884f buys…", flush=True)
    buys = paginate_buys()
    by_token: dict[str, list] = defaultdict(list)
    for a in buys:
        tok = ((a.get("token") or {}).get("address") or "").lower()
        if tok:
            by_token[tok].append(a)
    print(f"events {len(buys)} unique tokens {len(by_token)}", flush=True)

    infos = {}
    for i, tok in enumerate(sorted(by_token)):
        print(f"  info {i+1}/{len(by_token)} {tok[:12]}", flush=True)
        try:
            infos[tok] = token_info(tok)
        except Exception as e:
            infos[tok] = {"error": str(e)}
        time.sleep(1.2)

    rows = []
    for tok, evs in by_token.items():
        evs_sorted = sorted(evs, key=lambda x: x.get("timestamp") or 0)
        first = evs_sorted[0]
        info = infos.get(tok) or {}
        created = info.get("creation_timestamp")
        first_ts = first.get("timestamp")
        delay = (first_ts - created) if created and first_ts else None
        supply = float((first.get("token") or {}).get("total_supply") or 1e9)
        px = float(first.get("price_usd") or 0)
        entry_mc = px * supply if px else None
        quote = sum(float(e.get("quote_amount") or 0) for e in evs)
        usd = sum(float(e.get("cost_usd") or 0) for e in evs)
        rows.append(
            {
                "token": tok,
                "symbol": (first.get("token") or {}).get("symbol") or info.get("symbol"),
                "n_buys": len(evs),
                "first_buy_ts": first_ts,
                "first_buy_iso": datetime.fromtimestamp(first_ts, tz=timezone.utc).isoformat()
                if first_ts
                else None,
                "created": created,
                "delay_s": delay,
                "entry_mc_usd": entry_mc,
                "first_quote_eth": float(first.get("quote_amount") or 0),
                "total_quote_eth": quote,
                "total_usd": usd,
                "creator": info.get("creator"),
                "launchpad": first.get("launchpad") or info.get("launchpad"),
                "ath_mc": info.get("ath_mc"),
            }
        )
    rows.sort(key=lambda r: r.get("first_buy_ts") or 0, reverse=True)

    delays = [r["delay_s"] for r in rows if r.get("delay_s") is not None]
    delays.sort()
    def pct(xs, p):
        if not xs:
            return None
        i = min(len(xs) - 1, int(round((p / 100) * (len(xs) - 1))))
        return xs[i]

    buckets = {"<=15s": 0, "15-60s": 0, "1-5m": 0, "5-30m": 0, ">30m": 0, "unknown": 0}
    for r in rows:
        d = r.get("delay_s")
        if d is None:
            buckets["unknown"] += 1
        elif d <= 15:
            buckets["<=15s"] += 1
        elif d <= 60:
            buckets["15-60s"] += 1
        elif d <= 300:
            buckets["1-5m"] += 1
        elif d <= 1800:
            buckets["5-30m"] += 1
        else:
            buckets[">30m"] += 1

    print("\n== 884f TOKEN ENTRIES ==")
    print(f"tokens {len(rows)}  buys {len(buys)}")
    print(f"delay buckets {buckets}")
    if delays:
        print(
            f"delay s  min={delays[0]:.0f} p25={pct(delays,25):.0f} "
            f"med={pct(delays,50):.0f} p75={pct(delays,75):.0f} max={delays[-1]:.0f}"
        )
    print(
        f"{'when':20} {'delay':>8} {'mc$':>10} {'eth':>7} {'n':>3} {'pad':8} {'sym':12} token"
    )
    for r in rows:
        delay = f"{r['delay_s']:.0f}s" if r.get("delay_s") is not None else "—"
        mc = f"{r['entry_mc_usd']:.0f}" if r.get("entry_mc_usd") else "—"
        when = (r.get("first_buy_iso") or "")[:19]
        print(
            f"{when:20} {delay:>8} {mc:>10} {r['total_quote_eth']:7.4f} {r['n_buys']:3d} "
            f"{(r.get('launchpad') or '—'):8} {(r.get('symbol') or '—')[:12]:12} {r['token']}"
        )

    dest = OUT / (sys.argv[2] if len(sys.argv) > 2 else f"{WALLET[2:6]}_tokens.json")
    dest.write_text(
        json.dumps(
            {
                "wallet": WALLET,
                "n_buys": len(buys),
                "n_tokens": len(rows),
                "delay_buckets": buckets,
                "delay_min": delays[0] if delays else None,
                "delay_p25": pct(delays, 25) if delays else None,
                "delay_med": pct(delays, 50) if delays else None,
                "delay_p75": pct(delays, 75) if delays else None,
                "tokens": rows,
            },
            indent=2,
        )
        + "\n"
    )
    print(f"\nwrote {dest}")


if __name__ == "__main__":
    main()
