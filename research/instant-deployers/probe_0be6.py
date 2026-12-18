#!/usr/bin/env python3
"""Read-only: 0be6 / 0e35 / 476b first-touch vs last-5 leader prints.

Does not recount 476b's 7181-tx crawl. Does not arm these wallets.
"""
from __future__ import annotations

import json
import time
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

from probe_hopper_inventory import CAF, EIS, decode_eis_token
from probe_next_token import parse_ts
from probe_trace_unlabeled import addr_of, http_bs, lab, log, rpc, wei

HERE = Path(__file__).resolve().parent
SCOUT_OUT = HERE / "out" / "scout-0be6"
SCOUT_OUT.mkdir(parents=True, exist_ok=True)

WALLETS = {
    "0be6": "0x0be6f7991eddfd7d99dbbff590fc338bbc04afb5",
    "0e35": "0x0e35e51d5348765a0e222c8e5f4be8232b1190d8",
    "476b": "0x476b594d4e88a5e7c096809c9f389795523be251",
}
# 476b universe already scored (4643 / 2.6%). Do not recrawl.
UNIVERSE = ("0be6", "0e35")
PRINTS = HERE / "out" / "next-token" / "last5.json"
CENSUS = HERE / "out" / "da4bcee-remove" / "aug14_1904_buys.json"


def identity(addr: str) -> dict:
    info = http_bs(f"/addresses/{addr}") or {}
    native = []
    params = {"filter": "to"}
    for _ in range(3):
        data = http_bs(f"/addresses/{addr}/transactions", params) or {}
        for it in data.get("items") or []:
            v = wei(it.get("value"))
            if v <= 0:
                continue
            native.append(
                {
                    "ts": it.get("timestamp"),
                    "eth": round(v, 6),
                    "from": addr_of(it.get("from")),
                    "hash": it.get("hash"),
                    "method": it.get("method"),
                }
            )
        nxt = data.get("next_page_params")
        if not nxt:
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.1)
    native.sort(key=lambda x: x["ts"] or "")
    out = {
        "is_contract": info.get("is_contract"),
        "bal": wei(info.get("coin_balance")),
        "native_in_n": len(native),
        "native_in": native[:8],
    }
    log(f"  {lab(addr)} contract={out['is_contract']} bal={out['bal']:.4f} native_in={out['native_in_n']}")
    for n in native[:5]:
        log(f"    in {n['eth']:.4f} from={lab(n['from'])} {n['ts']}")
    return out


def alchemy_xfers(params: dict, max_pages: int = 30):
    rows, page, cur = [], 0, dict(params)
    while page < max_pages:
        page += 1
        res = rpc("alchemy_getAssetTransfers", [cur]) or {}
        batch = res.get("transfers") or []
        rows.extend(batch)
        if page % 5 == 0:
            log(f"    alchemy p{page} n={len(rows)}")
        key = res.get("pageKey")
        if not key:
            return rows, page, True
        cur = dict(params)
        cur["pageKey"] = key
        time.sleep(0.04)
    return rows, page, False


def first_token_in(wallet: str, token: str) -> dict | None:
    params = {
        "fromBlock": "0x0",
        "toBlock": "latest",
        "toAddress": wallet,
        "contractAddresses": [token],
        "category": ["erc20"],
        "excludeZeroValue": True,
        "order": "asc",
        "maxCount": "0x5",
        "withMetadata": True,
    }
    rows, _, _ = alchemy_xfers(params, max_pages=1)
    if not rows:
        return None
    r = rows[0]
    return {
        "ts": (r.get("metadata") or {}).get("blockTimestamp"),
        "from": (r.get("from") or "").lower(),
        "hash": r.get("hash"),
        "value": r.get("value"),
    }


def eis_universe(wallet: str, max_pages: int = 20) -> dict:
    log(f"=== EIS {lab(wallet)} → caf681 ===")
    params = {
        "fromBlock": "0x0",
        "toBlock": "latest",
        "fromAddress": wallet,
        "toAddress": CAF,
        "category": ["external"],
        "excludeZeroValue": True,
        "order": "asc",
        "maxCount": "0x3e8",
        "withMetadata": True,
    }
    rows, pages, done = alchemy_xfers(params, max_pages=max_pages)
    log(f"  xfers={len(rows)} pages={pages} done={done}")
    hashes = [r["hash"] for r in rows if r.get("hash")]
    txmap = {}
    for i in range(0, len(hashes), 20):
        chunk = hashes[i : i + 20]
        for h in chunk:
            tx = rpc("eth_getTransactionByHash", [h]) or {}
            txmap[h.lower()] = tx
        if i % 200 == 0:
            log(f"    inputs {min(i + 20, len(hashes))}/{len(hashes)}")
        time.sleep(0.03)
    first = {}
    sizes = []
    eis_n = 0
    for r in rows:
        h = (r.get("hash") or "").lower()
        tx = txmap.get(h) or {}
        inp = tx.get("input") or ""
        sel = (inp[:10] or "").lower()
        eth = float(r.get("value") or 0)
        sizes.append(eth)
        if sel != EIS:
            continue
        eis_n += 1
        tok = decode_eis_token(inp)
        if not tok:
            continue
        ts = (r.get("metadata") or {}).get("blockTimestamp")
        prev = first.get(tok)
        if not prev or (ts or "") < (prev["ts"] or ""):
            first[tok] = {"ts": ts, "eth": eth, "hash": h}
    sizes_s = sorted(sizes) if sizes else [0.0]
    log(
        f"  eis={eis_n} unique={len(first)} "
        f"min={min(sizes_s):.5f} med={sizes_s[len(sizes_s)//2]:.5f} max={max(sizes_s):.4f}"
    )
    return {"eis_n": eis_n, "unique": len(first), "first": first, "sizes": sizes, "done": done}


