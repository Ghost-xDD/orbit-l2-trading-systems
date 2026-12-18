#!/usr/bin/env python3
"""Read-only: GMGN Remove (0xb3df8b7c) → later ≥3 ETH EIS hit rate.

Does not arm, retune, or touch pump/desk senders.
"""
from __future__ import annotations

import json
import os
import time
import urllib.parse
import urllib.request
from collections import Counter, defaultdict
from datetime import datetime, timezone, timedelta
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = HERE / "out" / "da4bcee-remove"
OUT.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-da4bcee-remove/1.0"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
SINK = "0xda4bcee76b29efec9697fcf663601c2042043968"
HARVESTER = "0x692691a4e8376db48c09c3996ec8b2728eca3380"
LOCKER = "0x736d76699c26d0d966744cae304c000d471f7f35"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
GREN = "0x3e8f92e3468cdbc011e41ff544dd567690fafab1"
FAN = "0x6c4f535b41c77d9829c92a21737d899562253607"
EIS = "0x04e45aaf"
HARVEST_SEL = "0xb3df8b7c"
FRT_COUNT_SEL = "0xbe3d4244"  # feeRecipientTokenCount(address)
FRT_AT_SEL = "0xf87981f0"  # feeRecipientTokens(address,uint256)
MIN_ETH = 3.0

PRINTERS = {
    "f4d15": "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d",
    "2b9d16": "0x2b9d165a8b126690ef59390bee41ee44d8043b7e",
    "f1d247": "0xf1d2479f96da5c77c3aae78a0d05f6e668e64e4b",
    "c75f9": "0xc75f9de181e6cb4bd89aa657f28141364309d013",
    "b8d104": "0xb8d1043ae923a0a440b22b062bd0599380810dc3",
    "7f29": "0x7f29800f4e1548446ad19159e47b0be5adac1adf",
    "8569": "0x8569b6806ac5e569a2cbeba2ef20c99915747279",
    "f86e4fd4": "0xf86e4fd40d1ac96d1e7c9244f6ce0821da30702c",
    "619b": "0x619b26184ea96b3df7b2da39e36f345876bf03f4",
    "29d043": "0x29d043addfb3585702c57a180c617bcd629e0b5c",
    "4e75": "0x4e75fa856209c84abf47f5afbb2d4e06dc75dad8",
    "f208": "0xf2081e1d5e657d63f913f2dfea597a348d4ac239",
    "086defa": "0x086defa005905678c3ae01b08980998699910bfb",
    "7b526324": "0x7b526324e372749ecf7f98baf454a843ca64cf63",
}

SWEEPS = [
    {
        "label": "aug14_1904",
        "start": datetime(2026, 8, 14, 19, 4, 0, tzinfo=timezone.utc),
        "end": datetime(2026, 8, 14, 19, 12, 0, tzinfo=timezone.utc),
        "seed_block": 36493000,
    },
    {
        "label": "aug15_0309",
        "start": datetime(2026, 8, 15, 3, 0, 0, tzinfo=timezone.utc),
        "end": datetime(2026, 8, 15, 3, 20, 0, tzinfo=timezone.utc),
        "seed_block": 36782000,  # will be refined from first page if needed
    },
]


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
    return os.environ.get("PUBLIC_RPC") or "https://rpc.mainnet.chain.robinhood.com"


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


def parse_ts(s: str | None) -> datetime | None:
    if not s:
        return None
    return datetime.fromisoformat(s.replace("Z", "+00:00"))


def wei_eth(v) -> float:
    try:
        if isinstance(v, str) and v.startswith("0x"):
            return int(v, 16) / 1e18
        return int(str(v or 0), 0) / 1e18
    except Exception:
        return 0.0


def decode_harvest_tokens(input_hex: str) -> list[str]:
    """0xb3df8b7c(address locker, address[] tokens)."""
    h = (input_hex or "").lower().replace("0x", "")
    if not h.startswith(HARVEST_SEL[2:]) or len(h) < 8 + 64 * 3:
        return []
    body = h[8:]
    n = int(body[128:192], 16)
    if n > 64:
        return []
    out = []
    for i in range(n):
        off = 192 + i * 64
        if off + 64 > len(body):
            break
        out.append("0x" + body[off + 24 : off + 64])
    return out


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


def alchemy_xfers(params: dict, max_pages: int = 8):
    rows = []
    page = 0
    cur = dict(params)
    while page < max_pages:
        page += 1
        res = rpc("alchemy_getAssetTransfers", [cur]) or {}
        batch = res.get("transfers") or []
        rows.extend(batch)
        key = res.get("pageKey")
        if not key:
            return rows, page, True
        cur = dict(params)
        cur["pageKey"] = key
        time.sleep(0.04)
    return rows, page, False


