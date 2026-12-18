#!/usr/bin/env python3
"""Who does 0xae9a… copy on Robinhood, and how long does it hold per leader.

On-chain only. Alchemy to/from ERC-20 + getLogs in a short pre-buy window.
Never prints RPC URLs or keys.

    python3 ae9a_copier_book.py
    python3 ae9a_copier_book.py --window 25 --pairwise-top 25
"""
from __future__ import annotations

import argparse
import json
import os
import statistics as st
import time
import urllib.request
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
BOT = "0xae9a68bc66020931f1b710ccaf0cfe77fbf971ff"

WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
USDG = "0x5fc5360d0400a0fd4f2af552add042d716f1d168"
ZERO = "0x0000000000000000000000000000000000000000"
TRANSFER = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"

SKIP = {
    BOT,
    WETH,
    USDG,
    ZERO,
    "0x8366a39cc670b4001a1121b8f6a443a643e40951",  # V4 PoolManager
    "0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc",  # GMGN
    "0x8876789976decbfcbbbe364623c63652db8c0904",  # UR
    "0x53bf6b0684ec7ef91e1387da3d1a1769bc5a6f77",  # UR2
    "0xed090594a014208a177bb23fbb921aa3997eb1f9",  # x39
    "0x6dbac9160fae84acf9be1088821604e90f3a8970",
    "0x1319402928807ca1188014bd55f43c63eb794f2d",
    "0xe492912f37c2a4eca45d42dc67548f4c6cd7ce2b",
    "0xcaf681a66d020601342297493863e78c959e5cb2",
    "0x56b2e2ee0487223663b458cf3492bccbe04536f2",
    "0xe5e702641ea86f4ae6cc3cdaed2b886f976be044",
    "0x5e67a2cfb439dd132b2dbcf5836fca5d335fabf4",  # 694f helper
    "0x000000000022d473030f116ddee9f6b43ac78ba3",  # permit2
}

KNOWN = {
    "0x9d34151abe8d1594e74f463d350840119ab0689b": "9d34",
    "0x4d9644d05fe2123b4eafa8d7fd31b0ea430726f3": "4d96",
    "0xffe50d0914f9bdebb2e431886ca196086ac41ecf": "ffe50",
    "0x2fd1887e5d99014cb0b8884f06560ed20d65003d": "pitch",
    "0xd24b0d008ea29ef7352dacd29650fa1cba1f1142": "d24b",
    "0x3475831749ea6c9992e638d01427453b9cc83a12": "347583",
    "0x40e56fa7759c1bdc67764fcd76c8ee7bc9486c08": "40e5",
    "0x3a1345bc81e8479438234826f52e885f6817e4ef": "3a13",
    "0xa64c6369c0d4c61aeee1f8997bcfb4022f2c614b": "a64c63",
    "0xca1a2fb7f3179d887504966b25d1606978adcd42": "ca1a2f",
    "0x82e159d63e585067e9fa3a4bba7d992fbc667751": "82e159",
    "0x2989a8202739172cd32ee3e0ebf8f92ee8b931c6": "2989a8",
    "0x2ce9d43d1cba6ae31d7f07bfe0098dfa2d833373": "rob026",
    "0xf0f8a6479a428edd0eab965e624800585b62972c": "0xxxmm",
    "0x39e47b4bfe4639f258c8e9e3e30982a30cf9b031": "39e47",
    "0x9c7769b47d70299d7b843593a35f362d9242d075": "9c7769",
    "0x694f2e194929ac94eb379368eb6f4cd7452994a0": "694f",
    "0x2a16e2aaa49774d4446b1b5732872cf932396b00": "2a16",
    "0x547dd6e4b0296446837d15776e1d9318ba20824f": "547dd6",
    "0x1c66ae54d5e4ee86980c90edbc55ddb29161b4ea": "1c66",
    "0xd20dd65c55188862eaa022009102d2438a8691d6": "d20",
    "0xe90c0a6c84125e82b1f8f5f3167953e73338f964": "e90c",
    "0xa2d9bc3c7a78b964c71ac22a33a53329d452d000": "a2d9",
    "0xc61573ae83c636c95678d6e3d7a8d6dfc7a0a22b": "funder",
}

QUOTE_SYM = {"WETH", "USDG", "USDC", "ETH", "WETH.E"}


