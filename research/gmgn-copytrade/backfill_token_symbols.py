#!/usr/bin/env python3
"""Backfill launches.token_symbol for position tokens that are still blank.

Order (matches core):
  1. On-chain eth_call symbol() via PUBLIC_RPC / ALCHEMY_RPC
  2. Optional GMGN OpenAPI token info when GMGN_API_KEY is set

Usage (from repo root, with AWS creds for prod writes OR local DATABASE_URL):

  # dry-run against prod (read via ssm-psql, print what would change):
  python3 research/gmgn-copytrade/backfill_token_symbols.py --dry-run

  # apply locally:
  DATABASE_URL=postgres://... PUBLIC_RPC=https://... \
    GMGN_API_KEY=... python3 research/gmgn-copytrade/backfill_token_symbols.py

Does not write secrets; never commits keys.
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SSM_PSQL = ROOT / "deploy" / "ssm-psql.sh"

SYMBOL_SELECTOR = "0x95d89b41"


def env_rpc() -> str:
    for key in ("PUBLIC_RPC", "ALCHEMY_RPC"):
        v = os.environ.get(key, "").strip()
        if v:
            return v
    # fall back to core/.env if present (local only — never print)
    env_path = ROOT / "core" / ".env"
    if env_path.exists():
        for line in env_path.read_text().splitlines():
            if line.startswith("PUBLIC_RPC=") or line.startswith("ALCHEMY_RPC="):
                return line.split("=", 1)[1].strip()
    raise SystemExit("set PUBLIC_RPC or ALCHEMY_RPC")


def missing_tokens_via_ssm() -> list[str]:
    sql = """
SELECT DISTINCT p.token_address
FROM positions p
LEFT JOIN launches l ON l.token_address = p.token_address
WHERE p.opened_at >= '2026-07-24T00:45:00Z'
  AND (l.token_symbol IS NULL OR btrim(coalesce(l.token_symbol,'')) = '')
ORDER BY 1;
"""
    out = subprocess.check_output([str(SSM_PSQL)], input=sql, text=True)
    toks = []
    for line in out.splitlines():
        line = line.strip()
        if line.startswith("0x") and len(line) >= 42:
            toks.append(line[:42].lower())
    return toks


def eth_call_symbol(rpc: str, token: str) -> str | None:
    body = json.dumps(
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "eth_call",
            "params": [{"to": token, "data": SYMBOL_SELECTOR}, "latest"],
        }
    ).encode()
    req = urllib.request.Request(rpc, data=body, headers={"content-type": "application/json"})
    with urllib.request.urlopen(req, timeout=20) as resp:
        payload = json.load(resp)
    result = payload.get("result")
    if not result or result == "0x":
        return None
    raw = bytes.fromhex(result[2:])
    return decode_symbol_bytes(raw)


def decode_symbol_bytes(raw: bytes) -> str | None:
    if not raw:
        return None
    if len(raw) == 32:
        s = raw.split(b"\x00", 1)[0].decode("utf-8", errors="ignore").strip()
        return s or None
    if len(raw) >= 64:
        offset = int.from_bytes(raw[0:32], "big")
        if offset == 32:
            n = int.from_bytes(raw[32:64], "big")
            if 0 < n <= 32 and len(raw) >= 64 + n:
                s = raw[64 : 64 + n].decode("utf-8", errors="ignore").strip()
                return s or None
    s = raw.split(b"\x00", 1)[0].decode("utf-8", errors="ignore").strip()
    return s[:32] if s else None


def gmgn_symbol(api_key: str, token: str) -> str | None:
    ts = int(time.time())
    cid = str(uuid.uuid4())
    url = (
        f"https://openapi.gmgn.ai/v1/token/info"
        f"?chain=robinhood&address={token}&timestamp={ts}&client_id={cid}"
    )
    req = urllib.request.Request(
        url,
        headers={
            "X-APIKEY": api_key,
            "Content-Type": "application/json",
            "User-Agent": "radar-backfill-token-symbols",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            body = json.load(resp)
    except urllib.error.HTTPError as e:
        print(f"  gmgn HTTP {e.code} for {token}", file=sys.stderr)
        return None
    obj = body.get("data", body)
    sym = (obj.get("symbol") or "").strip()
    return sym[:32] if sym else None


def apply_via_ssm(token: str, symbol: str) -> None:
    # escape single quotes for SQL literal
    safe = symbol.replace("'", "''")
    sql = f"""
UPDATE launches SET token_symbol = '{safe}'
WHERE token_address = lower('{token}')
  AND (token_symbol IS NULL OR btrim(coalesce(token_symbol,'')) = '');
INSERT INTO launches (token_address, pool_address, weth_is_token0, fee_tier, launch_block, token_symbol)
SELECT lower('{token}'), '', true, 0, 0, '{safe}'
WHERE NOT EXISTS (SELECT 1 FROM launches WHERE token_address = lower('{token}'));
"""
    # Note: insert path is a last-resort for tokens with no launch row at all.
    # pool_address '' may violate constraints — prefer update-only when possible.
    sql = f"""
UPDATE launches SET token_symbol = '{safe}'
WHERE token_address = lower('{token}')
  AND (token_symbol IS NULL OR btrim(coalesce(token_symbol,'')) = '');
"""
    subprocess.run([str(SSM_PSQL)], input=sql, text=True, check=True)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--limit", type=int, default=100)
    args = ap.parse_args()

    rpc = env_rpc()
    gmgn_key = os.environ.get("GMGN_API_KEY", "").strip()
    if not gmgn_key:
        gmgn_env = Path.home() / ".config" / "gmgn" / ".env"
        if gmgn_env.exists():
            for line in gmgn_env.read_text().splitlines():
                if line.startswith("GMGN_API_KEY="):
                    gmgn_key = line.split("=", 1)[1].strip().strip('"').strip("'")
                    break

    tokens = missing_tokens_via_ssm()[: args.limit]
    print(f"missing symbols: {len(tokens)} (showing/limit {args.limit})", file=sys.stderr)
    filled = 0
    for tok in tokens:
        sym = None
        try:
            sym = eth_call_symbol(rpc, tok)
        except Exception as e:
            print(f"  on-chain fail {tok}: {e}", file=sys.stderr)
        src = "chain"
        if not sym and gmgn_key:
            try:
                sym = gmgn_symbol(gmgn_key, tok)
                src = "gmgn"
            except Exception as e:
                print(f"  gmgn fail {tok}: {e}", file=sys.stderr)
        if not sym:
            print(f"MISS {tok}")
            continue
        print(f"{'DRY ' if args.dry_run else ''}{src:5} {tok} -> {sym}")
        if not args.dry_run:
            apply_via_ssm(tok, sym)
        filled += 1
        time.sleep(0.15)
    print(f"done: filled {filled}/{len(tokens)}", file=sys.stderr)


if __name__ == "__main__":
    main()
