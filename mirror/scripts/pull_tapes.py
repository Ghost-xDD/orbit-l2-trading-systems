#!/usr/bin/env python3
"""30d sent-tx tapes for every rostered leader. Never prints RPC URLs or keys.

Usage: python3 scripts/pull_tapes.py [out_dir] [tag ...]   (default: all tags)
"""
from __future__ import annotations

import json
import os
import sys
import time
import urllib.request
from collections import Counter
from pathlib import Path

LEADERS = {
    "d20dd65": "0xd20dd65c55188862eaa022009102d2438a8691d6",
    "4d96": "0x4d9644d05fe2123b4eafa8d7fd31b0ea430726f3",
    "2fd1": "0x2fd1887e5d99014cb0b8884f06560ed20d65003d",
    "547dd6": "0x547dd6e4b0296446837d15776e1d9318ba20824f",
    "3a13": "0x3a1345bc81e8479438234826f52e885f6817e4ef",
    "e90c": "0xe90c0a6c84125e82b1f8f5f3167953e73338f964",
}
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
USDG = "0x5fc5360d0400a0fd4f2af552add042d716f1d168"
UR = "0x8876789976decbfcbbbe364623c63652db8c0904"
UR2 = "0x53bf6b0684ec7ef91e1387da3d1a1769bc5a6f77"
GMGN = "0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
CAF2 = "0x56b2e2ee0487223663b458cf3492bccbe04536f2"
PERMIT2 = "0x000000000022d473030f116ddee9f6b43ac78ba3"
IGNORE_SEL = {
    "0xa9059cbb",
    "0x095ea7b3",
    "0xd505accf",
    "0x1794958f",
    "0xa3443faa",
    "0x092e8fa4",
    "0x0193b9fc",
    "0x49290c1c",
    "0x87201b41",
    "0x3fb17519",
}
BLOCKS_PER_DAY = 864_000


def load_rpc() -> str:
    env = os.environ.get("ALCHEMY_RPC") or os.environ.get("ALCHEMY_URL")
    if env:
        return env.strip()
    for p in (
        Path(__file__).resolve().parents[1] / ".env",
        Path(__file__).resolve().parents[2] / "core" / ".env",
    ):
        if not p.is_file():
            continue
        for line in p.read_text().splitlines():
            line = line.strip()
            if line.startswith("ALCHEMY_RPC=") or line.startswith("ALCHEMY_URL="):
                return line.split("=", 1)[1].strip().strip('"').strip("'")
    raise SystemExit("ALCHEMY_RPC not set (env or core/.env). Do not print the value.")


def _post(url: str, payload) -> object:
    body = json.dumps(payload).encode()
    last = None
    for i in range(6):
        try:
            req = urllib.request.Request(
                url,
                data=body,
                headers={"Content-Type": "application/json", "User-Agent": "mirror-tapes/1"},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=60) as resp:
                return json.loads(resp.read())
        except Exception as e:
            last = e
            time.sleep(0.4 * (i + 1))
    raise RuntimeError("rpc post failed") from last