def log(msg: str) -> None:
    print(msg, flush=True)


def _parse_env_file(path: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    if not path.is_file():
        return out
    for line in path.read_text().splitlines():
        s = line.strip()
        if not s or s.startswith("#") or "=" not in s:
            continue
        k, v = s.split("=", 1)
        out[k.strip()] = v.strip().strip('"').strip("'")
    return out


def load_rpc() -> str:
    """Laptop ALCHEMY_KEY_LOCAL_ONLY only. Never the desk key."""
    env = _parse_env_file(HERE.parents[1] / "docs" / "superpowers" / ".env")
    key = (
        os.environ.get("ALCHEMY_KEY_LOCAL_ONLY", "").strip()
        or env.get("ALCHEMY_KEY_LOCAL_ONLY", "").strip()
    )
    if key:
        return f"https://robinhood-mainnet.g.alchemy.com/v2/{key}"
    raise SystemExit("ALCHEMY_KEY_LOCAL_ONLY not set")


def _post(url: str, payload, timeout: float = 90.0):
    body = json.dumps(payload).encode()
    last = None
    for i in range(8):
        try:
            req = urllib.request.Request(
                url,
                data=body,
                headers={"Content-Type": "application/json", "User-Agent": "ae9a-book/1"},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return json.loads(resp.read())
        except Exception as e:
            last = e
            time.sleep(0.35 * (i + 1))
    raise RuntimeError(f"rpc post failed: {last}")


def rpc(url: str, method: str, params):
    data = _post(url, {"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    if not isinstance(data, dict):
        raise RuntimeError("rpc: expected object")
    if data.get("error"):
        raise RuntimeError(data["error"])
    return data.get("result")


def topic_addr(topic: str | None) -> str:
    if not topic:
        return ZERO
    return ("0x" + topic[-40:]).lower()


def is_quote(row: dict) -> bool:
    asset = (row.get("asset") or "").upper()
    addr = ((row.get("rawContract") or {}).get("address") or "").lower()
    if addr in {WETH, USDG, ZERO, ""}:
        return True
    if asset in QUOTE_SYM:
        return True
    return False


def parse_ts(row: dict) -> float | None:
    meta = row.get("metadata") or {}
    raw = meta.get("blockTimestamp") or row.get("blockTimestamp")
    if not raw:
        return None
    try:
        if isinstance(raw, (int, float)):
            return float(raw)
        s = str(raw).replace("Z", "+00:00")
        return datetime.fromisoformat(s).timestamp()
    except Exception:
        return None


def blk_of(row: dict) -> int:
    n = row.get("blockNum") or "0x0"
    if isinstance(n, int):
        return n
    return int(n, 16) if str(n).startswith("0x") else int(n)


def xfers(url: str, addr: str, direction: str, category: list[str], max_pages: int = 8) -> list[dict]:
    rows, page, seen = [], None, set()
    n = 0
    while True:
        params = {
            direction: addr,
            "category": category,
            "order": "desc",
            "maxCount": "0x3e8",
            "withMetadata": True,
        }
        if page:
            params["pageKey"] = page
        res = rpc(url, "alchemy_getAssetTransfers", [params]) or {}
        chunk = res.get("transfers") or []
        for row in chunk:
            h = (row.get("uniqueId") or "") + "|" + (row.get("hash") or "") + "|" + str(row.get("logIndex"))
            if h in seen:
                continue
            seen.add(h)
            rows.append(row)
        n += 1
        page = res.get("pageKey")
        log(f"  {direction} page {n} +{len(chunk)} total={len(rows)} more={bool(page)}")
        if not page or n >= max_pages:
            break
        time.sleep(0.04)
    return rows


def meme_legs(rows: list[dict], bot: str, side: str) -> list[dict]:
    bot = bot.lower()
    out = []
    for r in rows:
        if is_quote(r):
            continue
        tok = ((r.get("rawContract") or {}).get("address") or "").lower()
        if not tok or tok in {WETH, USDG}:
            continue
        fr = (r.get("from") or "").lower()
        to = (r.get("to") or "").lower()
        if side == "buy" and to != bot:
            continue
        if side == "sell" and fr != bot:
            continue
        out.append(
            {
                "token": tok,
                "symbol": r.get("asset") or "",
                "block": blk_of(r),
                "ts": parse_ts(r),
                "hash": (r.get("hash") or "").lower(),
                "from": fr,
                "to": to,
                "value": r.get("value"),
            }
        )
    return out


def first_buys(legs: list[dict]) -> list[dict]:
    best: dict[str, dict] = {}
    for L in legs:
        tok = L["token"]
        cur = best.get(tok)
        if cur is None or (L["block"], L["hash"]) < (cur["block"], cur["hash"]):
            best[tok] = L
    return sorted(best.values(), key=lambda x: -x["block"])


def sessions(buys: list[dict], sells: list[dict]) -> list[dict]:
    by_tok_buy: dict[str, list[dict]] = defaultdict(list)
    by_tok_sell: dict[str, list[dict]] = defaultdict(list)
    for b in buys:
        by_tok_buy[b["token"]].append(b)
    for s in sells:
        by_tok_sell[s["token"]].append(s)
    out = []
    for tok, blist in by_tok_buy.items():
        blist.sort(key=lambda x: (x["block"], x["hash"]))
        slist = sorted(by_tok_sell.get(tok, []), key=lambda x: (x["block"], x["hash"]))
        first_buy = blist[0]
        first_sell = slist[0] if slist else None
        last_sell = slist[-1] if slist else None
        hold_b = None
        hold_s = None
        if first_sell:
            hold_b = first_sell["block"] - first_buy["block"]
            if first_buy["ts"] is not None and first_sell["ts"] is not None:
                hold_s = first_sell["ts"] - first_buy["ts"]
        out.append(
            {
                "token": tok,
                "symbol": first_buy.get("symbol") or "",
                "buy_block": first_buy["block"],
                "buy_ts": first_buy["ts"],
                "buy_hash": first_buy["hash"],
                "n_buys": len(blist),
                "n_sells": len(slist),
                "sell_block": first_sell["block"] if first_sell else None,
                "sell_ts": first_sell["ts"] if first_sell else None,
                "sell_hash": first_sell["hash"] if first_sell else None,
                "last_sell_block": last_sell["block"] if last_sell else None,
                "hold_blocks": hold_b,
                "hold_s": hold_s,
            }
        )
    out.sort(key=lambda x: -x["buy_block"])
    return out


def get_logs(url: str, token: str, from_b: int, to_b: int) -> list[dict]:
    try:
        return (
            rpc(
                url,
                "eth_getLogs",
                [
                    {
                        "fromBlock": hex(from_b),
                        "toBlock": hex(to_b),
                        "address": token,
                        "topics": [TRANSFER],
                    }
                ],
            )
            or []
        )
    except Exception as e:
        msg = str(e)
        if "400" in msg or "range" in msg.lower() or "too" in msg.lower():
            return []
        raise


def _recips_from_logs(logs: list[dict], tok: str) -> list[dict]:
    latest: dict[str, int] = {}
    for lg in logs:
        topics = lg.get("topics") or []
        if len(topics) < 3:
            continue
        to = topic_addr(topics[2])
        if to in SKIP or to == tok:
            continue
        blk = int(lg.get("blockNumber"), 16)
        if to not in latest or blk > latest[to]:
            latest[to] = blk
    return [{"to": a, "blk": b} for a, b in latest.items()]


def open_credit(url: str, firsts: list[dict], window: int, cache: dict) -> dict:
    """For each first-buy at B, credit EOA recipients in [B-window, B]."""
    from concurrent.futures import ThreadPoolExecutor, as_completed

    hits = defaultdict(lambda: {"any": 0, "n0": 0, "n1": 0, "n2": 0, "n3_10": 0, "n11_20": 0, "tokens": set(), "lags": []})
    nearest = Counter()
    nearest_lag = []
    scanned = cache.setdefault("scanned", {})
    missing = []
    for fb in firsts:
        key = f"{fb['token']}:{fb['block']}"
        if key not in scanned:
            missing.append(fb)
    log(f"  credit cache hit={len(firsts) - len(missing)} miss={len(missing)}")

    def fetch_one(fb: dict) -> tuple[str, list[dict]]:
        tok = fb["token"]
        B = fb["block"]
        logs = get_logs(url, tok, max(0, B - window), B)
        return f"{tok}:{B}", _recips_from_logs(logs, tok)

    done = 0
    if missing:
        import threading

        lock = threading.Lock()
        with ThreadPoolExecutor(max_workers=12) as pool:
            futs = [pool.submit(fetch_one, fb) for fb in missing]
            for fut in as_completed(futs):
                key, recips = fut.result()
                with lock:
                    scanned[key] = recips
                    done += 1
                    n_done_local = done
                    n_cache = len(scanned)
                    snap = dict(scanned) if n_done_local % 80 == 0 or n_done_local == len(missing) else None
                if snap is not None:
                    tmp = Path(cache["_path"] + ".tmp")
                    tmp.write_text(json.dumps({"scanned": snap}))
                    tmp.replace(Path(cache["_path"]))
                    log(f"  credit fetch {n_done_local}/{len(missing)} cache={n_cache}")

    n_done = 0
    n_miss = 0
    for fb in firsts:
        tok = fb["token"]
        B = fb["block"]
        recips = scanned.get(f"{tok}:{B}") or []
        if not recips:
            n_miss += 1
        n_done += 1
        # nearest EOA strictly before B (never same-block as preferred pick)
        before = [r for r in recips if r["blk"] < B]
        pool = before if before else [r for r in recips if r["blk"] <= B]
        if pool:
            pick = max(pool, key=lambda r: r["blk"])
            nearest[pick["to"]] += 1
            nearest_lag.append(B - pick["blk"])
        for r in recips:
            d = B - r["blk"]
            if d < 0 or d > window:
                continue
            h = hits[r["to"]]
            h["any"] += 1
            h["tokens"].add(tok)
            h["lags"].append(d)
            if d == 0:
                h["n0"] += 1
            elif d == 1:
                h["n1"] += 1
            elif d == 2:
                h["n2"] += 1
            elif d <= 10:
                h["n3_10"] += 1
            else:
                h["n11_20"] += 1
    Path(cache["_path"]).write_text(json.dumps({"scanned": scanned}))
    ranked = []
    for w, h in hits.items():
        n = h["any"]
        ranked.append(
            {
                "wallet": w,
                "tag": KNOWN.get(w, ""),
                "any": n,
                "n_tokens": len(h["tokens"]),
                "n0": h["n0"],
                "n1": h["n1"],
                "n2": h["n2"],
                "n3_10": h["n3_10"],
                "n11_20": h["n11_20"],
                "n0_pct": round(100.0 * h["n0"] / n, 1) if n else 0,
                "n1_pct": round(100.0 * h["n1"] / n, 1) if n else 0,
                "n1s_pct": round(100.0 * (h["n3_10"] + h["n11_20"]) / n, 1) if n else 0,
                "med_lag": float(st.median(h["lags"])) if h["lags"] else None,
                "nearest": nearest.get(w, 0),
            }
        )
    ranked.sort(key=lambda r: (-r["nearest"], -r["n1"], -r["any"]))
    lag_hist = Counter(nearest_lag)
    return {
        "n_firsts": len(firsts),
        "n_credited": n_done,
        "n_empty_window": n_miss,
        "wallets": ranked,
        "nearest_lag_hist": {str(k): v for k, v in sorted(lag_hist.items())},
        "nearest_med_lag": float(st.median(nearest_lag)) if nearest_lag else None,
    }


def code_empty(url: str, addr: str, cache: dict) -> bool:
    m = cache.setdefault("code", {})
    if addr in m:
        return m[addr]
    c = rpc(url, "eth_getCode", [addr, "latest"]) or "0x"
    empty = c in ("0x", "0x0", "0x00", None)
    m[addr] = empty
    return empty


def pairwise(copier_sess: list[dict], leader_sess: list[dict], window: int) -> dict:
    lead_buys: dict[str, list[tuple[int, float | None]]] = defaultdict(list)
    lead_sells: dict[str, list[tuple[int, float | None]]] = defaultdict(list)
    for s in leader_sess:
        lead_buys[s["token"]].append((s["buy_block"], s["buy_ts"]))
        if s["sell_block"] is not None:
            lead_sells[s["token"]].append((s["sell_block"], s["sell_ts"]))
    for tok in lead_buys:
        lead_buys[tok].sort()
        lead_sells[tok].sort()

    matches = []
    for s in copier_sess:
        tok = s["token"]
        B = s["buy_block"]
        cands = [(Lb, Lts) for Lb, Lts in lead_buys.get(tok, []) if 0 <= B - Lb <= window]
        if not cands:
            continue
        Lb, Lts = max(cands, key=lambda x: x[0])  # closest at or before
        d = B - Lb
        lag_s = None
        if s["buy_ts"] is not None and Lts is not None:
            lag_s = s["buy_ts"] - Lts
        # leader sell after their buy
        ls = None
        ls_ts = None
        for Sb, Sts in lead_sells.get(tok, []):
            if Sb >= Lb:
                ls, ls_ts = Sb, Sts
                break
        exit_before = None
        exit_gap_b = None
        exit_gap_s = None
        if s["sell_block"] is not None and ls is not None:
            exit_before = s["sell_block"] < ls
            exit_gap_b = ls - s["sell_block"]
            if s["sell_ts"] is not None and ls_ts is not None:
                exit_gap_s = ls_ts - s["sell_ts"]
        matches.append(
            {
                "token": tok,
                "symbol": s.get("symbol") or "",
                "lag_blocks": d,
                "lag_s": lag_s,
                "copier_hold_b": s["hold_blocks"],
                "copier_hold_s": s["hold_s"],
                "leader_buy": Lb,
                "copier_buy": B,
                "copier_sell": s["sell_block"],
                "leader_sell": ls,
                "exit_before": exit_before,
                "exit_gap_b": exit_gap_b,
                "exit_gap_s": exit_gap_s,
                "n_buys": s["n_buys"],
                "n_sells": s["n_sells"],
            }
        )

    n = len(matches)
    if not n:
        return {"matched": 0}

    lags = [m["lag_blocks"] for m in matches]
    holds = [m["copier_hold_b"] for m in matches if m["copier_hold_b"] is not None]
    hold_s = [m["copier_hold_s"] for m in matches if m["copier_hold_s"] is not None]
    lag_s = [m["lag_s"] for m in matches if m["lag_s"] is not None]
    n0 = sum(1 for d in lags if d == 0)
    n1 = sum(1 for d in lags if d == 1)
    n2 = sum(1 for d in lags if d == 2)
    n1s = sum(1 for d in lags if 3 <= d <= 15)
    packed = sum(1 for h in holds if h is not None and h <= 1)
    packed5 = sum(1 for h in holds if h is not None and h <= 5)
    packed_s = sum(1 for h in hold_s if h is not None and h <= 1.2)
    exits = [m for m in matches if m["exit_before"] is not None]
    before = sum(1 for m in exits if m["exit_before"])
    lag_hist = Counter(lags)

    def band(h):
        if h is None:
            return "open"
        if h <= 1:
            return "1blk"
        if h <= 5:
            return "2-5blk"
        if h <= 20:
            return "6-20blk (~2s)"
        if h <= 100:
            return "21-100blk (~10s)"
        if h <= 600:
            return "100-600blk (~1m)"
        if h <= 36000:
            return "1-60m"
        return ">1h"

    hold_bands = Counter(band(m["copier_hold_b"]) for m in matches)

    return {
        "matched": n,
        "n0": n0,
        "n1": n1,
        "n2": n2,
        "n1s": n1s,
        "n0_pct": round(100.0 * n0 / n, 1),
        "n1_pct": round(100.0 * n1 / n, 1),
        "n1s_pct": round(100.0 * n1s / n, 1),
        "med_lag_b": float(st.median(lags)),
        "med_lag_s": float(st.median(lag_s)) if lag_s else None,
        "med_hold_b": float(st.median(holds)) if holds else None,
        "med_hold_s": float(st.median(hold_s)) if hold_s else None,
        "p10_hold_s": float(sorted(hold_s)[max(0, int(0.1 * (len(hold_s) - 1)))]) if hold_s else None,
        "p90_hold_s": float(sorted(hold_s)[min(len(hold_s) - 1, int(0.9 * (len(hold_s) - 1)))]) if hold_s else None,
        "pct_hold_1blk": round(100.0 * packed / len(holds), 1) if holds else None,
        "pct_hold_le5blk": round(100.0 * packed5 / len(holds), 1) if holds else None,
        "pct_hold_le1s": round(100.0 * packed_s / len(hold_s), 1) if hold_s else None,
        "n_exit_compared": len(exits),
        "pct_exit_before": round(100.0 * before / len(exits), 1) if exits else None,
        "lag_hist": {str(k): v for k, v in sorted(lag_hist.items())},
        "hold_bands": dict(hold_bands),
        "matches": matches,
    }


def pull_wallet_sess(url: str, addr: str, cache_dir: Path, max_pages: int = 8) -> list[dict]:
    path = cache_dir / f"sess_{addr[:10]}.json"
    if path.exists():
        return json.loads(path.read_text())
    log(f"pull {addr[:10]}…")
    to_rows = xfers(url, addr, "toAddress", ["erc20"], max_pages=max_pages)
    fr_rows = xfers(url, addr, "fromAddress", ["erc20"], max_pages=max_pages)
    buys = meme_legs(to_rows, addr, "buy")
    sells = meme_legs(fr_rows, addr, "sell")
    sess = sessions(buys, sells)
    path.write_text(json.dumps(sess))
    log(f"  {addr[:10]} buys={len(buys)} sells={len(sells)} tokens={len(sess)}")
    return sess


def summarize_holds(sess: list[dict]) -> dict:
    holds_b = [s["hold_blocks"] for s in sess if s["hold_blocks"] is not None]
    holds_s = [s["hold_s"] for s in sess if s["hold_s"] is not None]
    open_n = sum(1 for s in sess if s["hold_blocks"] is None)
    return {
        "n_tokens": len(sess),
        "n_closed": len(holds_b),
        "n_open": open_n,
        "med_hold_b": float(st.median(holds_b)) if holds_b else None,
        "med_hold_s": float(st.median(holds_s)) if holds_s else None,
        "pct_1blk": round(100.0 * sum(1 for h in holds_b if h <= 1) / len(holds_b), 1) if holds_b else None,
        "pct_le5blk": round(100.0 * sum(1 for h in holds_b if h <= 5) / len(holds_b), 1) if holds_b else None,
        "pct_le10s": round(100.0 * sum(1 for h in holds_s if h <= 10) / len(holds_s), 1) if holds_s else None,
        "pct_le60s": round(100.0 * sum(1 for h in holds_s if h <= 60) / len(holds_s), 1) if holds_s else None,
        "pct_le10m": round(100.0 * sum(1 for h in holds_s if h <= 600) / len(holds_s), 1) if holds_s else None,
        "pct_gt1h": round(100.0 * sum(1 for h in holds_s if h > 3600) / len(holds_s), 1) if holds_s else None,
        "spray_share": round(100.0 * sum(1 for s in sess if s["n_buys"] > 1) / len(sess), 1) if sess else None,
    }


def cluster_twins(grades: list[dict], sess_by: dict[str, list[dict]], thresh: float = 0.85) -> list[list[str]]:
    tokens = {}
    for g in grades:
        w = g["wallet"]
        tokens[w] = {s["token"] for s in sess_by.get(w, [])}
    wallets = [g["wallet"] for g in grades if g.get("role") == "leader"]
    parent = {w: w for w in wallets}

    def find(x):
        while parent[x] != x:
            parent[x] = parent[parent[x]]
            x = parent[x]
        return x

    for i, a in enumerate(wallets):
        for b in wallets[i + 1 :]:
            sa, sb = tokens.get(a) or set(), tokens.get(b) or set()
            if not sa or not sb:
                continue
            shared = len(sa & sb)
            if shared / min(len(sa), len(sb)) >= thresh:
                parent[find(a)] = find(b)
    groups: dict[str, list[str]] = defaultdict(list)
    for w in wallets:
        groups[find(w)].append(w)
    return list(groups.values())


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--window", type=int, default=25)
    ap.add_argument("--pairwise-window", type=int, default=40)
    ap.add_argument("--pairwise-top", type=int, default=12)
    ap.add_argument("--min-any", type=int, default=8)
    ap.add_argument("--skip-pairwise", action="store_true")
    ap.add_argument("--max-pages", type=int, default=8)
    args = ap.parse_args()

    OUT.mkdir(parents=True, exist_ok=True)
    cache_dir = OUT / "ae9a_cache"
    cache_dir.mkdir(exist_ok=True)
    url = load_rpc()

    bot_to_path = cache_dir / "bot_to.json"
    bot_from_path = cache_dir / "bot_from.json"
    if bot_to_path.exists():
        to_rows = json.loads(bot_to_path.read_text())
        log(f"cached to={len(to_rows)}")
    else:
        log("pull bot toAddress erc20")
        to_rows = xfers(url, BOT, "toAddress", ["erc20"], max_pages=20)
        bot_to_path.write_text(json.dumps(to_rows))
    if bot_from_path.exists():
        fr_rows = json.loads(bot_from_path.read_text())
        log(f"cached from={len(fr_rows)}")
    else:
        log("pull bot fromAddress erc20")
        fr_rows = xfers(url, BOT, "fromAddress", ["erc20"], max_pages=20)
        bot_from_path.write_text(json.dumps(fr_rows))

    buys = meme_legs(to_rows, BOT, "buy")
    sells = meme_legs(fr_rows, BOT, "sell")
    sess = sessions(buys, sells)
    firsts = first_buys(buys)
    (cache_dir / "bot_sess.json").write_text(json.dumps(sess))
    hold_sum = summarize_holds(sess)
    log(f"bot meme buys={len(buys)} sells={len(sells)} first_tokens={len(firsts)}")
    log(f"holds {hold_sum}")

    # venue sample
    hashes = []
    seen_h = set()
    for b in buys:
        if b["hash"] and b["hash"] not in seen_h:
            seen_h.add(b["hash"])
            hashes.append(b["hash"])
            if len(hashes) >= 80:
                break
    tos = Counter()
    for i in range(0, len(hashes), 40):
        chunk = hashes[i : i + 40]
        payload = [
            {"jsonrpc": "2.0", "id": j, "method": "eth_getTransactionByHash", "params": [h]}
            for j, h in enumerate(chunk)
        ]
        data = _post(url, payload)
        for item in data if isinstance(data, list) else []:
            t = (item or {}).get("result") or {}
            tos[(t.get("to") or "").lower()] += 1
    log(f"buy tx.to sample n={sum(tos.values())} {tos.most_common(8)}")

    credit_cache_path = cache_dir / "open_credit.json"
    credit_cache = {"scanned": {}, "_path": str(credit_cache_path)}
    if credit_cache_path.exists():
        credit_cache["scanned"] = json.loads(credit_cache_path.read_text()).get("scanned") or {}
        log(f"credit cache {len(credit_cache['scanned'])}")
    log(f"open credit window={args.window} on {len(firsts)} first-buys")
    credit = open_credit(url, firsts, args.window, credit_cache)

    # Do not getCode the long tail. Rank first, then check the frequent wallets.
    from concurrent.futures import ThreadPoolExecutor, as_completed

    frequent = [
        w
        for w in credit["wallets"]
        if w["wallet"] not in SKIP
        and (w["any"] >= args.min_any or w["nearest"] >= 3 or w["wallet"] in KNOWN)
    ][:80]
    log(f"getCode {len(frequent)} frequent wallets of {len(credit['wallets'])} credited")

    def check(addr: str) -> tuple[str, bool]:
        return addr, code_empty(url, addr, {"code": {}})

    eoa_set = set()
    with ThreadPoolExecutor(max_workers=12) as pool:
        futs = [pool.submit(check, w["wallet"]) for w in frequent]
        for i, fut in enumerate(as_completed(futs), 1):
            addr, empty = fut.result()
            if empty:
                eoa_set.add(addr)
            if i % 20 == 0:
                log(f"  getCode {i}/{len(frequent)}")

    eoa_wallets = []
    for w in credit["wallets"]:
        addr = w["wallet"]
        if addr not in eoa_set:
            continue
        w["eoa"] = True
        eoa_wallets.append(w)
    slim_credit = dict(credit)
    slim_credit["wallets"] = eoa_wallets[:60]
    (OUT / "ae9a_open_credit.json").write_text(json.dumps(slim_credit, indent=2, default=str))
    log(f"EOA candidates {len(eoa_wallets)} nearest_med_lag={credit.get('nearest_med_lag')}")
    log(f"nearest lag hist {credit.get('nearest_lag_hist')}")
    for w in eoa_wallets[:15]:
        log(
            f"  {w['any']:>4} any  n1={w['n1']:>3} ({w['n1_pct']}%)  near={w['nearest']:>3}  "
            f"{w['tag'] or w['wallet'][:10]}"
        )

    # pairwise: top nearest only. Do not dump the whole known-KOL list.
    if args.skip_pairwise:
        (OUT / "ae9a_leader_book.json").write_text(
            json.dumps(
                {
                    "bot": BOT,
                    "as_of": datetime.now(timezone.utc).isoformat(),
                    "window": args.window,
                    "bot_meme_buys": len(buys),
                    "bot_meme_sells": len(sells),
                    "bot_tokens": len(sess),
                    "bot_holds": hold_sum,
                    "buy_tx_to_sample": tos.most_common(12),
                    "open_credit_lag_hist": credit.get("nearest_lag_hist"),
                    "open_credit_med_lag": credit.get("nearest_med_lag"),
                    "open_empty_window": credit.get("n_empty_window"),
                    "open_wallets": eoa_wallets[:40],
                },
                indent=2,
                default=str,
            )
        )
        log("skip pairwise")
        return

    picks = []
    seen = set()
    for w in eoa_wallets:
        if w["any"] < args.min_any and w["nearest"] < 3 and w["wallet"] not in KNOWN:
            continue
        if w["wallet"] in seen:
            continue
        seen.add(w["wallet"])
        picks.append(w["wallet"])
        if len(picks) >= args.pairwise_top:
            break

    sess_by = {BOT: sess}
    grades = []
    for addr in picks:
        try:
            ls = pull_wallet_sess(url, addr, cache_dir, max_pages=args.max_pages)
        except Exception as e:
            log(f"  skip {addr[:10]} {type(e).__name__}")
            continue
        sess_by[addr] = ls
        g = pairwise(sess, ls, args.pairwise_window)
        g["wallet"] = addr
        g["tag"] = KNOWN.get(addr, addr[:10])
        n = g.get("matched") or 0
        n0p = g.get("n0_pct") or 0
        n1p = g.get("n1_pct") or 0
        if n >= 8 and n1p >= 55 and n0p < 40:
            role = "leader"
        elif n >= 8 and n0p >= 80:
            role = "peer"
        elif n >= 8:
            role = "mixed"
        else:
            role = "noise"
        g["role"] = role
        grades.append(g)
        log(
            f"  {role:<6} {g['tag']:<10} matched={n:<4} n1={g.get('n1_pct')}% "
            f"n0={g.get('n0_pct')}% ~1s={g.get('n1s_pct')}% "
            f"med_hold_s={g.get('med_hold_s')} 1blk={g.get('pct_hold_1blk')} "
            f"exit_before={g.get('pct_exit_before')}"
        )

    grades.sort(key=lambda g: (-(g.get("matched") or 0), -(g.get("n1") or 0)))
    leaders = [g for g in grades if g.get("role") == "leader"]
    twins = cluster_twins(grades, sess_by)

    # drop bulky match lists from the summary file; keep a slim copy
    slim = []
    for g in grades:
        row = {k: v for k, v in g.items() if k != "matches"}
        slim.append(row)

    book = {
        "bot": BOT,
        "as_of": datetime.now(timezone.utc).isoformat(),
        "window": args.window,
        "pairwise_window": args.pairwise_window,
        "bot_meme_buys": len(buys),
        "bot_meme_sells": len(sells),
        "bot_tokens": len(sess),
        "bot_holds": hold_sum,
        "buy_tx_to_sample": tos.most_common(12),
        "open_credit_lag_hist": credit.get("nearest_lag_hist"),
        "open_credit_med_lag": credit.get("nearest_med_lag"),
        "open_empty_window": credit.get("n_empty_window"),
        "desks": slim,
        "twin_groups": twins,
        "leaders": [g["wallet"] for g in leaders],
    }
    (OUT / "ae9a_leader_book.json").write_text(json.dumps(book, indent=2, default=str))
    # per-leader match samples for hold analysis
    samples = {
        g["wallet"]: {
            "tag": g["tag"],
            "role": g["role"],
            "summary": {k: v for k, v in g.items() if k != "matches"},
            "matches": (g.get("matches") or [])[:400],
        }
        for g in grades
        if (g.get("matched") or 0) >= 8
    }
    (OUT / "ae9a_leader_matches.json").write_text(json.dumps(samples, default=str))
    log(f"wrote {OUT / 'ae9a_leader_book.json'}")
    log(f"leaders {len(leaders)}")


if __name__ == "__main__":
    main()