def block_at_or_before(target: datetime) -> int:
    latest = int(rpc("eth_blockNumber", []), 16)
    lo, hi = 1, latest
    best = latest
    for _ in range(42):
        mid = (lo + hi) // 2
        blk = rpc("eth_getBlockByNumber", [hex(mid), False])
        ts = datetime.fromtimestamp(int(blk["timestamp"], 16), tz=timezone.utc)
        if ts <= target:
            best = mid
            lo = mid + 1
        else:
            hi = mid - 1
    return best


def fetch_inputs(hashes: list[str]) -> dict[str, dict]:
    out = {}
    for i in range(0, len(hashes), 25):
        chunk = hashes[i : i + 25]
        recs = rpc_batch([("eth_getTransactionByHash", [h]) for h in chunk])
        for h, rec in zip(chunk, recs):
            out[h.lower()] = rec.get("result") or {}
        time.sleep(0.04)
    return out


def collect_window(start: datetime, end: datetime, seed_block: int) -> list[dict]:
    params = {
        "filter": "from",
        "block_number": seed_block,
        "index": 999999,
        "items_count": 50,
        "hash": "0x" + "1" * 64,
    }
    rows = []
    pages = 0
    past = 0
    start_s = start.strftime("%Y-%m-%dT%H:%M:%S")
    end_s = end.strftime("%Y-%m-%dT%H:%M:%S")
    while pages < 20:
        data = http_bs(f"/addresses/{SINK}/transactions", params) or {}
        items = data.get("items") or []
        pages += 1
        if not items:
            break
        for it in items:
            ts = it.get("timestamp") or ""
            if ts > end_s:
                continue
            if ts < start_s:
                past += 1
                continue
            rows.append(it)
        log(
            f"  page {pages} kept={len(rows)} last={items[-1].get('timestamp')} "
            f"block={items[-1].get('block_number')} methods="
            f"{Counter((x.get('method') or '') for x in items).most_common(4)}"
        )
        if past >= 3:
            break
        nxt = data.get("next_page_params")
        if not nxt:
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)
    log(f"  window items={len(rows)} pages={pages}")
    return rows


def harvest_index(rows: list[dict]) -> dict:
    harvests = []
    token_first = {}
    methods = Counter()
    sizes = Counter()
    for it in rows:
        meth = it.get("method") or ""
        methods[meth] += 1
        if meth != HARVEST_SEL:
            continue
        toks = decode_harvest_tokens(it.get("raw_input") or "")
        sizes[len(toks)] += 1
        ts = it.get("timestamp")
        h = (it.get("hash") or "").lower()
        harvests.append({"ts": ts, "hash": h, "n": len(toks), "tokens": toks})
        for t in toks:
            prev = token_first.get(t)
            if not prev or (ts or "") < (prev["ts"] or ""):
                token_first[t] = {"ts": ts, "hash": h}
    return {
        "harvest_txs": len(harvests),
        "methods": methods.most_common(),
        "batch_sizes": sizes.most_common(),
        "unique_tokens": len(token_first),
        "token_first": token_first,
        "harvests": harvests,
        "gren": token_first.get(GREN),
        "fan": token_first.get(FAN),
    }


def leader_eis(start: datetime, hours: int) -> list[dict]:
    end = start + timedelta(hours=hours)
    start_block = block_at_or_before(start)
    end_block = block_at_or_before(min(end, datetime.now(timezone.utc)))
    log(f"=== EIS {start.isoformat()} +{hours}h blocks {start_block}-{end_block} ===")
    buys = []
    for name, addr in PRINTERS.items():
        params = {
            "fromBlock": hex(start_block),
            "toBlock": hex(end_block),
            "fromAddress": addr,
            "toAddress": CAF,
            "category": ["external"],
            "excludeZeroValue": True,
            "order": "asc",
            "maxCount": "0x3e8",
            "withMetadata": True,
        }
        rows, pages, done = alchemy_xfers(params, max_pages=6)
        fat = [r for r in rows if float(r.get("value") or 0) >= MIN_ETH]
        log(f"  {name}: xfers={len(rows)} ge3={len(fat)} pages={pages} done={done}")
        if not fat:
            continue
        txmap = fetch_inputs([r["hash"] for r in fat if r.get("hash")])
        for r in fat:
            h = (r.get("hash") or "").lower()
            tx = txmap.get(h) or {}
            inp = tx.get("input") or ""
            sel = (inp[:10] or "").lower()
            buys.append(
                {
                    "leader": name,
                    "addr": addr,
                    "eth": float(r.get("value") or 0),
                    "hash": h,
                    "ts": (r.get("metadata") or {}).get("blockTimestamp"),
                    "selector": sel,
                    "token": decode_eis_token(inp) if sel == EIS else None,
                    "is_eis": sel == EIS,
                }
            )
    return buys


