#!/usr/bin/env python3
"""First-minute NEXORA flow: spray vs pool buys vs named seeds."""
from __future__ import annotations

import json
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import defaultdict
from datetime import datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
OUT.mkdir(parents=True, exist_ok=True)

BS = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-oneoff-trace/1.0"
TOKEN = "0x088fdfe447c296408323348af1f9722471474f2e"
CREATOR = "0xbb99ae1d46bcb625c45d77fd1e5fefe4fb4a6cb0"
POOL = "0x512b05210e976809319edf9a52c70b6a97de8241"
LOCKER = "0x736d76699c26d0d966744cae304c000d471f7f35"
LAUNCH = datetime.fromisoformat("2026-08-12T19:23:33+00:00")
SEEDS = {
    "0x8e5461994384861a7d2ff6c0984a1c07dd01cc99",
    "0xb2bf4baebad8930945c98c4e6033117bfb20937a",
    "0xe12b56419f23f571810c1f30709d3e66fbf893fe",
    "0x93a7b03eb0eb95db7cf24babbdd87a43dfb8e74b",
    "0xf30029412c43db46c5b31bef9067c6a1014e5256",
    "0x884f5129095116f0367dfa41af1c495e6b0bbdc2",
    CREATOR,
}


def log(msg: str) -> None:
    print(msg, flush=True)


def http(path: str, params=None, retries: int = 6):
    last = None
    for i in range(retries):
        try:
            q = f"?{urllib.parse.urlencode(params)}" if params else ""
            req = urllib.request.Request(
                f"{BS}{path}{q}",
                headers={"User-Agent": UA, "Accept": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=45) as resp:
                return json.loads(resp.read())
        except Exception as e:
            last = e
            time.sleep(0.8 * (i + 1))
    raise RuntimeError(last)


def pages(path: str, max_pages: int = 30):
    params = None
    for _ in range(max_pages):
        data = http(path, params)
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        if not nxt or not items:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)


def parse_ts(ts: str) -> datetime:
    return datetime.fromisoformat(ts.replace("Z", "+00:00"))


def tok_val(it: dict) -> float:
    tot = it.get("total")
    if isinstance(tot, dict):
        v = tot.get("value") or "0"
        dec = int(tot.get("decimals") or 18)
        try:
            return int(str(v)) / (10**dec)
        except Exception:
            return 0.0
    v = tot if tot is not None else it.get("value") or "0"
    try:
        return int(str(v)) / 1e18
    except Exception:
        return 0.0


def addr(it: dict, key: str) -> str:
    return ((it.get(key) or {}).get("hash") or "").lower()


def main() -> None:
    log("paging token transfers…")
    xfers = []
    for it in pages(f"/tokens/{TOKEN}/transfers", max_pages=30):
        ts = it.get("timestamp")
        if ts and parse_ts(ts) < LAUNCH:
            break
        xfers.append(it)
    log(f"  {len(xfers)} since launch")

    rows = []
    for it in sorted(xfers, key=lambda x: x.get("timestamp") or ""):
        ts = parse_ts(it["timestamp"])
        dt = (ts - LAUNCH).total_seconds()
        frm = addr(it, "from")
        to = addr(it, "to")
        v = tok_val(it)
        kind = "other"
        if frm == CREATOR and to not in (POOL, LOCKER, "0x0000000000000000000000000000000000000000"):
            kind = "spray"
        elif frm == POOL:
            kind = "buy"
        elif to == POOL:
            kind = "sell"
        elif frm == LOCKER:
            kind = "fees"
        rows.append(
            {
                "dt": dt,
                "from": frm,
                "to": to,
                "v": v,
                "kind": kind,
                "method": it.get("method") or "",
                "tx": it.get("tx_hash") or it.get("transaction_hash"),
            }
        )

    log("\n== FIRST 40 ==")
    for r in rows[:40]:
        tag = "SEED" if r["to"] in SEEDS or r["from"] in SEEDS else ""
        log(
            f"  +{r['dt']:7.1f}s {r['kind']:5} {r['v']:>12,.0f}  "
            f"{r['from'][:10]} -> {r['to'][:10]} {tag} {r['method']}"
        )

    for label, lo, hi in [
        ("0-20s", 0, 20),
        ("20-90s", 20, 90),
        ("1.5-4m", 90, 240),
        ("4-10m", 240, 600),
    ]:
        w = [r for r in rows if lo <= r["dt"] < hi]
        kinds: dict[str, list] = defaultdict(lambda: [0, 0.0])
        for r in w:
            kinds[r["kind"]][0] += 1
            kinds[r["kind"]][1] += r["v"]
        log(f"\n== {label} n={len(w)} ==")
        for k, (n, tok) in sorted(kinds.items(), key=lambda kv: -kv[1][1]):
            log(f"  {k:6} {n:4}  {tok:,.0f} tok")

    spray = [r for r in rows if r["kind"] == "spray"]
    by: dict[str, dict] = defaultdict(lambda: {"tok": 0.0, "n": 0, "first": None})
    for r in spray:
        rec = by[r["to"]]
        rec["tok"] += r["v"]
        rec["n"] += 1
        rec["first"] = r["dt"] if rec["first"] is None else min(rec["first"], r["dt"])
    log(f"\nSPRAY {len(spray)} unique {len(by)}")
    if spray:
        log(f"  range +{spray[0]['dt']:.1f}s .. +{spray[-1]['dt']:.1f}s")
    log("  top spray recipients:")
    for a, d in sorted(by.items(), key=lambda kv: -kv[1]["tok"])[:15]:
        tag = " SEED" if a in SEEDS else ""
        log(f"    {a}  {d['tok']:,.0f} n={d['n']} +{d['first']:.1f}s{tag}")

    buys = [r for r in rows if r["kind"] == "buy"]
    log(f"\nPOOL BUYS {len(buys)}")
    seen: set[str] = set()
    first_buyers = []
    log("  first unique buyers:")
    for r in buys:
        if r["to"] in seen:
            continue
        seen.add(r["to"])
        first_buyers.append(r)
        tag = " SEED" if r["to"] in SEEDS else ""
        log(f"    +{r['dt']:7.1f}s {r['to']} {r['v']:,.0f}{tag}")
        if len(first_buyers) >= 20:
            break

    log("\nSEED first buy / spray")
    for s in sorted(SEEDS):
        fb = next((r for r in buys if r["to"] == s), None)
        fs = next((r for r in spray if r["to"] == s), None)
        b = f"+{fb['dt']:.1f}s {fb['v']:,.0f} tok" if fb else "—"
        sp = f"+{fs['dt']:.1f}s" if fs else "—"
        log(f"  {s}  buy={b}  spray={sp}")

    dest = OUT / "nexora_first_flow.json"
    dest.write_text(
        json.dumps(
            {
                "spray_unique": len(by),
                "spray_range_s": [spray[0]["dt"], spray[-1]["dt"]] if spray else None,
                "spray_top": [
                    {"addr": a, **d}
                    for a, d in sorted(by.items(), key=lambda kv: -kv[1]["tok"])[:30]
                ],
                "first_buyers": [
                    {
                        "dt": r["dt"],
                        "to": r["to"],
                        "v": r["v"],
                        "seed": r["to"] in SEEDS,
                    }
                    for r in first_buyers
                ],
            },
            indent=2,
        )
        + "\n"
    )
    log(f"\nwrote {dest}")


if __name__ == "__main__":
    main()
