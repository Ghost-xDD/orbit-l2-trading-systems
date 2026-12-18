#!/usr/bin/env python3
"""Native-only remaining hops. Skip caf681/Pons. First ≥3 ETH in from EOAs."""
from __future__ import annotations

import json
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out" / "f4d15-a230"
OUT.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-f4d15-origin/1.0"
MIN = 3.0
AUG12 = datetime.fromisoformat("2026-08-12T00:00:00+00:00")

INFRA = {
    "0xcaf681a66d020601342297493863e78c959e5cb2",
    "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb",
    "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0",
    "0x23f8209572b4a1c2ad88a42749e830791fb027f1",
    "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f",
    "0x0000000000000000000000000000000000000000",
}

LABELS = {
    "0x8afa869e6fc12a9b93d672cf0b06c87415cac421": "8afa",
    "0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6": "7e35",
    "0x5432c5b33248a2e35b805c2d920d93ed63e68124": "5432",
    "0x24f81fed941938f320cdd3aaf5e9301f1665654b": "24f81",
    "0x0eaced04ec017ea0d9985b6bcd16657b5b2dac78": "0eaced",
    "0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff": "777a",
    "0xa8855064d7701171dfd50e84752fc0fa226bf5d1": "a88550",
    "0x619b26184ea96b3df7b2da39e36f345876bf03f4": "619b",
    "0xecb429d40bde67bac0f3c8806e5a0f402134eb72": "ecb429",
    "0x4e75fa856209c84abf47f5afbb2d4e06dc75dad8": "4e75",
    "0xf49356718ece3cc8cd6fee3d0ba93385d96dc707": "f49356",
    "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d": "f4d15",
    "0xa230986051d42d7db1a83a163692e82a9b16245e": "a230",
    "0x31049544eddbef8502419e232ef58b27a02487ff": "31049544",
    "0x0826cb9a5073c78c9db82a7aa53b0f5395aa4043": "0826cb9a",
    "0xc62c16c8f4cbbfa321996f17182637feeaf29c7e": "c62c16c8",
    "0x2c3ba87fbce0f70a3922a38f46399bb9e60e75cf": "2c3ba87f",
    "0x7bbc85867877e2da9215299f5c7386c4bb57454e": "7bbc8586",
    "0x1ca6b98c00e20a59800cea771610fb78fc20a3dd": "1ca6b98c",
    "0xd395cde47eaa97fa75b10fa6430bce96582889a3": "d395cde4",
    "0xf47a150692e4d4223ff7d85150e17cf5cf105be8": "f47a1506",
    "0x17e41453142c3e8374c371bd2b8dea7d06901e81": "17e41453",
    "0x737bf3d03268c1792d1445329525e05804c5bee7": "737bf3",
}


def log(msg: str) -> None:
    print(msg, flush=True)


def http(path: str, params=None, retries: int = 8):
    last = None
    for i in range(retries):
        try:
            q = f"?{urllib.parse.urlencode(params)}" if params else ""
            req = urllib.request.Request(
                f"{BLOCKSCOUT}{path}{q}",
                headers={"User-Agent": UA, "Accept": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=40) as resp:
                return json.loads(resp.read())
        except Exception as e:
            last = e
            time.sleep(1.2 * (i + 1))
    raise last


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or "").lower()
    return (x or "").lower()


def wei(v) -> float:
    try:
        return int(str(v or 0), 0) / 1e18
    except Exception:
        return 0.0


def lab(a: str) -> str:
    return LABELS.get(a.lower(), "")