def join_hits(idx: dict, buys: list[dict]) -> dict:
    by_tok = defaultdict(list)
    for b in buys:
        if b.get("is_eis") and b.get("token"):
            by_tok[b["token"]].append(b)
    hits = []
    for tok, first in idx["token_first"].items():
        for b in by_tok.get(tok) or []:
            fts, bts = parse_ts(first["ts"]), parse_ts(b["ts"])
            if not fts or not bts:
                continue
            lag_h = (bts - fts).total_seconds() / 3600
            if lag_h < 0:
                continue
            hits.append(
                {
                    "token": tok,
                    "remove_ts": first["ts"],
                    "remove_tx": first["hash"],
                    "leader": b["leader"],
                    "buy_ts": b["ts"],
                    "buy_eth": round(b["eth"], 4),
                    "buy_hash": b["hash"],
                    "lag_h": round(lag_h, 2),
                }
            )
    hits.sort(key=lambda x: (x["lag_h"], x["token"]))
    n = max(idx["unique_tokens"], 1)
    tok12 = {h["token"] for h in hits if h["lag_h"] <= 12}
    tok24 = {h["token"] for h in hits if h["lag_h"] <= 24}
    tok48 = {h["token"] for h in hits if h["lag_h"] <= 48}
    return {
        "hits": hits,
        "hit_tokens": sorted({h["token"] for h in hits}),
        "n12": len(tok12),
        "n24": len(tok24),
        "n48": len(tok48),
        "rate12": round(len(tok12) / n, 4),
        "rate24": round(len(tok24) / n, 4),
        "rate48": round(len(tok48) / n, 4),
        "leaders": Counter(h["leader"] for h in hits).most_common(),
        "lags": [h["lag_h"] for h in hits],
    }


def pad_addr(a: str) -> str:
    return a.lower().replace("0x", "").zfill(64)


def frt_count(block_hex: str) -> int:
    data = FRT_COUNT_SEL + pad_addr(SINK)
    raw = rpc("eth_call", [{"to": LOCKER, "data": data}, block_hex])
    return int(raw, 16) if raw and raw != "0x" else 0


def frt_slice(block_hex: str, start: int, n: int) -> list[str]:
    calls = []
    for i in range(start, start + n):
        data = FRT_AT_SEL + pad_addr(SINK) + f"{i:064x}"
        calls.append(("eth_call", [{"to": LOCKER, "data": data}, block_hex]))
    out = []
    for i in range(0, len(calls), 40):
        recs = rpc_batch(calls[i : i + 40])
        for rec in recs:
            raw = rec.get("result") or "0x"
            if raw in ("0x", "0x" + "0" * 64):
                out.append("0x" + "0" * 40)
            else:
                out.append("0x" + raw[-40:])
        time.sleep(0.03)
    return out


def b8_peek() -> dict:
    log("=== b8d104 peek ===")
    methods = Counter()
    eis = []
    sel_4d = []
    n = 0
    params = {"filter": "from"}
    for _ in range(25):
        data = http_bs(f"/addresses/{PRINTERS['b8d104']}/transactions", params) or {}
        items = data.get("items") or []
        if not items:
            break
        for it in items:
            n += 1
            method = it.get("method") or ""
            methods[method] += 1
            val = wei_eth(it.get("value"))
            raw = (it.get("raw_input") or "").lower()
            sel = raw[:10] if raw.startswith("0x") else ""
            row = {"ts": it.get("timestamp"), "eth": round(val, 4), "hash": it.get("hash"), "method": method}
            if method == "exactInputSingle" and val >= 3:
                eis.append(row)
            if sel == "0x4d819a2a" or method == "0x4d819a2a":
                sel_4d.append(row)
        nxt = data.get("next_page_params")
        if not nxt:
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.1)
    log(f"  txs={n} methods={methods.most_common(10)}")
    log(f"  EIS>=3 n={len(eis)} last={eis[:5]}")
    log(f"  0x4d819a2a n={len(sel_4d)} last={sel_4d[:5]}")
    return {"n": n, "methods": methods.most_common(), "eis_ge3": eis, "sel_4d819a2a": sel_4d}


