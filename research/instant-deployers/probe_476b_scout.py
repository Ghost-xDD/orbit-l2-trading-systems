#!/usr/bin/env python3
"""Read-only: does 476b594d buy a token BEFORE a census printer ≥3 ETH EIS?

Research only. Do not arm this wallet.
"""
from __future__ import annotations

import json
import os
import time
import urllib.parse
import urllib.request
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = HERE / "out" / "scout-476b"
OUT.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-476b-scout/1.0"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
SCOUT = "0x476b594d4e88a5e7c096809c9f389795523be251"
GREN = "0x3e8f92e3468cdbc011e41ff544dd567690fafab1"
FAN = "0x6c4f535b41c77d9829c92a21737d899562253607"
EIS = "0x04e45aaf"
# Aug 14 00:00Z proven in parallel-v3 census
START_BLOCK = 35804561

PRINTERS = {
    "f4d15": "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d",
    "2b9d16": "0x2b9d165a8b126690ef59390bee41ee44d8043b7e",
    "f1d247": "0xf1d2479f96da5c77c3aae78a0d05f6e668e64e4b",
    "c75f9": "0xc75f9de181e6cb4bd89aa657f28141364309d013",
    "b8d104": "0xb8d1043ae923a0a440b22b062bd0599380810dc3",
    "8569": "0x8569b6806ac5e569a2cbeba2ef20c99915747279",
    "f86e4fd4": "0xf86e4fd40d1ac96d1e7c9244f6ce0821da30702c",
}


def log(msg: str) -> None:
    print(msg, flush=True)


def load_rpc() -> str:
    for env_path in (ROOT / "pump" / ".env", ROOT / "core" / ".env"):
        if not env_path.exists():
            continue
        for line in env_path.read_text().splitlines():
            if line.startswith("ALCHEMY_RPC="):
                v = line.split("=", 1)[1].strip().strip('"').strip("'")
                if v and "REPLACE" not in v:
                    return v
    raise SystemExit("no ALCHEMY_RPC")


RPC = load_rpc()


def rpc(method: str, params: list, retries: int = 8):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                RPC, data=body, headers={"Content-Type": "application/json", "User-Agent": UA}, method="POST"
            )
            with urllib.request.urlopen(req, timeout=90) as resp:
                data = json.loads(resp.read())
            if data.get("error"):
                raise RuntimeError(data["error"])
            return data.get("result")
        except Exception as e:
            last = e
            time.sleep((2.0 if getattr(e, "code", None) == 429 else 0.4) * (i + 1))
    raise RuntimeError(f"{method}: {last}")


def rpc_batch(calls, retries: int = 6):
    payload = [{"jsonrpc": "2.0", "id": i, "method": m, "params": p} for i, (m, p) in enumerate(calls)]
    body = json.dumps(payload).encode()
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                RPC, data=body, headers={"Content-Type": "application/json", "User-Agent": UA}, method="POST"
            )
            with urllib.request.urlopen(req, timeout=90) as resp:
                data = json.loads(resp.read())
            by_id = {row.get("id"): row for row in data}
            return [by_id.get(i, {}) for i in range(len(calls))]
        except Exception as e:
            last = e
            time.sleep(0.6 * (i + 1))
    raise RuntimeError(last)


