#!/usr/bin/env python3
"""Leader-book validation for pulse (f4d15 / 2b9d16). Read-only."""

from __future__ import annotations

import json
import os
import statistics
import time
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

OUT = Path(__file__).resolve().parent / "out" / "pulse-validate"
OUT.mkdir(parents=True, exist_ok=True)

LEADERS = {
    "f4d15": "0xF4d15778275aDC34a16890c08e6ae5D21d8ecf8d",
    "2b9d16": "0x2b9D165A8b126690ef59390BEe41Ee44d8043B7E",
}
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
FACTORY = "0x1f7d7550b1b028f7571e69a784071f0205fd2efa"
RPC = os.environ.get("PUBLIC_RPC") or "https://rpc.mainnet.chain.robinhood.com"
SWAP_TOPIC = "0xc42079f94a6350d7e6235f29174924f928cc2ac818eb64fed80007e309d47fc8"
GET_POOL_SEL = "0x1698ee82"  # getPool(address,address,uint24)


def get_json(url: str, timeout: int = 25):
    req = urllib.request.Request(
        url, headers={"Accept": "application/json", "User-Agent": "Mozilla/5.0"}
    )
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.load(r)


def rpc(method: str, params):
    payload = json.dumps(
        {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
    ).encode()
    req = urllib.request.Request(
        RPC,
        data=payload,
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=25) as r:
        d = json.load(r)
    if d.get("error"):
        raise RuntimeError(d["error"])
    return d["result"]


def parse_ts(s: str) -> datetime:
    return datetime.fromisoformat(s.replace("Z", "+00:00"))


def eth_val(it) -> float:
    try:
        return int(it.get("value") or 0) / 1e18
    except Exception:
        return 0.0


def token_from_tx(it) -> str | None:
    for tt in it.get("token_transfers") or []:
        tok = tt.get("token") or {}
        h = (tok.get("address") or tok.get("hash") or "").lower()
        if h and h != "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee" and h != WETH:
            return h
    dec = it.get("decoded_input") or {}
    for p in dec.get("parameters") or []:
        name = (p.get("name") or "").lower()
        if name in ("tokenout", "token", "token_out"):
            v = (p.get("value") or "").lower()
            if v and v != WETH:
                return v
    return None


def all_txs(addr: str, pages: int = 12):
    url = f"https://robinhoodchain.blockscout.com/api/v2/addresses/{addr}/transactions"
    items = []
    for _ in range(pages):
        d = get_json(url)
        items.extend(d.get("items") or [])
        nxt = d.get("next_page_params")
        if not nxt:
            break
        qs = "&".join(f"{k}={urllib.parse.quote(str(v))}" for k, v in nxt.items())
        url = f"https://robinhoodchain.blockscout.com/api/v2/addresses/{addr}/transactions?{qs}"
        time.sleep(0.12)
    return items


def pair_holds(items):
    items = sorted(items, key=lambda x: x.get("timestamp") or "")
    pending = None
    holds = []
    for it in items:
        method = it.get("method") or ""
        ts = it.get("timestamp")
        val = eth_val(it)
        tok = token_from_tx(it)
        if method == "exactInputSingle" and val >= 3:
            if pending:
                holds.append({**pending, "sell_ts": None, "hold_s": None, "unpaired": True})
            pending = {
                "buy_ts": ts,
                "buy_eth": val,
                "token": tok,
                "buy_hash": it.get("hash"),
                "buy_block": (it.get("block") or it.get("block_number")),
            }
        elif method == "multicall" and pending:
            hold = (parse_ts(ts) - parse_ts(pending["buy_ts"])).total_seconds()
            holds.append(
                {
                    **pending,
                    "sell_ts": ts,
                    "hold_s": hold,
                    "unpaired": False,
                    "sell_hash": it.get("hash"),
                }
            )
            pending = None
    if pending:
        holds.append({**pending, "sell_ts": None, "hold_s": None, "unpaired": True})
    return holds


def pct(xs, p):
    if not xs:
        return None
    i = int(round((len(xs) - 1) * p))
    return xs[i]


def survival(holds, clocks):
    paired = [h["hold_s"] for h in holds if h.get("hold_s") is not None]
    n = len(paired)
    out = {}
    for t in clocks:
        still = sum(1 for s in paired if s > t)
        out[t] = {"n_still": still, "pct": still / n if n else 0, "n": n}
    return out


def fetch_tx(h: str):
    return get_json(f"https://robinhoodchain.blockscout.com/api/v2/transactions/{h}")


def fetch_internals(h: str):
    try:
        d = get_json(
            f"https://robinhoodchain.blockscout.com/api/v2/transactions/{h}/internal-transactions"
        )
        return d.get("items") or d if isinstance(d, dict) else []
    except Exception:
        return []


def token_amount(tt) -> float | None:
    tot = tt.get("total") or {}
    raw = tot.get("value")
    dec = int((tt.get("token") or {}).get("decimals") or tot.get("decimals") or 18)
    try:
        return int(raw) / 10**dec
    except Exception:
        return None


def summarize_swap_tx(tx: dict, leader: str) -> dict:
    leader = leader.lower()
    weth = WETH.lower()
    token_in = token_out = None
    tokens = None
    weth_amt = None
    for tt in tx.get("token_transfers") or []:
        tok = ((tt.get("token") or {}).get("address") or "").lower()
        amt = token_amount(tt)
        fr = ((tt.get("from") or {}).get("hash") or "").lower()
        to = ((tt.get("to") or {}).get("hash") or "").lower()
        if tok == weth:
            weth_amt = amt
        elif tok:
            tokens = amt
            if fr == leader:
                token_in = tok
            if to == leader:
                token_out = tok
    internals = []
    eth_to_leader = 0.0
    return {
        "ts": tx.get("timestamp"),
        "method": tx.get("method"),
        "value_eth": int(tx.get("value") or 0) / 1e18,
        "token_out": token_out,
        "token_in": token_in,
        "tokens": tokens,
        "weth_amt": weth_amt,
        "from": ((tx.get("from") or {}).get("hash") or ""),
        "block": tx.get("block"),
        "eth_to_leader": eth_to_leader,
        "internals": internals,
    }


def pad_addr(a: str) -> str:
    return "0x" + a.lower().replace("0x", "").zfill(64)


def get_pool(token: str, fee: int) -> str | None:
    token = token.lower()
    weth = WETH.lower()
    a, b = (weth, token) if weth < token else (token, weth)
    data = GET_POOL_SEL + pad_addr(a)[2:] + pad_addr(b)[2:] + format(fee, "064x")
    try:
        raw = rpc("eth_call", [{"to": FACTORY, "data": data}, "latest"])
        pool = "0x" + raw[-40:]
        if int(pool, 16) == 0:
            return None
        return pool
    except Exception:
        return None


def decode_eis_fee_and_token(input_hex: str) -> tuple[str | None, int | None]:
    # exactInputSingle(ExactInputSingleParams): tokenIn, tokenOut, fee, recipient, amountIn, amountOutMinimum, sqrtPriceLimit
    h = input_hex.lower().replace("0x", "")
    if len(h) < 8 + 64 * 7:
        return None, None
    body = h[8:]
    token_in = "0x" + body[24:64]
    token_out = "0x" + body[64 + 24 : 128]
    fee = int(body[128:192], 16)
    meme = token_out if token_in.lower() == WETH.lower() else token_in
    return meme, fee


def sqrt_price_to_eth_per_token(sqrt_x96: int, weth_is_token0: bool) -> float:
    p = (sqrt_x96 / (2**96)) ** 2
    if weth_is_token0:
        # token1/token0 = p = token/WETH → ETH/token = 1/p
        return 1.0 / p if p else 0.0
    return p


def pool_swaps(pool: str, from_block: int, to_block: int):
    logs = rpc(
        "eth_getLogs",
        [
            {
                "address": pool,
                "fromBlock": hex(from_block),
                "toBlock": hex(to_block),
                "topics": [SWAP_TOPIC],
            }
        ],
    )
    return logs or []


def main():
    clocks = [12, 15, 36, 52, 55, 90, 120, 180, 240, 360, 480, 600, 900, 1200]
    all_paired = {}
    for name, addr in LEADERS.items():
        print(f"fetch {name}...", flush=True)
        items = all_txs(addr, pages=12)
        holds = pair_holds(items)
        paired = [h for h in holds if h.get("hold_s") is not None]
        hs = sorted(h["hold_s"] for h in paired)
        surv = survival(holds, clocks)
        all_paired[name] = {
            "addr": addr,
            "n_txs": len(items),
            "n_paired": len(paired),
            "n_unpaired": sum(1 for h in holds if h.get("hold_s") is None),
            "stats": {
                "min": hs[0] if hs else None,
                "p25": pct(hs, 0.25),
                "p50": pct(hs, 0.50),
                "p75": pct(hs, 0.75),
                "p90": pct(hs, 0.90),
                "max": hs[-1] if hs else None,
            },
            "survival": surv,
            "holds": paired,
        }
        print(
            f"  pairs={len(paired)} min={hs[0]:.0f} p50={pct(hs,0.5):.0f} max={hs[-1]:.0f}",
            flush=True,
        )

    # combined survival
    combined = []
    for name, blob in all_paired.items():
        for h in blob["holds"]:
            combined.append({**h, "who": name})
    comb_s = survival(combined, clocks)

    print("\n=== SURVIVAL (% still holding after t) ===")
    print(f"{'t':>6} {'f4%':>7} {'2b%':>7} {'all%':>7} {'f4 n':>5} {'2b n':>5}")
    for t in clocks:
        f = all_paired["f4d15"]["survival"][t]
        b = all_paired["2b9d16"]["survival"][t]
        c = comb_s[t]
        print(
            f"{t:6} {f['pct']*100:6.1f}% {b['pct']*100:6.1f}% {c['pct']*100:6.1f}% {f['n_still']:5} {b['n_still']:5}"
        )

    # short holds
    shorts = [h for h in combined if h["hold_s"] < 120]
    longs = [h for h in combined if h["hold_s"] >= 360]
    print(f"\nshort <120s n={len(shorts)}  long >=6m n={len(longs)}")

    # enrich shorts + 10 longest + 8 mid runners (4-8m)
    mids = [h for h in combined if 240 <= h["hold_s"] < 480]
    sample = shorts + sorted(longs, key=lambda x: -x["hold_s"])[:10] + mids[:8]
    # unique by hash
    seen = set()
    uniq = []
    for h in sample:
        k = h["buy_hash"]
        if k in seen:
            continue
        seen.add(k)
        uniq.append(h)

    print(f"enrich n={len(uniq)} (buy+sell tx + internals)", flush=True)
    enriched = []
    for i, h in enumerate(uniq):
        row = dict(h)
        try:
            buy = fetch_tx(h["buy_hash"])
            time.sleep(0.08)
            sell = fetch_tx(h["sell_hash"])
            time.sleep(0.08)
            sell_int = fetch_internals(h["sell_hash"])
            time.sleep(0.05)
        except Exception as e:
            row["error"] = str(e)
            enriched.append(row)
            continue
        bs = summarize_swap_tx(buy, LEADERS[h["who"]])
        ss = summarize_swap_tx(sell, LEADERS[h["who"]])
        eth_back = 0.0
        for it in sell_int if isinstance(sell_int, list) else []:
            to = ((it.get("to") or {}).get("hash") or "").lower()
            if to == LEADERS[h["who"]].lower():
                try:
                    eth_back += int(it.get("value") or 0) / 1e18
                except Exception:
                    pass
        # also WETH transfer to leader on sell
        weth_back = 0.0
        for tt in sell.get("token_transfers") or []:
            tok = ((tt.get("token") or {}).get("address") or "").lower()
            to = ((tt.get("to") or {}).get("hash") or "").lower()
            if tok == WETH.lower() and to == LEADERS[h["who"]].lower():
                weth_back += token_amount(tt) or 0
        row["buy_tokens"] = bs["tokens"]
        row["buy_token"] = bs["token_out"] or h.get("token")
        row["buy_block"] = buy.get("block")
        row["sell_tokens"] = ss["tokens"]
        row["sell_eth_internal"] = eth_back
        row["sell_weth"] = weth_back
        row["sell_proceeds"] = max(eth_back, weth_back)
        row["leader_pnl_eth"] = (row["sell_proceeds"] or 0) - h["buy_eth"]
        row["full_bag"] = None
        if bs["tokens"] and ss["tokens"]:
            row["full_bag"] = abs(ss["tokens"] - bs["tokens"]) / bs["tokens"] < 0.05
        # decode fee
        inp = buy.get("raw_input") or ""
        if not inp:
            inp = (buy.get("decoded_input") or {}).get("method_id") or ""
        raw_input = None
        try:
            raw_input = rpc("eth_getTransactionByHash", [h["buy_hash"]]).get("input")
        except Exception:
            raw_input = None
        meme, fee = decode_eis_fee_and_token(raw_input or "0x")
        row["fee"] = fee
        row["meme"] = meme or row["buy_token"]
        enriched.append(row)
        print(
            f"  {i+1}/{len(uniq)} {h['who']} {h['hold_s']:.0f}s buy={h['buy_eth']:.2f} back={row['sell_proceeds']:.3f} pnl={row['leader_pnl_eth']:+.3f} full={row['full_bag']}",
            flush=True,
        )

    # RPC swap path for shorts + 8 longs
    path_rows = [r for r in enriched if r.get("hold_s") is not None]
    path_sample = [r for r in path_rows if r["hold_s"] < 120] + [
        r for r in path_rows if r["hold_s"] >= 360
    ][:8]
    print(f"\nswap-path sample n={len(path_sample)}", flush=True)
    paths = []
    for r in path_sample:
        meme = r.get("meme") or r.get("buy_token") or r.get("token")
        fee = r.get("fee") or 10000
        buy_block = r.get("buy_block")
        if isinstance(buy_block, dict):
            buy_block = buy_block.get("number") or buy_block.get("height")
        if buy_block is None:
            try:
                tx = rpc("eth_getTransactionByHash", [r["buy_hash"]])
                buy_block = int(tx["blockNumber"], 16)
            except Exception as e:
                r["path_error"] = str(e)
                paths.append(r)
                continue
        buy_block = int(buy_block)
        if not meme:
            paths.append(r)
            continue
        pool = get_pool(meme, int(fee))
        if not pool:
            for f in (10000, 3000, 500, 100):
                pool = get_pool(meme, f)
                if pool:
                    fee = f
                    break
        if not pool:
            r["path_error"] = "no pool"
            paths.append(r)
            continue
        # ~15s window; RH blocks are ~1s
        logs = pool_swaps(pool, buy_block, buy_block + 16)
        # slot0-ish from last swap sqrt in data
        # Swap data: amount0, amount1, sqrtPriceX96, liquidity, tick
        def parse_sqrt(log):
            data = log["data"][2:]
            # three int256/uint256 then sqrt is 3rd 32-byte? 
            # amount0 (32), amount1 (32), sqrtPriceX96 (32)
            sqrt = int(data[64:128], 16)
            return sqrt

        # token0 check via eth_call token0()
        try:
            t0 = "0x" + rpc("eth_call", [{"to": pool, "data": "0x0dfe1681"}, "latest"])[-40:]
            weth0 = t0.lower() == WETH.lower()
        except Exception:
            weth0 = True
        prices = []
        for lg in logs:
            bn = int(lg["blockNumber"], 16)
            sqrt = parse_sqrt(lg)
            px = sqrt_price_to_eth_per_token(sqrt, weth0)
            prices.append({"block": bn, "dt": bn - buy_block, "px": px})
        r["pool"] = pool
        r["fee_used"] = fee
        r["n_swaps_16b"] = len(logs)
        r["prices"] = prices
        if prices:
            p0 = prices[0]["px"]
            # price after their buy = first swap (theirs). later max in window
            later = [p for p in prices if p["dt"] >= 1]
            peak = max((p["px"] for p in later), default=p0)
            at12 = [p for p in prices if p["dt"] <= 12]
            p12 = at12[-1]["px"] if at12 else p0
            r["px0"] = p0
            r["px12"] = p12
            r["peak16"] = peak
            r["peak16_pct"] = (peak / p0 - 1) * 100 if p0 else None
            r["at12_pct"] = (p12 / p0 - 1) * 100 if p0 else None
        print(
            f"  {r['who']} {r['hold_s']:.0f}s swaps={len(logs)} at12={r.get('at12_pct')} peak16={r.get('peak16_pct')}",
            flush=True,
        )
        paths.append(r)
        time.sleep(0.05)

    report = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "leaders": {
            k: {
                "addr": v["addr"],
                "n_paired": v["n_paired"],
                "n_unpaired": v["n_unpaired"],
                "stats": v["stats"],
                "survival": v["survival"],
            }
            for k, v in all_paired.items()
        },
        "combined_survival": comb_s,
        "enriched": enriched,
        "paths": [
            {
                k: r.get(k)
                for k in (
                    "who",
                    "hold_s",
                    "buy_eth",
                    "sell_proceeds",
                    "leader_pnl_eth",
                    "full_bag",
                    "n_swaps_16b",
                    "at12_pct",
                    "peak16_pct",
                    "px0",
                    "px12",
                    "path_error",
                    "buy_hash",
                )
            }
            for r in paths
        ],
    }
    (OUT / "leader_book.json").write_text(json.dumps(report, indent=2, default=str))
    (OUT / "holds.json").write_text(
        json.dumps(
            [{k: h.get(k) for k in ("who", "hold_s", "buy_ts", "sell_ts", "buy_eth", "buy_hash")} for h in combined],
            indent=2,
        )
    )
    print("\nwrote", OUT / "leader_book.json")


if __name__ == "__main__":
    main()
