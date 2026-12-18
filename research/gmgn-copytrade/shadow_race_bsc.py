#!/usr/bin/env python3
"""BSC shadow mempool race for one allowlisted wallet (v0: Shenron).

Watches Alchemy `alchemy_pendingTransactions` filtered by `fromAddress`,
decodes common Pancake-style buys, waits for inclusion, and scores whether
a hypothetical gas bump (+10/+25/+50%) would have ordered ahead.

No transactions are sent.

Usage:
    export BSC_WSS=wss://bnb-mainnet.g.alchemy.com/v2/YOUR_KEY
    # optional HTTP twin (defaults derived from BSC_WSS):
    # export BSC_RPC=https://bnb-mainnet.g.alchemy.com/v2/YOUR_KEY

    research/gmgn-copytrade/.venv/bin/python \\
      research/gmgn-copytrade/shadow_race_bsc.py

    # stop after 15 decoded buys (default), custom wallet, etc:
    .../shadow_race_bsc.py --stop-after 15 --wallet 0xeee... --label shenron

Outputs:
    research/gmgn-copytrade/snapshots/shadow-race/<ts>/events.jsonl
    research/gmgn-copytrade/snapshots/shadow-race/<ts>/summary.json
"""
from __future__ import annotations

import argparse
import asyncio
import json
import os
import statistics
import sys
import time
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Optional

try:
    import websockets
    from websockets.exceptions import ConnectionClosed
except ImportError:
    print(
        "missing websockets — run:\n"
        "  python3 -m venv research/gmgn-copytrade/.venv\n"
        "  research/gmgn-copytrade/.venv/bin/pip install websockets",
        file=sys.stderr,
    )
    sys.exit(1)

HERE = Path(__file__).resolve().parent
DEFAULT_WALLET = "0xeeefff8ce2710fa490e0fcb794235e873c252d2e"
DEFAULT_LABEL = "shenron"

# PancakeSwap V2 Router (BSC) — dominant memecoin buy path
PANCAKE_V2 = "0x10ed43c718714eb63d5aa57b78b54704e256024e"
# PancakeSwap Universal Router / Smart Router (common)
PANCAKE_SMART = "0x13f4ea13d44bf91a8b2eea22e69974a54d29f2dd"
# Four.meme TokenManager helper (BSC memecoin launchpad) — best-effort
FOUR_MEME_TM = "0x5c952063c7fc8610ffdb798725d6b0b8ea7315b6"

KNOWN_ROUTERS = {
    PANCAKE_V2: "pancake_v2",
    PANCAKE_SMART: "pancake_smart",
    FOUR_MEME_TM: "four_meme",
}

# buy-ish selectors (4-byte)
BUY_SELECTORS = {
    "0x7ff36ab5": "swapExactETHForTokens",
    "0xb6f9de95": "swapExactETHForTokensSupportingFeeOnTransferTokens",
    "0xfb3bdb41": "swapETHForExactTokens",
    "0x38ed1739": "swapExactTokensForTokens",
    "0x5c11d795": "swapExactTokensForTokensSupportingFeeOnTransferTokens",
    "0x3593564c": "execute",  # universal router — treat as maybe-buy
    "0x5ae401dc": "multicall",  # often wraps a buy
}

SELL_SELECTORS = {
    "0x18cbafe5": "swapExactTokensForETH",
    "0x791ac948": "swapExactTokensForETHSupportingFeeOnTransferTokens",
    "0x4a25d94a": "swapTokensForExactETH",
}

GAS_BUMPS = (0.10, 0.25, 0.50)


def _now_ms() -> int:
    return int(time.time() * 1000)


def _iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _hex_int(v: Optional[str]) -> Optional[int]:
    if v is None or v == "0x":
        return None
    return int(v, 16)


def _norm_addr(a: Optional[str]) -> Optional[str]:
    if not a:
        return None
    return a.lower()


def derive_rpc_from_wss(wss: str) -> str:
    if wss.startswith("wss://"):
        return "https://" + wss[len("wss://") :]
    if wss.startswith("ws://"):
        return "http://" + wss[len("ws://") :]
    return wss


def effective_gas_price(tx: dict) -> Optional[int]:
    """Legacy gasPrice, or maxFeePerGas as upper bound for type-2."""
    gp = _hex_int(tx.get("gasPrice"))
    if gp is not None:
        return gp
    return _hex_int(tx.get("maxFeePerGas"))


