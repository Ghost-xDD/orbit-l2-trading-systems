#!/usr/bin/env python3
"""Backfill `launches.token_symbol` from each token's ERC-20 `symbol()`.

Migration `0021` added the column but only new discoveries populate it. This
fills historical rows so the Copied trades panel can show SYMBOL · 0x… for
tokens we already know about.

By default only tokens that appear in `leader_trades` or `positions` are
resolved — the full `launches` table is ~57k rows and mostly never shown.
Pass `--all-launches` to process every NULL row.

Best-effort and idempotent: rows that already have a symbol are skipped;
tokens whose `symbol()` reverts, returns empty, or uses a non-decodable
return type are left NULL (same posture as `chain::token_symbol`).

Dry-run by default; write with `--commit`.

    python3 deploy/backfill-token-symbols.py            # dry run (dashboard tokens)
    python3 deploy/backfill-token-symbols.py --commit   # apply
    python3 deploy/backfill-token-symbols.py --all-launches --commit
"""
from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor, as_completed

# Prefer ALCHEMY_RPC / PUBLIC_RPC from the box `.env` (see main()); this is
# only the last-resort public endpoint.
DEFAULT_RPC = "https://rpc.mainnet.chain.robinhood.com"
# keccak256("symbol()")[:4]
SYMBOL_SELECTOR = "0x95d89b41"
MAX_SYMBOL_LEN = 32
# Alchemy handles this fan-out fine; public RPC does not.
DEFAULT_WORKERS = 32


def psql(sql: str, tuples_only: bool = True) -> str:
    cmd = [
        "docker", "compose", "exec", "-T", "db",
        "psql", "-U", "radar", "-d", "radar",
        "-v", "ON_ERROR_STOP=1",
    ]
    if tuples_only:
        cmd += ["-t", "-A", "-F", "\t"]
    cmd += ["-c", sql]
    return subprocess.run(
        cmd, capture_output=True, text=True, check=True
    ).stdout


