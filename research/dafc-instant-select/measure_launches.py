#!/usr/bin/env python3
"""Measure Instant launch/dump/bid for dafc / 79fc hoppers.

Do not mix sniper Instant industrial or c715. Reproduce notes:
  python3 measure_launches.py --named
  python3 measure_launches.py --discover-days 3

Public RPC is the default; ALCHEMY_RPC from env or core/.env if set.
Blockscout User-Agent is required.
"""

from __future__ import annotations

import argparse
import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent
OUT = ROOT / "out"

PUBLIC_RPC = "https://rpc.mainnet.chain.robinhood.com"
BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = {"User-Agent": "Mozilla/5.0 dafc-instant-select/1.0"}

MULTICALL3 = "0xca11bde05977b3631167028862be2a173976ca11"
UNIVERSAL_ROUTER = "0x8876789976decbfcbbbe364623c63652db8c0904"
POOL_MANAGER = "0x8366a39cc670b4001a1121b8f6a443a643e40951"
LIQUIDITY_LAUNCHER = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
INSTANT_STRATEGY = "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
DEAD = "0x000000000000000000000000000000000000dead"
ZERO = "0x0000000000000000000000000000000000000000"

TOKEN_LAUNCHED = "0x3b3d2bafdcae274a232217e1f80ee4305d3af6aa25c8b14b1681bd68d18042a4"
TRANSFER = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"

PROTOCOL = {
    DEAD,
    INSTANT_STRATEGY,
    LIQUIDITY_LAUNCHER,
    POOL_MANAGER,
    UNIVERSAL_ROUTER,
    MULTICALL3,
    ZERO,
}

# Named Instant hoppers from dafc-distributor + the 2026-08-14 live hopper.
NAMED = {
    "efa2": "0xefa29452efd53dec9058dc9a3e6c3a893ed64832",
    "900a": "0x900a2351c8cde743153eca10ea2565c74885a628",
    "c286": "0xc2864f7959fffdd0801a7a6cfc7a5fcfe3a1610b",
    "f0b8": "0xf0b88e633838bcc5183300add251291fb2d5fbdf",
    "1785": "0x1785f2db6f261f450393d7a95f7ed9dae7b166f8",
    "9d09": "0x9d09d20b9a0a2e3110f49c28baaf7cf7efe6c6ac",
    "fe7a": "0xfe7a46a786048235ae62e189cc5cd955bcb654f7",
}

CHEAP_MIN_WEI = int(0.05 * 1e18)
CHEAP_MAX_WEI = int(0.80 * 1e18)  # dafc class is ~0.10–0.50; 3.5 ETH industrial is out


def log(msg: str) -> None:
    print(msg, flush=True)


def load_rpc() -> str:
    for key in ("ALCHEMY_RPC", "PUBLIC_RPC", "RPC_URL"):
        v = os.environ.get(key, "").strip()
        if v and "REPLACE" not in v:
            return v
    env_path = ROOT.parents[1] / "core" / ".env"
    if env_path.exists():
        for line in env_path.read_text().splitlines():
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, v = line.split("=", 1)
            if k in ("ALCHEMY_RPC", "PUBLIC_RPC") and v.strip() and "REPLACE" not in v:
                return v.strip()
    return PUBLIC_RPC


RPC = load_rpc()


def rpc(method: str, params: list, retries: int = 8):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    last: Exception | None = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                RPC,
                data=body.encode(),
                headers={"Content-Type": "application/json", **UA},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=90) as resp:
                data = json.loads(resp.read())
            if data.get("error"):
                raise RuntimeError(data["error"])
            return data.get("result")
        except Exception as e:
            last = e
            time.sleep((2.0 if getattr(e, "code", 0) == 429 else 0.5) * (i + 1))
    raise RuntimeError(f"RPC {method} failed: {last}")


def http_get(url: str, retries: int = 6) -> dict:
    last: Exception | None = None
    for i in range(retries):
        try:
            req = urllib.request.Request(url, headers=UA)
            with urllib.request.urlopen(req, timeout=40) as resp:
                return json.loads(resp.read())
        except Exception as e:
            last = e
            time.sleep(0.6 * (i + 1))
    raise RuntimeError(f"GET {url} failed: {last}")


def topic_addr(topic: str) -> str:
    return ("0x" + topic[-40:]).lower()


def pad_addr(addr: str) -> str:
    return "0x" + addr.lower().replace("0x", "").rjust(64, "0")


