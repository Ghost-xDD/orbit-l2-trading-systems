#!/usr/bin/env python3
"""Shared constants / RPC for the e492 caller census. Never prints RPC URLs."""
from __future__ import annotations

import json
import os
import time
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = HERE / "out"

SEED = "0x2a16e2aaa49774d4446b1b5732872cf932396b00"
E492_ROUTER = "0xe492912f37c2a4eca45d42dc67548f4c6cd7ce2b"
# One log per swap. topic1 = token_in, topic2 = tx.from (verified against receipts).
SWAP_TOPIC0 = "0x205442d60b70af1203d43cab62352c3b69b94f091be32fe683198057282b5c92"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
USDG = "0x5fc5360d0400a0fd4f2af552add042d716f1d168"
ZERO = "0x0000000000000000000000000000000000000000"
# Robinhood L2 ~100ms blocks. Day buckets are approximate; good enough for cadence.
BLOCKS_PER_DAY = 864_000
UA = "e492-census/1"
DEFAULT_PUBLIC = "https://rpc.mainnet.chain.robinhood.com"


def log(msg: str) -> None:
    print(msg, flush=True)


def topic_addr(topic: str | None) -> str:
    if not topic:
        return ZERO
    return ("0x" + topic[-40:]).lower()


def funding_bucket(token_in: str) -> str:
    a = token_in.lower()
    if a == ZERO:
        return "native"
    if a == WETH:
        return "weth"
    if a == USDG:
        return "usdg"
    return "other"


def load_rpc_url() -> str:
    for key in ("ALCHEMY_RPC", "PUBLIC_RPC", "RPC_URL"):
        v = os.environ.get(key, "").strip()
        if v and "REPLACE" not in v:
            return v
    env_path = ROOT / "core" / ".env"
    if env_path.is_file():
        for line in env_path.read_text().splitlines():
            s = line.strip()
            if not s or s.startswith("#") or "=" not in s:
                continue
            k, v = s.split("=", 1)
            if k in ("ALCHEMY_RPC", "PUBLIC_RPC") and v.strip() and "REPLACE" not in v:
                return v.strip().strip('"').strip("'")
    return DEFAULT_PUBLIC


def rpc_host_label(url: str) -> str:
    if "alchemy.com" in url and "/v2/" in url:
        return url.split("/v2/")[0] + "/v2/<redacted>"
    if "alchemy.com" in url:
        return "alchemy/<redacted>"
    return url.split("/")[2] if "://" in url else "rpc"


def rpc(url: str, method: str, params: list, retries: int = 8, timeout: float = 90.0):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    last: Exception | None = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                url,
                data=body,
                headers={"Content-Type": "application/json", "User-Agent": UA},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                data = json.loads(resp.read())
            if data.get("error"):
                raise RuntimeError(data["error"])
            return data.get("result")
        except Exception as e:
            last = e
            code = getattr(e, "code", None)
            # 400 on a too-wide eth_getLogs range should shrink, not sit in backoff.
            if code == 400 and method == "eth_getLogs":
                raise
            time.sleep((2.0 if code == 429 else 0.45) * (i + 1))
    raise RuntimeError(f"RPC {method}: {last}")


def ensure_out() -> Path:
    OUT.mkdir(parents=True, exist_ok=True)
    return OUT