def rpc(url: str, method: str, params):
    data = _post(url, {"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    if not isinstance(data, dict):
        raise RuntimeError("rpc: expected object")
    if data.get("error"):
        raise RuntimeError(data["error"])
    return data.get("result")


def rpc_batch_txs(url: str, hashes: list[str]) -> list[dict | None]:
    payload = [
        {"jsonrpc": "2.0", "id": i, "method": "eth_getTransactionByHash", "params": [h]}
        for i, h in enumerate(hashes)
    ]
    data = _post(url, payload)
    if isinstance(data, dict) and data.get("error"):
        raise RuntimeError(data["error"])
    if not isinstance(data, list):
        raise RuntimeError("batch: expected list")
    by_id = {item.get("id"): item for item in data if isinstance(item, dict)}
    out: list[dict | None] = []
    for i in range(len(hashes)):
        item = by_id.get(i) or {}
        if item.get("error"):
            raise RuntimeError(item["error"])
        out.append(item.get("result"))
    return out


def xfers(url: str, leader: str, category: list[str], from_block: int) -> list[dict]:
    rows, page, seen = [], None, set()
    while True:
        params = {
            "fromAddress": leader,
            "category": category,
            "order": "desc",
            "maxCount": "0x3e8",
            "fromBlock": hex(from_block),
            "toBlock": "latest",
            "withMetadata": True,
        }
        if page:
            params["pageKey"] = page
        res = rpc(url, "alchemy_getAssetTransfers", [params]) or {}
        for row in res.get("transfers") or []:
            h = (row.get("hash") or "").lower()
            if h and h not in seen:
                seen.add(h)
                rows.append(row)
        page = res.get("pageKey")
        if not page:
            break
        time.sleep(0.05)
    return rows


def classify_row(t: dict, xfer_by_hash: dict[str, list[dict]]) -> str:
    inp = (t.get("input") or "0x").lower()
    sel = inp[:10] if len(inp) >= 10 else "0x"
    to = (t.get("to") or "").lower()
    if sel in IGNORE_SEL or to == PERMIT2:
        return "ignore"
    if inp in ("0x", "0x0"):
        return "ignore"
    xlist = xfer_by_hash.get((t.get("hash") or t.get("tx_hash") or "").lower(), [])
    assets = {(x.get("asset") or "").upper() for x in xlist}
    addrs = {
        ((x.get("rawContract") or {}).get("address") or "").lower()
        for x in xlist
    }
    funding = {WETH, USDG, "", "eth", "weth", "usdg"}
    meme_moved = any(
        (a.lower() not in funding) and (ad not in {WETH, USDG, ""})
        for a, ad in zip(assets, addrs)
    )
    if to in {UR, UR2, GMGN, CAF, CAF2} or sel in {
        "0x3593564c",
        "0x4d819a2a",
        "0x04e45aaf",
        "0x414bf389",
        "0xac9650d8",
        "0x686399cb",
        "0x75154d70",
        "0x39ecce49",
        "0x08c1284c",
    }:
        return "swap"
    return "swap" if meme_moved else "ignore"


def funding_guess(t: dict, xlist: list[dict]) -> str:
    if int(t.get("value") or "0") > 0:
        return "native"
    for x in xlist:
        ad = ((x.get("rawContract") or {}).get("address") or "").lower()
        if ad == USDG:
            return "usdg"
        if ad == WETH:
            return "weth"
    return "other"


def pull_one(url: str, tag: str, leader: str, out: Path, from_block: int) -> dict:
    leader = leader.lower()
    print(f"{tag} pull start", flush=True)
    ext = xfers(url, leader, ["external"], from_block)
    erc = xfers(url, leader, ["erc20"], from_block)
    by_hash: dict[str, list[dict]] = {}
    hashes = []
    seen = set()
    for row in ext + erc:
        h = (row.get("hash") or "").lower()
        if not h:
            continue
        by_hash.setdefault(h, []).append(row)
        if h not in seen:
            seen.add(h)
            hashes.append(h)
    print(f"{tag} unique hashes={len(hashes)}", flush=True)
    rows = []
    batch = 80
    for i in range(0, len(hashes), batch):
        chunk = hashes[i : i + batch]
        last = None
        txs = None
        for attempt in range(6):
            try:
                txs = rpc_batch_txs(url, chunk)
                break
            except Exception as e:
                last = e
                time.sleep(0.5 * (attempt + 1))
        if txs is None:
            raise RuntimeError("batch getTransactionByHash failed") from last
        for t in txs:
            if not t or (t.get("from") or "").lower() != leader:
                continue
            value = t.get("value") or "0x0"
            wei = (
                str(int(value, 16))
                if isinstance(value, str) and value.startswith("0x")
                else str(value)
            )
            rec = {
                "tx_hash": t["hash"],
                "from": t["from"],
                "to": t.get("to") or "",
                "value": wei,
                "input": t.get("input") or "0x",
            }
            rec["class"] = classify_row(rec, by_hash)
            rows.append(rec)
        done = min(i + batch, len(hashes))
        print(f"{tag} fetched {done}/{len(hashes)} kept {len(rows)}", flush=True)
        time.sleep(0.05)
    dest = out / f"leader_{tag}_30d.jsonl"
    with dest.open("w") as f:
        for rec in rows:
            f.write(json.dumps(rec) + "\n")
    swaps = [r for r in rows if r["class"] == "swap"]
    by_sel, by_to, fund = Counter(), Counter(), Counter()
    n_ur = n_gmgn = n_caf = n_ur2 = n_x39 = n_sigma = 0
    for r in swaps:
        inp = (r["input"] or "").lower()
        sel = inp[:10] if len(inp) >= 10 else "0x"
        to = (r["to"] or "").lower()
        by_sel[sel] += 1
        by_to[to] += 1
        fund[funding_guess(r, by_hash.get(r["tx_hash"].lower(), []))] += 1
        if sel == "0x3593564c" and to == UR:
            n_ur += 1
        if sel == "0x3593564c" and to == UR2:
            n_ur2 += 1
        if sel == "0x4d819a2a":
            n_gmgn += 1
        if to in {CAF, CAF2}:
            n_caf += 1
        if sel == "0x39ecce49":
            n_x39 += 1
        if sel == "0x08c1284c":
            n_sigma += 1
    meta = {
        "leader": leader,
        "from_block": from_block,
        "n_txs": len(rows),
        "n_swap": len(swaps),
        "n_ignore": len(rows) - len(swaps),
        "n_ur": n_ur,
        "n_ur2": n_ur2,
        "n_gmgn": n_gmgn,
        "n_caf681": n_caf,
        "n_x39": n_x39,
        "n_sigma": n_sigma,
        "by_sel": by_sel.most_common(),
        "by_to": by_to.most_common(20),
        "funding_guess": dict(fund),
    }
    (out / f"leader_{tag}_30d_meta.json").write_text(json.dumps(meta, indent=2))
    print(
        f"{tag} wrote {len(rows)} txs swap={len(swaps)} ignore={meta['n_ignore']} "
        f"ur={n_ur} gmgn={n_gmgn} caf={n_caf} ur2={n_ur2} x39={n_x39} sigma={n_sigma}",
        flush=True,
    )
    print(f"{tag} funding_guess", dict(fund), flush=True)
    print(f"{tag} top sel", by_sel.most_common(12), flush=True)
    if len(rows) == 0:
        raise SystemExit(f"{tag}: n_txs is 0")
    return meta


def main() -> None:
    out = Path(sys.argv[1] if len(sys.argv) > 1 else "mirror/testdata")
    out.mkdir(parents=True, exist_ok=True)
    tags = sys.argv[2:] or list(LEADERS)
    unknown = [t for t in tags if t not in LEADERS]
    if unknown:
        raise SystemExit(f"unknown tag(s) {unknown}; valid: {sorted(LEADERS)}")
    url = load_rpc()
    latest = int(rpc(url, "eth_blockNumber", []), 16)
    from_block = max(0, latest - 30 * BLOCKS_PER_DAY)
    print(f"latest={latest} from_block={from_block} (30d)", flush=True)
    for tag in tags:
        pull_one(url, tag, LEADERS[tag], out, from_block)


if __name__ == "__main__":
    main()
