#!/usr/bin/env python3
"""Read-only: how leaders pick the next parked token.

Does not arm anyone.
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
OUT = HERE / "out" / "leader-pick"
OUT.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-leader-pick/1.0"
PONS = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
B8 = "0xb8d1043ae923a0a440b22b062bd0599380810dc3"
EIS = "0x04e45aaf"
SEL_4D = "0x4d819a2a"

# Known desk graph (sleeper + industrial + hoppers). Launch-from join.
GRAPH = {
    "0xc62c16c8f4cbbfa321996f17182637feeaf29c7e": "c62c16c8 f4-origin",
    "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d": "f4d15",
    "0x2b9d165a8b126690ef59390bee41ee44d8043b7e": "2b9d16",
    "0x3a5796375171ab915a7a7799a95c67769d26ab5b": "3a5796 2b-parent",
    "0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff": "777a",
    "0x24f81fed941938f320cdd3aaf5e9301f1665654b": "24f81",
    "0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6": "7e35",
    "0xa37e33748b54a8bf6b2cbd15f81cf6041c9e7e43": "a37e jul27",
    "0x4df5b5d519743274543e695fe5097dddace17129": "4df5 jul27",
    "0x30adf7c3f41c8899fa5e03ff009df18f0449773a": "30adf7 jul27",
    "0x83b57a5694d28978723c08a5e8d1359f32167e93": "83b57 jul27",
    "0x610e95751a3aa0d10d1439662360a93248e206c7": "610e jul27",
    "0x4c1e2f7847": "4c1e 2b-leftover",
    "0xa230986051d42d7db1a83a163692e82a9b16245e": "a230",
    "0x8afa869e6fc12a9b93d672cf0b06c87415cac421": "8afa",
    "0xc75f9de181e6cb4bd89aa657f28141364309d013": "c75f9",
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
    raise SystemExit("no RPC")


RPC = load_rpc()


def rpc(method, params, retries=8):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                RPC, data=body, headers={"Content-Type": "application/json", "User-Agent": UA}, method="POST"
            )
            with urllib.request.urlopen(req, timeout=60) as resp:
                data = json.loads(resp.read())
            if data.get("error"):
                raise RuntimeError(data["error"])
            return data.get("result")
        except Exception as e:
            last = e
            time.sleep((1.6 if getattr(e, "code", None) == 429 else 0.35) * (i + 1))
    raise RuntimeError(last)


def rpc_batch(calls, retries=6):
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
            time.sleep(0.5 * (i + 1))
    raise RuntimeError(last)


def http_bs(path, params=None, retries=6):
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
            time.sleep(1.0 * (i + 1))
    raise last


def decode_eis_token(inp: str) -> str | None:
    h = (inp or "").lower().replace("0x", "")
    if len(h) < 8 + 64 * 7 or not h.startswith(EIS[2:]):
        return None
    body = h[8:]
    token_in = "0x" + body[24:64]
    token_out = "0x" + body[64 + 24 : 128]
    return token_out if token_in == WETH else token_in


def addrs_in_calldata(inp: str) -> list[str]:
    h = (inp or "").lower().replace("0x", "")
    if len(h) < 8:
        return []
    body = h[8:]
    out = []
    for i in range(0, len(body) - 63, 64):
        a = "0x" + body[i + 24 : i + 64]
        if a != "0x" + "0" * 40:
            out.append(a)
    return out


def lab(a: str) -> str:
    a = (a or "").lower()
    if a in GRAPH:
        return GRAPH[a]
    for k, v in GRAPH.items():
        if len(k) >= 10 and a.startswith(k):
            return v
    return a[:12]


def peek_4d():
    log("=== 0x4d819a2a decode (b8, last Aug 14 dust) ===")
    # from peek json
    peek = json.loads((HERE / "out" / "da4bcee-remove" / "b8d104_peek.json").read_text())
    rows = peek.get("sel_4d819a2a") or []
    hashes = [r["hash"] for r in rows[:8] if r.get("hash")]
    recs = rpc_batch([("eth_getTransactionByHash", [h]) for h in hashes])
    out = []
    for h, rec in zip(hashes, recs):
        tx = rec.get("result") or {}
        inp = tx.get("input") or ""
        to = (tx.get("to") or "").lower()
        val = int(tx.get("value") or "0x0", 16) / 1e18
        addrs = addrs_in_calldata(inp)
        row = {"hash": h, "to": to, "eth": val, "input_len": len(inp), "addrs": addrs[:12], "sel": inp[:10]}
        out.append(row)
        log(f"  to={to[:12]} eth={val:.4f} len={len(inp)} addrs={addrs[:6]}")
    (OUT / "sel_4d.json").write_text(json.dumps(out, indent=2))
    return out


def b8_session_preimage():
    """b8 txs immediately before each fat EIS today — picker call?"""
    log("=== b8 from-txs: method sequence around fat EIS ===")
    params = {"filter": "from"}
    items = []
    for _ in range(8):
        data = http_bs(f"/addresses/{B8}/transactions", params) or {}
        batch = data.get("items") or []
        items.extend(batch)
        nxt = data.get("next_page_params")
        if not nxt or not batch:
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)
    # chronological
    items = list(reversed(items))
    seq = []
    for it in items:
        val = int(it.get("value") or 0) / 1e18
        raw = it.get("raw_input") or ""
        tok = decode_eis_token(raw) if (it.get("method") == "exactInputSingle") else None
        seq.append(
            {
                "ts": it.get("timestamp"),
                "method": it.get("method"),
                "eth": round(val, 4),
                "to": ((it.get("to") or {}).get("hash") if isinstance(it.get("to"), dict) else it.get("to") or "")[:16],
                "token": tok,
                "hash": it.get("hash"),
            }
        )
    # print windows: 3 txs before each fat EIS
    log("  windows before EIS>=3:")
    for i, s in enumerate(seq):
        if s["method"] == "exactInputSingle" and s["eth"] >= 3:
            prev = seq[max(0, i - 4) : i]
            log(
                f"    {s['ts']} {s['eth']} tok={s['token']}  prev={[ (p['ts'][11:19] if p['ts'] else '', p['method'], p['eth']) for p in prev ]}"
            )
    (OUT / "b8_seq.json").write_text(json.dumps(seq, indent=2))
    return seq


def launch_from_for_tokens(tokens: list[str]) -> dict[str, dict]:
    from concurrent.futures import ThreadPoolExecutor, as_completed

    log(f"=== launch from for {len(tokens)} tokens ===")
    order = []

    def one(tok: str):
        info = http_bs(f"/addresses/{tok}") or {}
        return tok.lower(), info.get("creation_transaction_hash")

    with ThreadPoolExecutor(max_workers=8) as ex:
        futs = [ex.submit(one, tok) for tok in tokens]
        for fut in as_completed(futs):
            try:
                tok, h = fut.result()
            except Exception as e:
                log(f"  fail {e}")
                continue
            if h:
                order.append((tok, h))
    hashes = [h for _, h in order]
    txmap = {}
    for i in range(0, len(hashes), 25):
        chunk = hashes[i : i + 25]
        recs = rpc_batch([("eth_getTransactionByHash", [h]) for h in chunk])
        for h, rec in zip(chunk, recs):
            txmap[h.lower()] = rec.get("result") or {}
        time.sleep(0.04)
    out = {}
    for tok, h in order:
        tx = txmap.get(h.lower()) or {}
        frm = (tx.get("from") or "").lower()
        out[tok] = {
            "create_tx": h,
            "from": frm,
            "lab": lab(frm),
            "block": tx.get("blockNumber"),
            "input_sel": (tx.get("input") or "")[:10],
        }
    cnt = Counter(v["lab"] for v in out.values())
    log(f"  launch_from {cnt.most_common(20)}")
    return out


def creator_walk(creator: str, printed: dict[str, str]):
    """All Jul-27-ish from-txs of creator to Pons factory vs which got printed."""
    log(f"=== creator walk {creator} ===")
    params = {
        "fromBlock": hex(20_000_000),
        "toBlock": hex(40_000_000),
        "fromAddress": creator,
        "toAddress": PONS,
        "category": ["external"],
        "order": "asc",
        "maxCount": "0x3e8",
        "withMetadata": True,
        "excludeZeroValue": False,
    }
    rows = []
    cur = dict(params)
    for page in range(8):
        res = rpc("alchemy_getAssetTransfers", [cur]) or {}
        batch = res.get("transfers") or []
        rows.extend(batch)
        key = res.get("pageKey")
        if not key:
            break
        cur = dict(params)
        cur["pageKey"] = key
        time.sleep(0.05)
    log(f"  pons launches xfers={len(rows)}")
    hashes = [r["hash"] for r in rows if r.get("hash")]
    txmap = {}
    for i in range(0, len(hashes), 20):
        chunk = hashes[i : i + 20]
        recs = rpc_batch([("eth_getTransactionReceipt", [h]) for h in chunk])
        for h, rec in zip(chunk, recs):
            txmap[h.lower()] = rec.get("result") or {}
        time.sleep(0.04)
    launched = []
    for r in rows:
        rec = txmap.get((r.get("hash") or "").lower()) or {}
        # first contract created, or TokenLaunched topic
        created = None
        for logrow in rec.get("logs") or []:
            # token contract often in topic
            pass
        if rec.get("contractAddress"):
            created = rec["contractAddress"].lower()
        # Pons factory create: look for logs address = new token? receipt contractAddress is factory.
        # Parse logs: many tokens emit Transfer from 0. Take first log address that isn't factory/weth.
        if not created:
            for lg in rec.get("logs") or []:
                addr = (lg.get("address") or "").lower()
                if addr and addr not in {PONS.lower(), WETH, CAF}:
                    created = addr
                    break
        ts = (r.get("metadata") or {}).get("blockTimestamp")
        launched.append({"ts": ts, "hash": r.get("hash"), "token": created, "printed": printed.get(created or "")})
    n_print = sum(1 for x in launched if x["printed"])
    log(f"  launched={len(launched)} later_printed={n_print}")
    # order: printed subsequence vs launch index
    idx = {x["token"]: i for i, x in enumerate(launched) if x["token"]}
    printed_idx = sorted((idx[t], t, printed[t]) for t in printed if t in idx)
    log(f"  print order vs launch index: {printed_idx[:20]}")
    monotonic = all(printed_idx[i][0] < printed_idx[i + 1][0] for i in range(len(printed_idx) - 1)) if len(printed_idx) > 1 else None
    log(f"  launch-index monotonic in print time? {monotonic}")
    return launched, printed_idx, monotonic


def main():
    peek_4d()
    b8_session_preimage()

    buys = json.loads((HERE / "out" / "da4bcee-remove" / "aug14_1904_buys.json").read_text())
    # unique token -> first print
    first = {}
    for r in buys:
        if r.get("is_eis") and r.get("token"):
            prev = first.get(r["token"])
            if not prev or (r["ts"] or "") < (prev["ts"] or ""):
                first[r["token"]] = r

    # launch-from for printed tokens: do in chunks of 40 to not die
    toks = list(first.keys())
    log(f"  chunk 0-{len(toks)}")
    launch = launch_from_for_tokens(toks)

    by_leader = defaultdict(Counter)
    for tok, meta in launch.items():
        leader = first[tok]["leader"]
        by_leader[leader][meta["lab"]] += 1
    log("=== launch_from by printer ===")
    for leader, cnt in by_leader.items():
        log(f"  {leader}: {cnt.most_common(8)}")

    # pick the creator that launched the most of b8's prints, walk that list
    b8_toks = {t: first[t]["ts"] for t, r in first.items() if r["leader"] == "b8d104"}
    b8_creators = Counter(launch[t]["from"] for t in b8_toks if t in launch)
    log(f"b8 creators {b8_creators.most_common(8)}")
    walk = None
    if b8_creators:
        top, n = b8_creators.most_common(1)[0]
        printed_for = {t: first[t]["ts"] for t in b8_toks if launch.get(t, {}).get("from") == top}
        walk = creator_walk(top, printed_for)

    out = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "launch_n": len(launch),
        "launch_from_counts": Counter(v["lab"] for v in launch.values()).most_common(),
        "by_leader": {k: v.most_common() for k, v in by_leader.items()},
        "b8_creators": b8_creators.most_common(),
    }
    (OUT / "summary.json").write_text(json.dumps(out, indent=2, default=str))
    (OUT / "launch_from.json").write_text(json.dumps(launch, indent=2))
    log(f"wrote {OUT / 'summary.json'}")


if __name__ == "__main__":
    main()