@dataclass
class PendingBuy:
    hash: str
    label: str
    wallet: str
    to: Optional[str]
    router: Optional[str]
    selector: Optional[str]
    method: Optional[str]
    is_buy: bool
    value_wei: int
    gas_price: Optional[int]
    max_priority_fee: Optional[int]
    pending_seen_at_ms: int
    raw_tx: dict
    included_at_ms: Optional[int] = None
    block_number: Optional[int] = None
    tx_index: Optional[int] = None
    status: Optional[int] = None
    lead_ms: Optional[int] = None
    would_win: dict = field(default_factory=dict)
    inclusion: str = "pending"  # pending | mined | dropped


@dataclass
class MinedMiss:
    """Mined tx from wallet that we never saw pending."""
    hash: str
    block_number: int
    tx_index: int
    to: Optional[str]
    gas_price: Optional[int]
    value_wei: int
    selector: Optional[str]
    method: Optional[str]
    is_buy: bool
    seen_at_ms: int


def classify_tx(tx: dict) -> tuple[bool, Optional[str], Optional[str], Optional[str]]:
    """Return (is_buy, router_name, selector, method)."""
    to = _norm_addr(tx.get("to"))
    data = (tx.get("input") or tx.get("data") or "0x").lower()
    selector = data[:10] if len(data) >= 10 else None
    router = KNOWN_ROUTERS.get(to) if to else None
    method = BUY_SELECTORS.get(selector) if selector else None

    if selector in SELL_SELECTORS:
        return False, router, selector, SELL_SELECTORS[selector]

    value = _hex_int(tx.get("value")) or 0
    # ETH/BNB → token on known router = buy
    if router and selector in BUY_SELECTORS:
        if method in ("execute", "multicall"):
            # universal / multicall: treat as buy if sending native value
            return value > 0, router, selector, method
        return True, router, selector, method

    # native value to any contract with swap-like selector
    if value > 0 and selector in BUY_SELECTORS:
        return True, router, selector, method

    # known router + nonzero value, unknown selector — still count as buy candidate
    if router and value > 0:
        return True, router, selector, method or "native_to_router"

    return False, router, selector, method


class JsonRpc:
    def __init__(self, ws):
        self.ws = ws
        self._id = 0
        self._pending: dict[int, asyncio.Future] = {}

    def _next_id(self) -> int:
        self._id += 1
        return self._id

    async def call(self, method: str, params: list) -> Any:
        req_id = self._next_id()
        fut: asyncio.Future = asyncio.get_running_loop().create_future()
        self._pending[req_id] = fut
        await self.ws.send(json.dumps({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params}))
        return await asyncio.wait_for(fut, timeout=30)

    def resolve(self, msg: dict) -> bool:
        """Handle a response message. Returns True if consumed."""
        if "id" in msg and msg["id"] in self._pending:
            fut = self._pending.pop(msg["id"])
            if "error" in msg:
                fut.set_exception(RuntimeError(json.dumps(msg["error"])))
            else:
                fut.set_result(msg.get("result"))
            return True
        return False


async def http_rpc(rpc_url: str, method: str, params: list) -> Any:
    # tiny stdlib HTTP JSON-RPC (avoid extra deps)
    import urllib.request

    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    req = urllib.request.Request(
        rpc_url,
        data=body,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=20) as resp:
        data = json.loads(resp.read().decode())
    if "error" in data:
        raise RuntimeError(data["error"])
    return data.get("result")


def shadow_would_win(our_gas: int, their_gas: Optional[int]) -> Optional[bool]:
    if their_gas is None:
        return None
    # Simple model: higher effective gas price sorts first within the block.
    # Real builders also use tip / private orderflow — this is a lower bound on difficulty.
    return our_gas > their_gas


def percentile_nearest(xs: list[float], p: float) -> Optional[float]:
    if not xs:
        return None
    xs = sorted(xs)
    k = (len(xs) - 1) * p
    f = int(k)
    c = min(f + 1, len(xs) - 1)
    if f == c:
        return float(xs[f])
    return float(xs[f] + (xs[c] - xs[f]) * (k - f))