def classify(scout_ts: str | None, leader_ts: str) -> tuple[str, float | None]:
    if not scout_ts:
        return "never", None
    st, lt = parse_ts(scout_ts), parse_ts(leader_ts)
    if not st or not lt:
        return "never", None
    lag = (lt - st).total_seconds()
    if lag > 60:
        return "before", round(lag / 60, 1)
    if lag < -60:
        return "after", round(lag / 60, 1)
    return "same", round(lag / 60, 1)


def load_last5():
    raw = json.loads(PRINTS.read_text())
    rows = []
    for leader, items in (raw.get("leaders") or {}).items():
        for it in items:
            rows.append({**it, "leader": leader})
    return rows


def load_census_first():
    if not CENSUS.exists():
        return {}
    first = {}
    for r in json.loads(CENSUS.read_text()):
        if not r.get("is_eis") or not r.get("token"):
            continue
        prev = first.get(r["token"])
        if not prev or (r["ts"] or "") < (prev["ts"] or ""):
            first[r["token"]] = r
    return first


def score_universe(first: dict, lead_first: dict) -> dict:
    before = after = same = miss_lead = 0
    lags_h = []
    by_lead = defaultdict(lambda: Counter())
    for tok, sb in first.items():
        lb = lead_first.get(tok)
        if not lb:
            miss_lead += 1
            continue
        cls, lag = classify(sb["ts"], lb["ts"])
        by_lead[lb.get("leader") or "?"][cls] += 1
        if cls == "before":
            before += 1
            if lag is not None:
                lags_h.append(lag / 60)
        elif cls == "after":
            after += 1
        else:
            same += 1
    n_uni = max(len(first), 1)
    n_lead = max(len(lead_first), 1)
    touched = before + after + same
    out = {
        "unique": len(first),
        "before": before,
        "same": same,
        "after": after,
        "scout_only": miss_lead,
        "forward_before": round(before / n_uni, 4),
        "reverse_any": round(touched / n_lead, 4),
        "leader_n": len(lead_first),
        "by_leader": {k: dict(v) for k, v in by_lead.items()},
    }
    if lags_h:
        s = sorted(lags_h)
        out["lag_h"] = {"min": round(s[0], 2), "med": round(s[len(s) // 2], 2), "max": round(s[-1], 2)}
    return out


def main():
    log("=== identity ===")
    idents = {name: identity(addr) for name, addr in WALLETS.items()}

    last5 = load_last5()
    log(f"\n=== last-5 first-touch n={len(last5)} ===")
    last5_rows = []
    for it in last5:
        tok = (it.get("token") or "").lower()
        if not tok:
            continue
        rec = {
            "leader": it["leader"],
            "symbol": it.get("symbol"),
            "token": tok,
            "leader_ts": it["ts"],
            "leader_eth": it.get("eth"),
        }
        bits = []
        for name, addr in WALLETS.items():
            hit = first_token_in(addr, tok)
            cls, lag = classify(hit["ts"] if hit else None, it["ts"])
            rec[name] = {"cls": cls, "lag_min": lag, **(hit or {})}
            bits.append(f"{name}={cls:6} {lag}")
            time.sleep(0.03)
        last5_rows.append(rec)
        log(f"  {it['leader']:8} {it.get('symbol') or '?':10} " + "  ".join(bits))

    tally = {name: dict(Counter(r[name]["cls"] for r in last5_rows)) for name in WALLETS}
    log("\nlast5 tally")
    for name, c in tally.items():
        log(f"  {name} {c}")

    census = load_census_first()
    lead_first = dict(census)
    for it in last5:
        tok = (it.get("token") or "").lower()
        if not tok:
            continue
        prev = lead_first.get(tok)
        if not prev or (it["ts"] or "") < (prev.get("ts") or ""):
            lead_first[tok] = {
                "leader": it["leader"],
                "ts": it["ts"],
                "eth": it.get("eth"),
                "token": tok,
                "is_eis": True,
            }

    universes = {}
    for name in UNIVERSE:
        uni = eis_universe(WALLETS[name], max_pages=20)
        scored = score_universe(uni["first"], lead_first)
        scored.update(
            {
                "eis_n": uni["eis_n"],
                "done": uni["done"],
                "size_min": min(uni["sizes"]) if uni["sizes"] else None,
                "size_med": sorted(uni["sizes"])[len(uni["sizes"]) // 2] if uni["sizes"] else None,
                "size_max": max(uni["sizes"]) if uni["sizes"] else None,
            }
        )
        universes[name] = scored
        log(
            f"\n{name} vs leader-first unique={scored['unique']} before={scored['before']} "
            f"same={scored['same']} after={scored['after']} scout_only={scored['scout_only']} "
            f"forward={scored['forward_before']} reverse_any={scored['reverse_any']}"
        )
        if scored.get("lag_h"):
            log(f"  before lag_h {scored['lag_h']}")
        log(f"  by_leader {scored['by_leader']}")

    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "identity": idents,
        "last5": last5_rows,
        "last5_tally": tally,
        "universe": universes,
    }
    path = SCOUT_OUT / "summary.json"
    path.write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