def wei_eth(wei: int) -> float:
    return wei / 1e18


def iso_ts(unix: int) -> str:
    return datetime.fromtimestamp(unix, tz=timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def block_ts(n: int) -> int:
    blk = rpc("eth_getBlockByNumber", [hex(n), False])
    return int(blk["timestamp"], 16)


def paginate_blockscout(path: str, max_pages: int = 80) -> list[dict]:
    url = f"{BLOCKSCOUT}{path}"
    items: list[dict] = []
    for _ in range(max_pages):
        data = http_get(url)
        batch = data.get("items") or []
        items.extend(batch)
        nxt = data.get("next_page_params")
        if not nxt or not batch:
            break
        url = f"{BLOCKSCOUT}{path}"
        if "?" in path:
            url += "&" + urllib.parse.urlencode(nxt)
        else:
            url += "?" + urllib.parse.urlencode(nxt)
        time.sleep(0.15)
    return items


def hopper_instant_launches(hopper: str, label: str) -> list[dict]:
    log(f"  blockscout txs {label} {hopper[:10]}…")
    txs = paginate_blockscout(f"/addresses/{hopper}/transactions")
    out = []
    for t in txs:
        to = ((t.get("to") or {}).get("hash") or "").lower()
        method = t.get("method") or ""
        if to != MULTICALL3:
            continue
        if method and method != "aggregate3Value":
            continue
        value = int(t.get("value") or "0")
        if value < CHEAP_MIN_WEI or value > CHEAP_MAX_WEI:
            continue
        ts = t.get("timestamp") or ""
        out.append(
            {
                "hopper": hopper,
                "label": label,
                "launch_tx": t.get("hash"),
                "launch_ts": ts,
                "buy_in_wei": value,
                "buy_in_eth": round(wei_eth(value), 6),
                "block": int(t["block"]) if t.get("block") else None,
            }
        )
    out.sort(key=lambda r: r.get("launch_ts") or "")
    log(f"    {len(out)} cheap Instant aggregate3Value")
    return out


def token_from_receipt(tx_hash: str) -> str | None:
    rcpt = rpc("eth_getTransactionReceipt", [tx_hash])
    if not rcpt:
        return None
    for lg in rcpt.get("logs") or []:
        topics = lg.get("topics") or []
        if topics and topics[0].lower() == TOKEN_LAUNCHED and len(topics) >= 3:
            return topic_addr(topics[2])
    return None


def token_name(token: str) -> tuple[str, str]:
    try:
        d = http_get(f"{BLOCKSCOUT}/tokens/{token}")
        return (d.get("name") or ""), (d.get("symbol") or "")
    except Exception:
        return "", ""


def get_logs(token: str, from_block: int, to_block: int, topics: list) -> list[dict]:
    chunk = 8_000
    cur = from_block
    logs: list[dict] = []
    while cur <= to_block:
        end = min(cur + chunk - 1, to_block)
        try:
            batch = rpc(
                "eth_getLogs",
                [
                    {
                        "address": token,
                        "fromBlock": hex(cur),
                        "toBlock": hex(end),
                        "topics": topics,
                    }
                ],
            ) or []
        except Exception as e:
            if chunk > 500:
                chunk = max(500, chunk // 2)
                log(f"    getLogs shrink {cur}-{end} ({e})")
                continue
            raise
        logs.extend(batch)
        cur = end + 1
        time.sleep(0.02)
    return logs


def decode_transfer(lg: dict) -> dict:
    topics = lg.get("topics") or []
    data = lg.get("data") or "0x0"
    amount = int(data, 16) if data and data != "0x" else 0
    return {
        "block": int(lg["blockNumber"], 16),
        "tx": lg.get("transactionHash"),
        "from": topic_addr(topics[1]) if len(topics) > 1 else ZERO,
        "to": topic_addr(topics[2]) if len(topics) > 2 else ZERO,
        "amount": amount,
        "log_index": int(lg.get("logIndex") or "0x0", 16),
    }


def dump_eth_to_hopper(tx_hash: str, hopper: str) -> int:
    try:
        data = http_get(f"{BLOCKSCOUT}/transactions/{tx_hash}/internal-transactions")
    except Exception:
        return 0
    items = data.get("items") if isinstance(data, dict) else data
    total = 0
    for it in items or []:
        to = ((it.get("to") or {}).get("hash") or "").lower()
        if to != hopper:
            continue
        total += int(it.get("value") or "0")
    return total


def measure_one(row: dict) -> dict:
    hopper = row["hopper"]
    launch_tx = row["launch_tx"]
    token = row.get("token") or token_from_receipt(launch_tx)
    if not token:
        row["error"] = "no TokenLaunched in receipt"
        return row
    row["token"] = token
    name, symbol = token_name(token)
    row["name"] = name
    row["symbol"] = symbol

    launch_block = row.get("block")
    if not launch_block:
        tx = rpc("eth_getTransactionByHash", [launch_tx])
        launch_block = int(tx["blockNumber"], 16)
        row["block"] = launch_block
    launch_unix = block_ts(launch_block)
    row["launch_unix"] = launch_unix
    row["launch_ts"] = iso_ts(launch_unix)

    # ~8 minutes of logs covers spray dumps and the 56s wait-for-bid window + 5m after.
    window_end = launch_block + 8 * 60 * 10
    raw = get_logs(token, launch_block, window_end, [TRANSFER])
    transfers = [decode_transfer(lg) for lg in raw]
    transfers.sort(key=lambda x: (x["block"], x["log_index"]))

    ins = [t for t in transfers if t["to"] == hopper]
    outs = [t for t in transfers if t["from"] == hopper]
    launch_bag = ins[0]["amount"] if ins else 0
    row["launch_bag"] = str(launch_bag)
    row["launch_bag_pct_supply"] = round(launch_bag / 1e27 * 100, 2) if launch_bag else None

    sells = []
    remaining = launch_bag
    for o in outs:
        pct_of_bag = (o["amount"] / launch_bag * 100) if launch_bag else None
        sells.append(
            {
                "tx": o["tx"],
                "block": o["block"],
                "amount": str(o["amount"]),
                "pct_of_launch_bag": round(pct_of_bag, 2) if pct_of_bag is not None else None,
            }
        )
        remaining -= o["amount"]
    row["hopper_sells"] = sells
    row["n_hopper_sells"] = len(sells)
    first = outs[0] if outs else None
    if first:
        dump_unix = block_ts(first["block"])
        row["dump_tx"] = first["tx"]
        row["dump_block"] = first["block"]
        row["dump_unix"] = dump_unix
        row["hold_s"] = dump_unix - launch_unix
        dump_eth_wei = dump_eth_to_hopper(first["tx"], hopper)
        row["dump_eth"] = round(wei_eth(dump_eth_wei), 6)
        buy = row.get("buy_in_eth") or 0
        row["multiple"] = round(wei_eth(dump_eth_wei) / buy, 3) if buy else None
        row["first_sell_pct_bag"] = sells[0]["pct_of_launch_bag"]
        sold_amt = sum(int(s["amount"]) for s in sells)
        row["sold_pct_bag"] = round(sold_amt / launch_bag * 100, 2) if launch_bag else None
    else:
        row["hold_s"] = None
        row["dump_tx"] = None

    def uniq_buyers(rows: list[dict]) -> set[str]:
        skip = PROTOCOL | {hopper}
        out: set[str] = set()
        for t in rows:
            if t["to"] in skip or t["from"] == hopper:
                continue
            if t["to"].startswith("0x000000000000000000000000000000000000"):
                continue
            out.add(t["to"])
        return out

    blk_rate = 10  # RH ~10 blk/s this era; windows use timestamps below when dump exists
    by_t12 = [t for t in transfers if t["block"] <= launch_block + 12 * blk_rate]
    by_t20 = [t for t in transfers if t["block"] <= launch_block + 20 * blk_rate]
    by_t45 = [t for t in transfers if t["block"] <= launch_block + 45 * blk_rate]
    row["uniq_t12"] = len(uniq_buyers(by_t12))
    row["uniq_t20"] = len(uniq_buyers(by_t20))
    row["uniq_t45"] = len(uniq_buyers(by_t45))
    if first:
        before = [t for t in transfers if t["block"] < first["block"]]
        after_5m = [
            t
            for t in transfers
            if first["block"] <= t["block"] <= first["block"] + 5 * 60 * blk_rate
        ]
        row["uniq_before_dump"] = len(uniq_buyers(before))
        row["uniq_5m_after_dump"] = len(uniq_buyers(after_5m))
    else:
        row["uniq_before_dump"] = len(uniq_buyers(transfers))
        row["uniq_5m_after_dump"] = None

    # Burst index: same-minute Instant from this hopper, 1-based.
    return row


def hold_gate_table(rows: list[dict]) -> list[dict]:
    usable = [r for r in rows if r.get("hold_s") is not None]
    runners = [r for r in usable if (r.get("multiple") or 0) >= 1.4]
    rugs = [r for r in usable if r not in runners]
    out = []
    for n in (8, 10, 12, 15, 20, 30, 45, 55):
        out.append(
            {
                "N": n,
                "runners_bought": sum(1 for r in runners if r["hold_s"] > n),
                "runners_total": len(runners),
                "rugs_bought": sum(1 for r in rugs if r["hold_s"] > n),
                "rugs_skipped": sum(1 for r in rugs if r["hold_s"] <= n),
            }
        )
    return out


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--named", action="store_true", help="Measure NAMED hoppers only")
    ap.add_argument("--hoppers", nargs="*", default=None)
    ap.add_argument("--from-list", type=Path, default=None, help="JSON list of launches (skip Blockscout listing)")
    ap.add_argument("--out", type=Path, default=OUT / "launches.json")
    args = ap.parse_args()
    OUT.mkdir(parents=True, exist_ok=True)

    if args.from_list:
        launches = json.loads(args.from_list.read_text())
        log(f"rpc host ok, loaded {len(launches)} launches from {args.from_list}")
    else:
        hoppers: list[tuple[str, str]] = []
        if args.hoppers:
            for a in args.hoppers:
                hoppers.append(("adhoc", a.lower()))
        else:
            for label, addr in NAMED.items():
                hoppers.append((label, addr))

        log(f"rpc host ok, hoppers={len(hoppers)}")
        launches = []
        for label, addr in hoppers:
            try:
                launches.extend(hopper_instant_launches(addr, label))
            except Exception as e:
                log(f"  FAIL list {label}: {e}")

        list_path = OUT / "launch_list.json"
        list_path.write_text(json.dumps(launches, indent=2))
        log(f"listed {len(launches)} Instant launches -> {list_path}")

    measured = []
    for i, row in enumerate(launches, 1):
        log(f"[{i}/{len(launches)}] {row.get('label')} {row.get('launch_ts') or row.get('launch_tx','')[:18]} {row.get('buy_in_eth')} ETH")
        try:
            measured.append(measure_one(dict(row)))
        except Exception as e:
            row["error"] = str(e)
            measured.append(row)
            log(f"  FAIL: {e}")
        time.sleep(0.05)
        if i % 10 == 0 or i == len(launches):
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(
                json.dumps(
                    {
                        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                        "n": len(measured),
                        "partial": i < len(launches),
                        "launches": measured,
                    },
                    indent=2,
                )
            )

    summary = {
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "n": len(measured),
        "hoppers": sorted({r["hopper"] for r in measured}),
        "hold_gate": hold_gate_table(measured),
        "launches": measured,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(summary, indent=2))
    log(f"wrote {args.out}")

    # Compact stdout table
    print()
    print(
        f"{'#':>3} {'hopper':<6} {'utc':<20} {'hold':>5} {'in':>5} {'out':>6} {'mult':>5} "
        f"{'sell%':>6} {'t12':>4} {'t20':>4} {'t45':>4} {'pre':>4} {'5m':>4} name"
    )
    for i, r in enumerate(measured, 1):
        print(
            f"{i:3d} {r.get('label','')[:6]:<6} {(r.get('launch_ts') or '')[:19]:<20} "
            f"{str(r.get('hold_s') if r.get('hold_s') is not None else '?'):>5} "
            f"{r.get('buy_in_eth') or 0:5.2f} {r.get('dump_eth') or 0:6.3f} "
            f"{(r.get('multiple') if r.get('multiple') is not None else 0):5.2f} "
            f"{(r.get('first_sell_pct_bag') or 0):6.1f} "
            f"{r.get('uniq_t12') or 0:4d} {r.get('uniq_t20') or 0:4d} {r.get('uniq_t45') or 0:4d} "
            f"{r.get('uniq_before_dump') or 0:4d} {r.get('uniq_5m_after_dump') or 0:4d} "
            f"{(r.get('name') or '')[:28]}"
        )
    print()
    print("hold gate (runner = dump multiple >= 1.4x):")
    for g in summary["hold_gate"]:
        print(
            f"  N>{g['N']:>2}: runners {g['runners_bought']}/{g['runners_total']}  "
            f"rugs bought {g['rugs_bought']} skipped {g['rugs_skipped']}"
        )


if __name__ == "__main__":
    main()