def eth_call(rpc: str, to: str, data: str) -> str | None:
    payload = json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_call",
        "params": [{"to": to, "data": data}, "latest"],
    }).encode()
    req = urllib.request.Request(
        rpc,
        data=payload,
        headers={"content-type": "application/json"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            body = json.loads(resp.read().decode())
    except (urllib.error.URLError, TimeoutError, json.JSONDecodeError, ValueError):
        return None
    if body.get("error"):
        return None
    result = body.get("result")
    if not isinstance(result, str) or not result.startswith("0x"):
        return None
    return result


def _clean_symbol(raw: str) -> str | None:
    # Strip NULs / non-printables that show up in bytes32 padding and odd
    # token contracts. Keep common ticker chars.
    cleaned = "".join(ch for ch in raw if 32 <= ord(ch) < 127).strip()
    if not cleaned or len(cleaned) > MAX_SYMBOL_LEN:
        return None
    # Reject obvious garbage (all punctuation, hex-looking selector dumps).
    if not re.search(r"[A-Za-z0-9]", cleaned):
        return None
    return cleaned


def decode_symbol(hexdata: str) -> str | None:
    """Decode either ABI-encoded `string` or legacy `bytes32` symbol returns."""
    h = hexdata[2:] if hexdata.startswith("0x") else hexdata
    if len(h) < 64:
        return None
    try:
        raw = bytes.fromhex(h)
    except ValueError:
        return None

    # Dynamic string: word0 = offset (usually 32), word1 = length, then bytes.
    if len(raw) >= 64:
        offset = int.from_bytes(raw[0:32], "big")
        if offset == 32 and len(raw) >= 64:
            length = int.from_bytes(raw[32:64], "big")
            if 0 < length <= MAX_SYMBOL_LEN and len(raw) >= 64 + length:
                try:
                    return _clean_symbol(raw[64:64 + length].decode("utf-8"))
                except UnicodeDecodeError:
                    pass

    # Legacy bytes32: first 32 bytes are the ASCII symbol, NUL-padded.
    try:
        return _clean_symbol(raw[:32].split(b"\x00", 1)[0].decode("utf-8"))
    except UnicodeDecodeError:
        return None


def fetch_symbol(rpc: str, token: str) -> tuple[str, str | None]:
    result = eth_call(rpc, token, SYMBOL_SELECTOR)
    if not result or result in ("0x", "0x0"):
        return token, None
    return token, decode_symbol(result)


def sql_quote(s: str) -> str:
    return "'" + s.replace("'", "''") + "'"


def resolve_rpc(cli_rpc: str | None) -> str:
    if cli_rpc:
        return cli_rpc
    for key in ("ALCHEMY_RPC", "PUBLIC_RPC"):
        val = os.environ.get(key, "").strip()
        if val:
            return val
    return DEFAULT_RPC


def select_tokens(all_launches: bool, limit: int) -> list[str]:
    limit_sql = f" LIMIT {int(limit)}" if limit > 0 else ""
    if all_launches:
        sql = (
            "SELECT token_address FROM launches "
            "WHERE token_symbol IS NULL "
            f"ORDER BY token_address{limit_sql};"
        )
    else:
        # Dashboard-relevant only: tokens we've actually traded / observed
        # as a leader fill.
        sql = f"""
SELECT DISTINCT token FROM (
    SELECT token FROM leader_trades
    UNION
    SELECT token_address AS token FROM positions
) t
LEFT JOIN launches l ON l.token_address = t.token
WHERE l.token_address IS NULL OR l.token_symbol IS NULL
ORDER BY token{limit_sql};
"""
    out = psql(sql)
    return [line.strip() for line in out.splitlines() if line.strip()]


def ensure_launch_rows(tokens: list[str]) -> None:
    """Insert stub launch rows for leader/position tokens never in `launches`.

    Copytrade can observe a token without a scanner PoolCreated row (e.g.
    V2/V4 observed routes). The dashboard JOIN still needs a launches row
    to hang `token_symbol` on.
    """
    if not tokens:
        return
    values = ",\n".join(
        # Minimal stub: pool/fee unknown; conflict no-ops if a real row exists.
        f"({sql_quote(t)}, '', true, 0, 0)" for t in tokens
    )
    sql = f"""
INSERT INTO launches (token_address, pool_address, weth_is_token0, fee_tier, launch_block)
VALUES
{values}
ON CONFLICT (token_address) DO NOTHING;
"""
    psql(sql, tuples_only=False)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--commit", action="store_true",
                    help="Write updates (default is dry-run)")
    ap.add_argument("--rpc", default=None,
                    help="JSON-RPC HTTP endpoint (default: $ALCHEMY_RPC / $PUBLIC_RPC)")
    ap.add_argument("--workers", type=int, default=DEFAULT_WORKERS,
                    help=f"Concurrent eth_call workers (default {DEFAULT_WORKERS})")
    ap.add_argument("--limit", type=int, default=0,
                    help="Optional cap on how many NULL rows to process (0 = all)")
    ap.add_argument("--batch-size", type=int, default=2000,
                    help="Commit UPDATE statements in batches of this size")
    ap.add_argument("--all-launches", action="store_true",
                    help="Process every launches row with NULL symbol (~57k)")
    args = ap.parse_args()

    rpc = resolve_rpc(args.rpc)
    print(f"rpc={rpc.split('?')[0]} workers={args.workers} "
          f"scope={'all-launches' if args.all_launches else 'leader+positions'}")

    tokens = select_tokens(args.all_launches, args.limit)
    print(f"tokens missing symbol: {len(tokens)}")
    if not tokens:
        return 0

    resolved: list[tuple[str, str]] = []
    failed = 0
    t0 = time.time()
    with ThreadPoolExecutor(max_workers=max(1, args.workers)) as pool:
        futs = {pool.submit(fetch_symbol, rpc, t): t for t in tokens}
        for i, fut in enumerate(as_completed(futs), 1):
            token, symbol = fut.result()
            if symbol:
                resolved.append((token, symbol))
            else:
                failed += 1
            if i % 100 == 0 or i == len(tokens):
                rate = i / max(time.time() - t0, 0.001)
                print(f"  progress {i}/{len(tokens)} "
                      f"(ok={len(resolved)} fail={failed} {rate:.0f}/s)")

    elapsed = time.time() - t0
    print(f"resolved {len(resolved)} / {len(tokens)} in {elapsed:.1f}s "
          f"({failed} left NULL)")
    for token, symbol in sorted(resolved, key=lambda x: x[1].lower())[:30]:
        print(f"  {symbol:12s}  {token}")
    if len(resolved) > 30:
        print(f"  … and {len(resolved) - 30} more")

    if not args.commit:
        print("dry-run only; re-run with --commit to write")
        return 0

    if not resolved:
        print("nothing to write")
        return 0

    # Ensure JOIN targets exist for any leader/position-only tokens.
    ensure_launch_rows([t for t, _ in resolved])

    written = 0
    batch = max(1, args.batch_size)
    for start in range(0, len(resolved), batch):
        chunk = resolved[start:start + batch]
        values = ",\n".join(
            f"({sql_quote(t)}, {sql_quote(s)})" for t, s in chunk
        )
        sql = f"""
BEGIN;
UPDATE launches AS l
SET token_symbol = v.symbol
FROM (VALUES
{values}
) AS v(token_address, symbol)
WHERE l.token_address = v.token_address
  AND l.token_symbol IS NULL;
COMMIT;
"""
        psql(sql, tuples_only=False)
        written += len(chunk)
        print(f"  wrote {written}/{len(resolved)}")

    remaining = psql("""
SELECT COUNT(*) FROM (
    SELECT DISTINCT token FROM (
        SELECT token FROM leader_trades
        UNION
        SELECT token_address AS token FROM positions
    ) t
    LEFT JOIN launches l ON l.token_address = t.token
    WHERE l.token_symbol IS NULL
) x;
""").strip()
    print(f"committed {len(resolved)} symbols; "
          f"dashboard tokens still NULL: {remaining}")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except subprocess.CalledProcessError as e:
        sys.stderr.write(e.stderr or str(e))
        raise SystemExit(1)