def collect(addr: str, filt: str, max_pages: int, min_eth: float = MIN, stop_before=None, skip_infra=True):
    rows = []
    params = {"filter": filt}
    pages = 0
    exhausted = False
    for _ in range(max_pages):
        data = http(f"/addresses/{addr}/transactions", params)
        items = data.get("items") or []
        pages += 1
        if not items:
            exhausted = True
            break
        hit_stop = False
        for it in items:
            ts = it.get("timestamp")
            if stop_before and ts and datetime.fromisoformat(ts.replace("Z", "+00:00")) < stop_before:
                hit_stop = True
                continue
            frm, to = addr_of(it.get("from")), addr_of(it.get("to"))
            val = wei(it.get("value"))
            if val < min_eth:
                continue
            direction = "in" if to == addr.lower() else "out"
            cp = frm if direction == "in" else to
            if skip_infra and cp in INFRA:
                continue
            status = str(it.get("status") or "ok").lower()
            if status in ("error", "failed", "0"):
                continue
            rows.append(
                {
                    "direction": direction,
                    "eth": round(val, 6),
                    "ts": ts,
                    "counterparty": cp,
                    "label": lab(cp),
                    "hash": it.get("hash"),
                }
            )
        nxt = data.get("next_page_params")
        if hit_stop or not nxt:
            exhausted = not bool(nxt) or hit_stop
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)
    rows.sort(key=lambda r: r.get("ts") or "")
    return rows, pages, exhausted


def first_in(rows):
    ins = [r for r in rows if r["direction"] == "in"]
    return min(ins, key=lambda r: r["ts"]) if ins else None


def dump(name: str, addr: str, rows, pages, exh):
    log(f"\n== {name} {addr[:10]}  pages={pages} exh={exh} n={len(rows)}")
    birth = first_in(rows)
    if birth:
        log(f"  FIRST ≥{MIN} IN  {birth['ts']}  {birth['eth']} from {birth['counterparty']}  {birth['label']}")
    else:
        log(f"  no non-infra ≥{MIN} in")
    for r in rows:
        arrow = "<-" if r["direction"] == "in" else "->"
        log(f"    {r['ts']}  {arrow} {r['eth']:8.3f}  {r['counterparty']}  {r['label']}")
    return birth


def main():
    targets = {
        "c62c16c8": "0xc62c16c8f4cbbfa321996f17182637feeaf29c7e",
        "2c3ba87f": "0x2c3ba87fbce0f70a3922a38f46399bb9e60e75cf",
        "7bbc8586": "0x7bbc85867877e2da9215299f5c7386c4bb57454e",
        "1ca6b98c": "0x1ca6b98c00e20a59800cea771610fb78fc20a3dd",
        "d395cde4": "0xd395cde47eaa97fa75b10fa6430bce96582889a3",
        "f47a1506": "0xf47a150692e4d4223ff7d85150e17cf5cf105be8",
        "a230": "0xa230986051d42d7db1a83a163692e82a9b16245e",
        "777a": "0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff",
        "619b": "0x619b26184ea96b3df7b2da39e36f345876bf03f4",
        "17e41453": "0x17e41453142c3e8374c371bd2b8dea7d06901e81",
    }
    out = {"as_of": datetime.now(timezone.utc).isoformat(), "addrs": {}}
    for name, addr in targets.items():
        if name == "777a":
            rows, pages, exh = collect(addr, "from", 30, stop_before=AUG12)
        elif name == "a230":
            rows, pages, exh = collect(addr, "to", 60)
        elif name == "619b":
            rows_from, p1, e1 = collect(addr, "from", 25)
            rows_to, p2, e2 = collect(addr, "to", 15)
            rows, pages, exh = rows_from + rows_to, p1 + p2, e1 and e2
            rows.sort(key=lambda r: r.get("ts") or "")
        else:
            rows_to, p1, e1 = collect(addr, "to", 25)
            rows_from, p2, e2 = collect(addr, "from", 15)
            rows, pages, exh = rows_to + rows_from, p1 + p2, e1 and e2
            rows.sort(key=lambda r: r.get("ts") or "")
        birth = dump(name, addr, rows, pages, exh)
        out["addrs"][name] = {
            "address": addr,
            "first_ge3_in": birth,
            "fat": rows,
            "pages": pages,
            "exhausted": exh,
        }

    path = OUT / "origin_hop_next.json"
    path.write_text(json.dumps(out, indent=2))
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