def http_bs(path: str, params=None, retries: int = 8):
    last = None
    for i in range(retries):
        try:
            q = f"?{urllib.parse.urlencode(params)}" if params else ""
            req = urllib.request.Request(
                f"{BLOCKSCOUT}{path}{q}",
                headers={"User-Agent": UA, "Accept": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=45) as resp:
                return json.loads(resp.read())
        except Exception as e:
            last = e
            time.sleep(1.2 * (i + 1))
    raise last


def parse_ts(s: str | None):
    if not s:
        return None
    return datetime.fromisoformat(s.replace("Z", "+00:00"))


def decode_eis_token(input_hex: str) -> str | None:
    h = (input_hex or "").lower().replace("0x", "")
    if len(h) < 8 + 64 * 7 or not h.startswith(EIS[2:]):
        return None
    body = h[8:]
    token_in = "0x" + body[24:64]
    token_out = "0x" + body[64 + 24 : 128]
    if token_in == WETH:
        return token_out
    if token_out == WETH:
        return token_in
    return token_out


def alchemy_xfers(params: dict, max_pages: int = 80):
    rows = []
    page = 0
    cur = dict(params)
    while page < max_pages:
        page += 1
        res = rpc("alchemy_getAssetTransfers", [cur]) or {}
        batch = res.get("transfers") or []
        rows.extend(batch)
        if page % 5 == 0:
            log(f"  alchemy page {page} n={len(rows)}")
        key = res.get("pageKey")
        if not key:
            return rows, page, True
        cur = dict(params)
        cur["pageKey"] = key
        time.sleep(0.04)
    return rows, page, False


def fetch_inputs(hashes: list[str]) -> dict[str, dict]:
    out = {}
    for i in range(0, len(hashes), 25):
        chunk = hashes[i : i + 25]
        recs = rpc_batch([("eth_getTransactionByHash", [h]) for h in chunk])
        for h, rec in zip(chunk, recs):
            out[h.lower()] = rec.get("result") or {}
        if i % 200 == 0:
            log(f"  inputs {min(i+25, len(hashes))}/{len(hashes)}")
        time.sleep(0.03)
    return out


def wei_eth(v) -> float:
    try:
        if isinstance(v, str) and v.startswith("0x"):
            return int(v, 16) / 1e18
        return int(str(v or 0), 0) / 1e18
    except Exception:
        return 0.0


def identity():
    info = http_bs(f"/addresses/{SCOUT}") or {}
    native_in = []
    params = {"filter": "to"}
    for _ in range(4):
        data = http_bs(f"/addresses/{SCOUT}/transactions", params) or {}
        for it in data.get("items") or []:
            v = wei_eth(it.get("value"))
            if v > 0:
                frm = it.get("from")
                native_in.append(
                    {
                        "ts": it.get("timestamp"),
                        "eth": round(v, 6),
                        "from": (frm.get("hash") if isinstance(frm, dict) else frm or "").lower(),
                        "hash": it.get("hash"),
                    }
                )
        nxt = data.get("next_page_params")
        if not nxt:
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.1)
    native_in.sort(key=lambda x: x["ts"] or "")
    out = {
        "is_contract": info.get("is_contract"),
        "bal": wei_eth(info.get("coin_balance")),
        "native_in_sample": native_in[:12],
        "native_in_n": len(native_in),
    }
    log(f"identity bal={out['bal']:.4f} native_in_n={out['native_in_n']} first={native_in[:3]}")
    return out


def scout_buys():
    log("=== 476b EIS into caf681 since Aug 14 ===")
    params = {
        "fromBlock": hex(START_BLOCK),
        "toBlock": "latest",
        "fromAddress": SCOUT,
        "toAddress": CAF,
        "category": ["external"],
        "excludeZeroValue": True,
        "order": "asc",
        "maxCount": "0x3e8",
        "withMetadata": True,
    }
    rows, pages, done = alchemy_xfers(params, max_pages=40)
    log(f"  xfers={len(rows)} pages={pages} done={done}")
    hashes = [r["hash"] for r in rows if r.get("hash")]
    txmap = fetch_inputs(hashes)
    buys = []
    sizes = []
    for r in rows:
        h = (r.get("hash") or "").lower()
        tx = txmap.get(h) or {}
        inp = tx.get("input") or ""
        sel = (inp[:10] or "").lower()
        eth = float(r.get("value") or 0)
        sizes.append(eth)
        token = decode_eis_token(inp) if sel == EIS else None
        buys.append(
            {
                "ts": (r.get("metadata") or {}).get("blockTimestamp"),
                "eth": eth,
                "hash": h,
                "selector": sel,
                "token": token,
                "is_eis": sel == EIS,
            }
        )
    first = {}
    for b in buys:
        if not b["token"]:
            continue
        prev = first.get(b["token"])
        if not prev or (b["ts"] or "") < (prev["ts"] or ""):
            first[b["token"]] = b
    def buck(v):
        if v < 0.001:
            return "<0.001"
        if v < 0.003:
            return "0.001-0.003"
        if v < 0.01:
            return "0.003-0.01"
        if v < 0.1:
            return "0.01-0.1"
        if v < 1:
            return "0.1-1"
        return ">=1"
    log(f"  eis={sum(1 for b in buys if b['is_eis'])} unique_tokens={len(first)}")
    log(f"  size {Counter(buck(x) for x in sizes).most_common()}")
    if sizes:
        log(f"  min={min(sizes)} med={sorted(sizes)[len(sizes)//2]} max={max(sizes)}")
    return buys, first


def load_leader_prints():
    """Reuse the already-decoded census-printer EIS from the Remove probe, plus any extra in that file."""
    path = HERE / "out" / "da4bcee-remove" / "aug14_1904_buys.json"
    rows = json.loads(path.read_text())
    # first print per token (earliest)
    first = {}
    for r in rows:
        if not r.get("is_eis") or not r.get("token"):
            continue
        prev = first.get(r["token"])
        if not prev or (r["ts"] or "") < (prev["ts"] or ""):
            first[r["token"]] = r
    log(f"leader unique tokens {len(first)} rows {len(rows)}")
    return rows, first


