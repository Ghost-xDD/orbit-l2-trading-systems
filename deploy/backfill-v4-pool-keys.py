#!/usr/bin/env python3
"""Backfill `v4_pools` for every V4 pool a leader traded but the indexer missed.

Why this exists
---------------
`venues::indexer` seeds its cursor at the current head on first boot and never
scans history (a deliberate tradeoff — its doc comment calls the pre-warm "a
pure performance optimization, not a correctness requirement", on the
assumption the on-demand fallback covers older pools). The fallback,
`pool_key::fetch_pool_key`, built its `eth_getLogs` filter without a block
range; `eth_getLogs` defaults both `fromBlock` and `toBlock` to `latest`, so it
searched exactly one block and resolved nothing. Measured on prod 2026-07-27:
0 of 18 leader-traded pools resolved, while the same filter with an explicit
range resolved 18 of 18.

With the filter fixed, `resolve::ensure_v4_pool_key` re-resolves these lazily
on the next sighting of each token. This script does it eagerly instead, so
the first post-fix trade on an already-seen token hits a warm `v4_pools` row
instead of paying the ~1.7s genesis scan inline on the watcher's path.

Idempotent: `upsert_v4_pool` is `ON CONFLICT DO NOTHING`, and every key is
verified against its `PoolId` (keccak256 of the ABI-encoded key) before being
written — an unverifiable key is skipped, never stored.

Dry-run by default; write with `--commit`.

    python3 deploy/backfill-v4-pool-keys.py            # dry run
    python3 deploy/backfill-v4-pool-keys.py --commit   # apply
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
from concurrent.futures import ThreadPoolExecutor, as_completed

# Prefer ALCHEMY_RPC / PUBLIC_RPC from the box `.env`; last-resort public node.
DEFAULT_RPC = "https://rpc.mainnet.chain.robinhood.com"
# keccak256("Initialize(bytes32,address,address,uint24,int24,address,uint160,int24)")
INITIALIZE_TOPIC0 = (
    "0xdd466e674ea557f56295e2d0218a125ea4b4f0f6f3307b95f85e6110838d6438"
)
# A genesis-spanning scan per pool is ~1.7s, so fan out — but stay modest,
# these are heavier than an eth_call.
DEFAULT_WORKERS = 8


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


def rpc_call(rpc: str, method: str, params: list) -> dict:
    payload = json.dumps(
        {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
    ).encode()
    req = urllib.request.Request(
        rpc, data=payload,
        headers={"content-type": "application/json"}, method="POST",
    )
    with urllib.request.urlopen(req, timeout=90) as resp:
        return json.load(resp)


def keccak256(data: bytes) -> bytes:
    """Keccak-256. Uses pysha3/eth-hash if present, else a pure-Python fallback."""
    try:
        from Crypto.Hash import keccak as _k  # pycryptodome
        h = _k.new(digest_bits=256)
        h.update(data)
        return h.digest()
    except ImportError:
        pass
    try:
        from eth_hash.auto import keccak as _keccak
        return _keccak(data)
    except ImportError:
        pass
    return _keccak_fallback(data)


def _keccak_fallback(data: bytes) -> bytes:
    """Minimal Keccak-256, so this script has no hard third-party dependency."""
    rate, width = 136, 200
    rc = [
        0x0000000000000001, 0x0000000000008082, 0x800000000000808A,
        0x8000000080008000, 0x000000000000808B, 0x0000000080000001,
        0x8000000080008081, 0x8000000000008009, 0x000000000000008A,
        0x0000000000000088, 0x0000000080008009, 0x000000008000000A,
        0x000000008000808B, 0x800000000000008B, 0x8000000000008089,
        0x8000000000008003, 0x8000000000008002, 0x8000000000000080,
        0x000000000000800A, 0x800000008000000A, 0x8000000080008081,
        0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
    ]
    rot = [
        [0, 36, 3, 41, 18], [1, 44, 10, 45, 2], [62, 6, 43, 15, 61],
        [28, 55, 25, 21, 56], [27, 20, 39, 8, 14],
    ]
    mask = (1 << 64) - 1

    def rol(x, n):
        return ((x << n) | (x >> (64 - n))) & mask

    def keccak_f(state):
        for rnd in range(24):
            c = [state[x][0] ^ state[x][1] ^ state[x][2] ^ state[x][3] ^ state[x][4]
                 for x in range(5)]
            d = [c[(x - 1) % 5] ^ rol(c[(x + 1) % 5], 1) for x in range(5)]
            for x in range(5):
                for y in range(5):
                    state[x][y] ^= d[x]
            b = [[0] * 5 for _ in range(5)]
            for x in range(5):
                for y in range(5):
                    b[y][(2 * x + 3 * y) % 5] = rol(state[x][y], rot[x][y])
            for x in range(5):
                for y in range(5):
                    state[x][y] = b[x][y] ^ ((~b[(x + 1) % 5][y]) & b[(x + 2) % 5][y])
            state[0][0] ^= rc[rnd]
        return state

    padded = bytearray(data)
    padded.append(0x01)
    while len(padded) % rate != 0:
        padded.append(0x00)
    padded[-1] |= 0x80

    state = [[0] * 5 for _ in range(5)]
    for offset in range(0, len(padded), rate):
        block = padded[offset:offset + rate]
        for i in range(rate // 8):
            lane = int.from_bytes(block[i * 8:(i + 1) * 8], "little")
            state[i % 5][i // 5] ^= lane
        state = keccak_f(state)

    out = bytearray()
    while len(out) < 32:
        for i in range(rate // 8):
            if len(out) >= 32:
                break
            out += state[i % 5][i // 5].to_bytes(8, "little")
    return bytes(out[:32])


def abi_encode_pool_key(key: dict) -> bytes:
    """`abi.encode(currency0, currency1, fee, tickSpacing, hooks)` — five words.

    Mirrors `PoolKey::derive_pool_id` in `core/src/venues/pool_key.rs`.
    """
    def word_addr(a: str) -> bytes:
        return bytes(12) + bytes.fromhex(a[2:].rjust(40, "0"))

    def word_uint(v: int) -> bytes:
        return v.to_bytes(32, "big")

    def word_int(v: int) -> bytes:
        return (v & ((1 << 256) - 1)).to_bytes(32, "big")

    return (
        word_addr(key["currency0"])
        + word_addr(key["currency1"])
        + word_uint(key["fee"])
        + word_int(key["tick_spacing"])
        + word_addr(key["hooks"])
    )


def derive_pool_id(key: dict) -> str:
    return "0x" + keccak256(abi_encode_pool_key(key)).hex()


def fetch_pool_key(rpc: str, pool_manager: str, pool_id: str):
    """Resolve one pool's key from its `Initialize` log.

    The explicit `fromBlock`/`toBlock` is the whole point — see the module
    docstring. `topics[1]` pins the result to a single log, so scanning from
    genesis is cheap despite the range.
    """
    try:
        body = rpc_call(rpc, "eth_getLogs", [{
            "address": pool_manager,
            "topics": [INITIALIZE_TOPIC0, pool_id],
            "fromBlock": "earliest",
            "toBlock": "latest",
        }])
    except (urllib.error.URLError, TimeoutError, json.JSONDecodeError) as e:
        return pool_id, None, f"rpc error: {e}"
    if "error" in body:
        return pool_id, None, f"rpc error: {body['error']}"
    logs = body.get("result") or []
    if not logs:
        return pool_id, None, "no Initialize log found"

    log = logs[0]
    topics, data = log["topics"], log["data"][2:]
    if len(topics) < 4 or len(data) != 64 * 5:
        return pool_id, None, "unexpected Initialize log shape"

    words = [data[i * 64:(i + 1) * 64] for i in range(5)]
    tick_spacing = int(words[1], 16)
    if tick_spacing >= 1 << 23:  # int24, two's complement
        tick_spacing -= 1 << 24
    key = {
        "currency0": "0x" + topics[2][26:],
        "currency1": "0x" + topics[3][26:],
        "fee": int(words[0], 16),
        "tick_spacing": tick_spacing,
        "hooks": "0x" + words[2][24:],
        "block_number": int(log["blockNumber"], 16),
    }
    # Never trust a log's data over the invariant — same posture as
    # `resolve::resolve_v4_pool_key` and `indexer::index_log`.
    derived = derive_pool_id(key)
    if derived.lower() != pool_id.lower():
        return pool_id, None, f"PoolId verification failed (derived {derived})"
    return pool_id, key, None


def sql_quote(s: str) -> str:
    return "'" + s.replace("'", "''") + "'"


def resolve_rpc(cli_rpc: str | None) -> str:
    if cli_rpc:
        return cli_rpc
    for env_key in ("ALCHEMY_RPC", "PUBLIC_RPC"):
        val = os.environ.get(env_key, "").strip()
        if val:
            return val
    return DEFAULT_RPC


def resolve_pool_manager(cli_pm: str | None) -> str | None:
    if cli_pm:
        return cli_pm
    val = os.environ.get("V4_POOL_MANAGER", "").strip()
    return val or None


def select_missing_pools(limit: int) -> list[str]:
    """V4 pool ids referenced by a stored route but absent from `v4_pools`."""
    limit_sql = f" LIMIT {int(limit)}" if limit > 0 else ""
    sql = f"""