class ShadowRace:
    def __init__(
        self,
        wss: str,
        rpc: str,
        wallet: str,
        label: str,
        stop_after: int,
        out_dir: Path,
        receipt_poll_s: float = 0.4,
    ):
        self.wss = wss
        self.rpc = rpc
        self.wallet = wallet.lower()
        self.label = label
        self.stop_after = stop_after
        self.out_dir = out_dir
        self.receipt_poll_s = receipt_poll_s
        self.events_path = out_dir / "events.jsonl"
        self.summary_path = out_dir / "summary.json"

        self.pending: dict[str, PendingBuy] = {}
        self.completed_buys: list[PendingBuy] = []
        self.non_buy_pending: list[PendingBuy] = []
        self.misses: list[MinedMiss] = []
        self.seen_hashes: set[str] = set()
        self.decoded_buy_count = 0
        self.pending_sub_id: Optional[str] = None
        self.mined_sub_id: Optional[str] = None
        self._stop = asyncio.Event()

    def log_event(self, kind: str, payload: dict) -> None:
        row = {"ts": _iso(), "kind": kind, **payload}
        with self.events_path.open("a") as f:
            f.write(json.dumps(row) + "\n")
        print(f"[{kind}] {json.dumps(payload, default=str)[:240]}", flush=True)

    def score_inclusion(self, buy: PendingBuy) -> None:
        assert buy.included_at_ms is not None
        buy.lead_ms = buy.included_at_ms - buy.pending_seen_at_ms
        their = buy.gas_price
        wins = {}
        for bump in GAS_BUMPS:
            key = f"+{int(bump * 100)}%"
            if their is None:
                wins[key] = None
            else:
                our = int(their * (1.0 + bump))
                wins[key] = shadow_would_win(our, their)
        buy.would_win = wins

    def write_summary(self) -> dict:
        buys = self.completed_buys
        leads = [b.lead_ms for b in buys if b.lead_ms is not None]
        visible = len(buys)
        missed_buys = [m for m in self.misses if m.is_buy]
        total_buys = visible + len(missed_buys)

        def win_rate(bump_key: str) -> Optional[float]:
            xs = [b.would_win.get(bump_key) for b in buys]
            xs = [x for x in xs if x is not None]
            if not xs:
                return None
            return sum(1 for x in xs if x) / len(xs)

        summary = {
            "wallet": self.wallet,
            "label": self.label,
            "stopped_at": _iso(),
            "decoded_buys_seen_pending": visible,
            "decoded_buys_missed_pending": len(missed_buys),
            "decoded_buys_total": total_buys,
            "visible_pending_pct": (visible / total_buys) if total_buys else None,
            "private_or_missed_pct": (len(missed_buys) / total_buys) if total_buys else None,
            "lead_ms_p50": percentile_nearest([float(x) for x in leads], 0.5),
            "lead_ms_p90": percentile_nearest([float(x) for x in leads], 0.9),
            "lead_ms_mean": statistics.mean(leads) if leads else None,
            "would_win_pct": {
                f"+{int(b * 100)}%": win_rate(f"+{int(b * 100)}%") for b in GAS_BUMPS
            },
            "non_buy_pending_txs": len(self.non_buy_pending),
            "note": (
                "would_win uses effective gasPrice/maxFee only — ignores private "
                "orderflow and tip-vs-base interactions. Lower bound on race difficulty."
            ),
        }
        self.summary_path.write_text(json.dumps(summary, indent=2) + "\n")
        return summary

    async def handle_pending_tx(self, tx: dict) -> None:
        h = (tx.get("hash") or "").lower()
        if not h or h in self.seen_hashes:
            return
        frm = _norm_addr(tx.get("from"))
        if frm != self.wallet:
            return
        self.seen_hashes.add(h)

        is_buy, router, selector, method = classify_tx(tx)
        buy = PendingBuy(
            hash=h,
            label=self.label,
            wallet=self.wallet,
            to=_norm_addr(tx.get("to")),
            router=router,
            selector=selector,
            method=method,
            is_buy=is_buy,
            value_wei=_hex_int(tx.get("value")) or 0,
            gas_price=effective_gas_price(tx),
            max_priority_fee=_hex_int(tx.get("maxPriorityFeePerGas")),
            pending_seen_at_ms=_now_ms(),
            raw_tx={
                k: tx.get(k)
                for k in (
                    "hash",
                    "from",
                    "to",
                    "value",
                    "gas",
                    "gasPrice",
                    "maxFeePerGas",
                    "maxPriorityFeePerGas",
                    "nonce",
                    "type",
                    "input",
                )
            },
        )
        self.pending[h] = buy
        self.log_event(
            "pending",
            {
                "hash": h,
                "is_buy": is_buy,
                "router": router,
                "method": method,
                "selector": selector,
                "value_wei": buy.value_wei,
                "gas_price": buy.gas_price,
            },
        )

    async def handle_mined_tx(self, tx: dict) -> None:
        """Ground-truth path: mined tx from wallet (alchemy_minedTransactions)."""
        h = (tx.get("hash") or "").lower()
        if not h:
            return
        frm = _norm_addr(tx.get("from"))
        if frm != self.wallet:
            return

        if h in self.pending:
            # will be finalized by receipt poller
            return
        if h in self.seen_hashes and any(b.hash == h for b in self.completed_buys):
            return

        # Never saw pending → miss
        if h not in self.seen_hashes:
            is_buy, router, selector, method = classify_tx(tx)
            miss = MinedMiss(
                hash=h,
                block_number=_hex_int(tx.get("blockNumber")) or 0,
                tx_index=_hex_int(tx.get("transactionIndex")) or 0,
                to=_norm_addr(tx.get("to")),
                gas_price=effective_gas_price(tx),
                value_wei=_hex_int(tx.get("value")) or 0,
                selector=selector,
                method=method,
                is_buy=is_buy,
                seen_at_ms=_now_ms(),
            )
            self.misses.append(miss)
            self.seen_hashes.add(h)
            self.log_event(
                "missed_pending",
                {
                    "hash": h,
                    "is_buy": is_buy,
                    "router": router,
                    "method": method,
                    "block": miss.block_number,
                    "tx_index": miss.tx_index,
                    "gas_price": miss.gas_price,
                },
            )
            if is_buy:
                self.decoded_buy_count += 1
                if self.decoded_buy_count >= self.stop_after:
                    self._stop.set()

    async def poll_receipts(self) -> None:
        while not self._stop.is_set():
            await asyncio.sleep(self.receipt_poll_s)
            if not self.pending:
                continue
            # copy keys to avoid mutation during iteration
            for h in list(self.pending.keys()):
                try:
                    receipt = await http_rpc(self.rpc, "eth_getTransactionReceipt", [h])
                except Exception as e:
                    self.log_event("receipt_error", {"hash": h, "error": str(e)[:200]})
                    continue
                if receipt is None:
                    # still pending; optionally check if dropped from mempool
                    try:
                        tx = await http_rpc(self.rpc, "eth_getTransactionByHash", [h])
                    except Exception:
                        continue
                    if tx is None:
                        buy = self.pending.pop(h)
                        buy.inclusion = "dropped"
                        self.log_event("dropped", {"hash": h, "is_buy": buy.is_buy})
                    continue

                buy = self.pending.pop(h)
                buy.inclusion = "mined"
                buy.included_at_ms = _now_ms()
                buy.block_number = _hex_int(receipt.get("blockNumber"))
                buy.tx_index = _hex_int(receipt.get("transactionIndex"))
                buy.status = _hex_int(receipt.get("status"))
                self.score_inclusion(buy)
                self.log_event(
                    "included",
                    {
                        "hash": h,
                        "is_buy": buy.is_buy,
                        "lead_ms": buy.lead_ms,
                        "block": buy.block_number,
                        "tx_index": buy.tx_index,
                        "status": buy.status,
                        "gas_price": buy.gas_price,
                        "would_win": buy.would_win,
                    },
                )
                if buy.is_buy:
                    self.completed_buys.append(buy)
                    self.decoded_buy_count += 1
                    if self.decoded_buy_count >= self.stop_after:
                        self._stop.set()
                else:
                    self.non_buy_pending.append(buy)

    async def run(self) -> dict:
        self.out_dir.mkdir(parents=True, exist_ok=True)
        self.log_event(
            "start",
            {
                "wallet": self.wallet,
                "label": self.label,
                "stop_after": self.stop_after,
                "wss": self.wss.split("/v2/")[0] + "/v2/…",
            },
        )

        backoff = 1.0
        while not self._stop.is_set():
            try:
                async with websockets.connect(self.wss, max_size=8 * 1024 * 1024) as ws:
                    rpc = JsonRpc(ws)
                    reader = asyncio.create_task(self._read_loop(ws, rpc))
                    poller = asyncio.create_task(self.poll_receipts())

                    # pending: full tx objects for fromAddress
                    self.pending_sub_id = await rpc.call(
                        "eth_subscribe",
                        [
                            "alchemy_pendingTransactions",
                            {"fromAddress": [self.wallet], "hashesOnly": False},
                        ],
                    )
                    self.log_event("subscribed_pending", {"id": self.pending_sub_id})

                    # mined ground truth (may be unsupported on some apps — non-fatal)
                    try:
                        self.mined_sub_id = await rpc.call(
                            "eth_subscribe",
                            [
                                "alchemy_minedTransactions",
                                {
                                    "addresses": [{"from": self.wallet}],
                                    "includeRemoved": False,
                                    "hashesOnly": False,
                                },
                            ],
                        )
                        self.log_event("subscribed_mined", {"id": self.mined_sub_id})
                    except Exception as e:
                        self.log_event(
                            "mined_subscribe_failed",
                            {
                                "error": str(e)[:300],
                                "note": "continuing with pending-only; misses won't be detected",
                            },
                        )

                    backoff = 1.0
                    stop_task = asyncio.create_task(self._stop.wait())
                    done, pending = await asyncio.wait(
                        {reader, poller, stop_task},
                        return_when=asyncio.FIRST_COMPLETED,
                    )
                    self._stop.set()
                    for t in pending:
                        t.cancel()
                    await asyncio.gather(*pending, return_exceptions=True)
                    if reader in done and reader.exception():
                        raise reader.exception()
            except ConnectionClosed as e:
                if self._stop.is_set():
                    break
                self.log_event("ws_closed", {"code": e.code, "reason": str(e.reason)[:200]})
            except Exception as e:
                if self._stop.is_set():
                    break
                self.log_event("ws_error", {"error": str(e)[:300], "backoff_s": backoff})
                await asyncio.sleep(backoff)
                backoff = min(backoff * 2, 30.0)
                continue
            break

        summary = self.write_summary()
        self.log_event("summary", summary)
        return summary

    async def _read_loop(self, ws, rpc: JsonRpc) -> None:
        async for raw in ws:
            if self._stop.is_set():
                return
            try:
                msg = json.loads(raw)
            except json.JSONDecodeError:
                continue
            if rpc.resolve(msg):
                continue
            if msg.get("method") != "eth_subscription":
                continue
            params = msg.get("params") or {}
            sub = params.get("subscription")
            result = params.get("result")
            if result is None:
                continue
            # mined subscription wraps as { removed, transaction }
            if isinstance(result, dict) and "transaction" in result:
                tx = result["transaction"]
                if sub == self.mined_sub_id:
                    await self.handle_mined_tx(tx)
                else:
                    await self.handle_pending_tx(tx)
            elif isinstance(result, dict) and "hash" in result:
                await self.handle_pending_tx(result)
            elif isinstance(result, str):
                # hashesOnly fallback
                try:
                    tx = await http_rpc(self.rpc, "eth_getTransactionByHash", [result])
                except Exception as e:
                    self.log_event("get_tx_error", {"hash": result, "error": str(e)[:200]})
                    continue
                if tx:
                    await self.handle_pending_tx(tx)


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description="BSC shadow mempool race (no sends)")
    p.add_argument("--wallet", default=DEFAULT_WALLET, help="from-address allowlist (single)")
    p.add_argument("--label", default=DEFAULT_LABEL)
    p.add_argument("--stop-after", type=int, default=15, help="stop after N decoded buys")
    p.add_argument(
        "--wss",
        default=os.environ.get("BSC_WSS", ""),
        help="BSC Alchemy WSS (or set BSC_WSS)",
    )
    p.add_argument(
        "--rpc",
        default=os.environ.get("BSC_RPC", ""),
        help="BSC HTTPS RPC (default: derived from --wss / BSC_WSS)",
    )
    p.add_argument(
        "--out-dir",
        default="",
        help="output directory (default: snapshots/shadow-race/<ts>)",
    )
    return p.parse_args()


def main() -> int:
    args = parse_args()
    wss = args.wss.strip()
    if not wss:
        print(
            "BSC_WSS is required (Alchemy BNB mainnet WSS).\n"
            "  export BSC_WSS=wss://bnb-mainnet.g.alchemy.com/v2/YOUR_KEY",
            file=sys.stderr,
        )
        return 2
    rpc = (args.rpc or derive_rpc_from_wss(wss)).strip()
    ts = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H%M%SZ")
    out_dir = Path(args.out_dir) if args.out_dir else HERE / "snapshots" / "shadow-race" / ts

    race = ShadowRace(
        wss=wss,
        rpc=rpc,
        wallet=args.wallet,
        label=args.label,
        stop_after=args.stop_after,
        out_dir=out_dir,
    )
    print(f"shadow race → {out_dir}", flush=True)
    summary = asyncio.run(race.run())
    print("\n=== SUMMARY ===", flush=True)
    print(json.dumps(summary, indent=2), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