def main():
    b8 = b8_peek()
    (OUT / "b8d104_peek.json").write_text(json.dumps(b8, indent=2, default=str))

    # refine aug15 seed from a recent harvest if the constant is stale
    latest = int(rpc("eth_blockNumber", []), 16)
    log(f"latest block {latest}")
    SWEEPS[1]["seed_block"] = latest

    results = []
    for spec in SWEEPS:
        log(f"\n=== {spec['label']} {spec['start']} .. {spec['end']} seed={spec['seed_block']} ===")
        rows = collect_window(spec["start"], spec["end"], spec["seed_block"])
        idx = harvest_index(rows)
        log(
            f"  harvest_txs={idx['harvest_txs']} unique={idx['unique_tokens']} "
            f"batches={idx['batch_sizes']} gren={idx['gren']} fan={idx['fan']}"
        )
        buys = leader_eis(spec["start"], hours=48)
        joined = join_hits(idx, buys)
        log(
            f"  HIT unique tokens 12h={joined['n12']}/{idx['unique_tokens']} "
            f"24h={joined['n24']} 48h={joined['n48']} leaders={joined['leaders']}"
        )
        for h in joined["hits"]:
            log(
                f"    {h['leader']:10} +{h['lag_h']:6.2f}h {h['buy_eth']}ETH "
                f"{h['token']} remove={h['remove_ts']} buy={h['buy_ts']}"
            )
        block_hex = hex(spec["seed_block"])
        # use a harvest tx block if we have one
        if idx["harvests"]:
            h0 = idx["harvests"][len(idx["harvests"]) // 2]["hash"]
            tx = rpc("eth_getTransactionByHash", [h0]) or {}
            if tx.get("blockNumber"):
                block_hex = tx["blockNumber"]
        count = frt_count(block_hex)
        log(f"  feeRecipientTokenCount(da4bcee) @ {block_hex} = {count}")
        sample_n = min(40, count)
        head = frt_slice(block_hex, 0, sample_n) if sample_n else []
        tail = frt_slice(block_hex, max(count - sample_n, 0), sample_n) if count > sample_n else []
        sweep_set = set(idx["token_first"])
        head_in = sum(1 for t in head if t in sweep_set)
        tail_in = sum(1 for t in tail if t in sweep_set)
        # sequential? first harvest batch vs FRT[0:20]
        first_batch = []
        last_batch = []
        if idx["harvests"]:
            ordered = sorted(idx["harvests"], key=lambda x: x["ts"] or "")
            first_batch = ordered[0]["tokens"]
            last_batch = ordered[-1]["tokens"]
        frt0 = frt_slice(block_hex, 0, 20) if count >= 20 else head
        seq_head = first_batch == frt0 if frt0 and first_batch else False
        note = {
            "frt_count": count,
            "sweep_unique": idx["unique_tokens"],
            "ratio": round(idx["unique_tokens"] / count, 4) if count else None,
            "head40_in_sweep": head_in,
            "tail40_in_sweep": tail_in,
            "first_batch_eq_frt0_20": seq_head,
            "first_batch": first_batch,
            "frt0_20": frt0,
            "last_batch": last_batch,
            "looks_like": (
                "full_walk"
                if count and abs(idx["unique_tokens"] - count) <= 5
                else (
                    "chunk_of_bag"
                    if count and idx["unique_tokens"] > 200
                    else ("chosen_subset" if idx["unique_tokens"] else "empty")
                )
            ),
        }
        log(f"  FRT note {json.dumps({k: note[k] for k in ('frt_count','sweep_unique','ratio','looks_like','first_batch_eq_frt0_20','head40_in_sweep','tail40_in_sweep')})}")
        rec = {
            "label": spec["label"],
            "window": [spec["start"].isoformat(), spec["end"].isoformat()],
            "harvest_txs": idx["harvest_txs"],
            "unique_tokens": idx["unique_tokens"],
            "batch_sizes": idx["batch_sizes"],
            "methods": idx["methods"],
            "gren": idx["gren"],
            "fan": idx["fan"],
            "join": {k: joined[k] for k in joined if k != "hits"},
            "hits": joined["hits"],
            "frt": note,
            "eis_n": len(buys),
            "eis_eis": sum(1 for b in buys if b["is_eis"]),
        }
        results.append(rec)
        (OUT / f"{spec['label']}_tokens.json").write_text(json.dumps(idx["token_first"], indent=2))
        (OUT / f"{spec['label']}_buys.json").write_text(json.dumps(buys, indent=2))

    summary = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "b8d104": {
            "n": b8["n"],
            "methods": b8["methods"][:12],
            "eis_ge3_n": len(b8["eis_ge3"]),
            "sel_4d819a2a_n": len(b8["sel_4d819a2a"]),
            "eis_ge3_head": b8["eis_ge3"][:8],
            "sel_4d_head": b8["sel_4d819a2a"][:8],
        },
        "sweeps": results,
    }
    (OUT / "summary.json").write_text(json.dumps(summary, indent=2, default=str))
    log(f"\nwrote {OUT / 'summary.json'}")


if __name__ == "__main__":
    main()