def join(scout_first: dict, leader_first: dict, scout_buys: list):
    hits_before = []
    hits_after = []
    hits_same = []
    scout_only = 0
    for tok, sb in scout_first.items():
        lb = leader_first.get(tok)
        if not lb:
            scout_only += 1
            continue
        st, lt = parse_ts(sb["ts"]), parse_ts(lb["ts"])
        if not st or not lt:
            continue
        lag_s = (lt - st).total_seconds()
        row = {
            "token": tok,
            "scout_ts": sb["ts"],
            "scout_eth": round(sb["eth"], 6),
            "scout_hash": sb["hash"],
            "leader": lb["leader"],
            "leader_ts": lb["ts"],
            "leader_eth": lb["eth"],
            "leader_hash": lb["hash"],
            "lag_min": round(lag_s / 60, 2),
            "lag_h": round(lag_s / 3600, 3),
        }
        if lag_s > 60:
            hits_before.append(row)
        elif lag_s < -60:
            hits_after.append(row)
        else:
            hits_same.append(row)
    hits_before.sort(key=lambda x: x["lag_h"])
    n_lead = max(len(leader_first), 1)
    n_scout = max(len(scout_first), 1)
    # reverse: of leader tokens, scout was first
    before_toks = {h["token"] for h in hits_before}
    after_toks = {h["token"] for h in hits_after}
    same_toks = {h["token"] for h in hits_same}
    summary = {
        "scout_unique": len(scout_first),
        "leader_unique": len(leader_first),
        "scout_only_no_leader": scout_only,
        "scout_before_leader_n": len(hits_before),
        "scout_after_leader_n": len(hits_after),
        "same_minute_n": len(hits_same),
        "forward_before": round(len(hits_before) / n_scout, 4),
        "reverse_before": round(len(before_toks) / n_lead, 4),
        "reverse_after": round(len(after_toks) / n_lead, 4),
        "reverse_any": round(len(before_toks | after_toks | same_toks) / n_lead, 4),
        "by_leader_before": Counter(h["leader"] for h in hits_before).most_common(),
        "by_leader_after": Counter(h["leader"] for h in hits_after).most_common(),
        "gren": {
            "scout": scout_first.get(GREN),
            "leader": leader_first.get(GREN),
        },
        "fan": {
            "scout": scout_first.get(FAN),
            "leader": leader_first.get(FAN),
        },
    }
    log(json.dumps({k: summary[k] for k in summary if k not in ("gren", "fan")}, indent=2))
    log(f"GREN scout={summary['gren']['scout']} leader={summary['gren']['leader']}")
    log(f"Fan  scout={summary['fan']['scout']} leader={summary['fan']['leader']}")
    log("BEFORE (scout first) sample:")
    for h in hits_before[:20]:
        log(
            f"  {h['leader']:10} scout {h['scout_eth']}ETH {h['scout_ts']}  "
            f"leader {h['leader_eth']} +{h['lag_h']}h  {h['token']}"
        )
    log(f"... {len(hits_before)} before total")
    # how much ETH did scout put in BEFORE vs the spray after
    pre_eth = [h["scout_eth"] for h in hits_before]
    if pre_eth:
        log(f"  before-buy sizes min={min(pre_eth)} med={sorted(pre_eth)[len(pre_eth)//2]} max={max(pre_eth)}")
    after_eth = [h["scout_eth"] for h in hits_after]
    if after_eth:
        log(f"  after-first-buy sizes min={min(after_eth)} med={sorted(after_eth)[len(after_eth)//2]} max={max(after_eth)}")
    # lags for before
    if hits_before:
        lags = [h["lag_h"] for h in hits_before]
        log(f"  before lag_h min={min(lags)} med={sorted(lags)[len(lags)//2]} max={max(lags)}")
        def buck(x):
            if x <= 0.1:
                return "<=6min"
            if x <= 1:
                return "<=1h"
            if x <= 6:
                return "<=6h"
            if x <= 12:
                return "<=12h"
            return ">12h"
        log(f"  before lag buckets {Counter(buck(x) for x in lags)}")
    return summary, hits_before, hits_after, hits_same


def main():
    ident = identity()
    buys, first = scout_buys()
    _, leader_first = load_leader_prints()
    summary, before, after, same = join(first, leader_first, buys)
    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "identity": ident,
        "scout_buys_n": len(buys),
        "summary": summary,
        "before": before,
        "after": after[:40],
        "same": same,
    }
    (OUT / "summary.json").write_text(json.dumps(out, indent=2, default=str))
    (OUT / "scout_first.json").write_text(json.dumps(first, indent=2, default=str))
    log(f"wrote {OUT / 'summary.json'}")


if __name__ == "__main__":
    main()