SELECT DISTINCT vr.pool_id
FROM venue_registry vr
LEFT JOIN v4_pools p ON p.pool_id = vr.pool_id
WHERE vr.venue = 'v4' AND vr.pool_id IS NOT NULL AND p.pool_id IS NULL
ORDER BY vr.pool_id{limit_sql};
"""
    return [line.strip() for line in psql(sql).splitlines() if line.strip()]


def insert_pool_keys(resolved: list[tuple[str, dict]]) -> None:
    values = ",\n".join(
        "({}, {}, {}, {}, {}, {}, {})".format(
            sql_quote(pool_id),
            sql_quote(k["currency0"]),
            sql_quote(k["currency1"]),
            int(k["fee"]),
            int(k["tick_spacing"]),
            sql_quote(k["hooks"]),
            int(k["block_number"]),
        )
        for pool_id, k in resolved
    )
    sql = f"""
INSERT INTO v4_pools
    (pool_id, currency0, currency1, fee, tick_spacing, hooks, block_number)
VALUES
{values}
ON CONFLICT (pool_id) DO NOTHING;
"""
    psql(sql, tuples_only=False)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--commit", action="store_true",
                    help="Write rows (default is dry-run)")
    ap.add_argument("--rpc", default=None,
                    help="JSON-RPC HTTP endpoint (default: $ALCHEMY_RPC / $PUBLIC_RPC)")
    ap.add_argument("--pool-manager", default=None,
                    help="V4 PoolManager address (default: $V4_POOL_MANAGER)")
    ap.add_argument("--workers", type=int, default=DEFAULT_WORKERS,
                    help=f"Concurrent eth_getLogs workers (default {DEFAULT_WORKERS})")
    ap.add_argument("--limit", type=int, default=0,
                    help="Cap how many pools to process (0 = all)")
    args = ap.parse_args()

    pool_manager = resolve_pool_manager(args.pool_manager)
    if not pool_manager:
        print("V4_POOL_MANAGER is not set and --pool-manager was not passed",
              file=sys.stderr)
        return 2
    rpc = resolve_rpc(args.rpc)
    print(f"rpc={rpc.split('?')[0]} pool_manager={pool_manager} "
          f"workers={args.workers}")

    # Self-check the local keccak before trusting it to gate writes.
    known_key = {
        "currency0": "0x0000000000000000000000000000000000000000",
        "currency1": "0xf12d7850fdfacb3aef433b96a76774a62353cccc",
        "fee": 0,
        "tick_spacing": 200,
        "hooks": "0x31200554eca1eff6d130dbec7975afa1234b60cc",
    }
    expected = "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03"
    if derive_pool_id(known_key) != expected:
        print("keccak256/PoolId self-check FAILED; refusing to run "
              "(install pycryptodome or eth-hash)", file=sys.stderr)
        return 2
    print("keccak256/PoolId self-check ok (reference CARCAT pool)")

    pools = select_missing_pools(args.limit)
    print(f"v4 pools referenced by a route but missing from v4_pools: {len(pools)}")
    if not pools:
        return 0

    resolved: list[tuple[str, dict]] = []
    failures: list[tuple[str, str]] = []
    t0 = time.time()
    with ThreadPoolExecutor(max_workers=max(1, args.workers)) as pool:
        futs = {pool.submit(fetch_pool_key, rpc, pool_manager, p): p for p in pools}
        for i, fut in enumerate(as_completed(futs), 1):
            pool_id, key, err = fut.result()
            if key:
                resolved.append((pool_id, key))
            else:
                failures.append((pool_id, err or "unknown"))
            if i % 10 == 0 or i == len(pools):
                print(f"  progress {i}/{len(pools)} "
                      f"(ok={len(resolved)} fail={len(failures)})")

    print(f"resolved {len(resolved)} / {len(pools)} in {time.time() - t0:.1f}s")
    native = "0x0000000000000000000000000000000000000000"
    for pool_id, k in sorted(resolved, key=lambda x: x[1]["block_number"]):
        quote = "native" if native in (k["currency0"], k["currency1"]) else "erc20"
        hooked = "no-hook" if k["hooks"] == native else k["hooks"][:12]
        print(f"  {pool_id[:14]}…  blk={k['block_number']:<9} "
              f"fee={k['fee']:<8} {quote:6} {hooked}")
    for pool_id, err in failures:
        print(f"  SKIP {pool_id[:14]}…  {err}")

    if not args.commit:
        print("dry-run only; re-run with --commit to write")
        return 0
    if not resolved:
        print("nothing to write")
        return 0

    insert_pool_keys(resolved)
    print(f"wrote {len(resolved)} v4_pools rows (ON CONFLICT DO NOTHING)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
