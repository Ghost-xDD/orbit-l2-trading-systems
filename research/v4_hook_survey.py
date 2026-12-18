"""Survey the hooks actually present in live V4 leader flow.

Takes the prod `leader_trades` V4 tx hashes, pulls each receipt's V4 `Swap`
log to get its PoolId, then resolves each distinct PoolId to its full
PoolKey via the `PoolManager.Initialize` log — the same tier-3 path
`venues::pool_key::fetch_pool_key` uses. Verifies every decoded key against
keccak(abi.encode(...)) == poolId before reporting it.

Answers V4 plan §10 Q3 ("what is the dominant hook") scoped to what we
actually need to trade, rather than the whole-chain pool distribution.
"""

import json
import os
import subprocess
import sys
from collections import defaultdict

RPC = os.environ["RPC"]
POOL_MANAGER = "0x8366a39CC670B4001A1121B8F6A443A643e40951"
SWAP_TOPIC0 = "0x40e9cecb9f5f1f1c5b9c97dec2917b7ee92e57ba5563708daca94dd84ad7112f"
INITIALIZE_TOPIC0 = "0xdd466e674ea557f56295e2d0218a125ea4b4f0f6f3307b95f85e6110838d6438"

# Upstream v4-core Hooks.sol, bits 0-13 (ALL_HOOK_MASK = 0x3FFF).
HOOK_FLAGS = [
    (13, "BEFORE_INITIALIZE"),
    (12, "AFTER_INITIALIZE"),
    (11, "BEFORE_ADD_LIQUIDITY"),
    (10, "AFTER_ADD_LIQUIDITY"),
    (9, "BEFORE_REMOVE_LIQUIDITY"),
    (8, "AFTER_REMOVE_LIQUIDITY"),
    (7, "BEFORE_SWAP"),
    (6, "AFTER_SWAP"),
    (5, "BEFORE_DONATE"),
    (4, "AFTER_DONATE"),
    (3, "BEFORE_SWAP_RETURNS_DELTA"),
    (2, "AFTER_SWAP_RETURNS_DELTA"),
    (1, "AFTER_ADD_LIQUIDITY_RETURNS_DELTA"),
    (0, "AFTER_REMOVE_LIQUIDITY_RETURNS_DELTA"),
]


def cast(*args):
    out = subprocess.run(
        ["cast", *args, "--rpc-url", RPC],
        capture_output=True,
        text=True,
        check=True,
    )
    return out.stdout.strip()


def pool_id_for_tx(tx):
    receipt = json.loads(cast("receipt", tx, "--json"))
    for log in receipt["logs"]:
        topics = log.get("topics") or []
        if topics and topics[0].lower() == SWAP_TOPIC0:
            return topics[1].lower()
    return None


def decode_initialize(log):
    """Mirror of `venues::pool_key::decode_initialize_log`."""
    topics = log["topics"]
    pool_id = topics[1].lower()
    currency0 = "0x" + topics[2][-40:]
    currency1 = "0x" + topics[3][-40:]
    data = bytes.fromhex(log["data"][2:])
    assert len(data) == 32 * 5, f"unexpected Initialize data length {len(data)}"
    fee = int.from_bytes(data[28:32], "big")
    tick_spacing = int.from_bytes(data[60:64], "big", signed=True)
    hooks = "0x" + data[76:96].hex()
    return pool_id, {
        "currency0": currency0,
        "currency1": currency1,
        "fee": fee,
        "tick_spacing": tick_spacing,
        "hooks": hooks,
    }


def verify(pool_id, key):
    """keccak256(abi.encode(currency0, currency1, fee, tickSpacing, hooks))."""
    enc = cast(
        "abi-encode",
        "f(address,address,uint24,int24,address)",
        key["currency0"],
        key["currency1"],
        str(key["fee"]),
        str(key["tick_spacing"]),
        key["hooks"],
    )
    derived = subprocess.run(
        ["cast", "keccak", enc], capture_output=True, text=True, check=True
    ).stdout.strip()
    return derived.lower() == pool_id.lower()


def pool_key_for(pool_id):
    raw = cast(
        "logs",
        "--from-block",
        "0",
        "--to-block",
        "latest",
        "--address",
        POOL_MANAGER,
        INITIALIZE_TOPIC0,
        pool_id,
        "--json",
    )
    logs = json.loads(raw)
    for log in logs:
        decoded_id, key = decode_initialize(log)
        if decoded_id == pool_id:
            return key, log["blockNumber"]
    return None, None


def hook_flags(hooks):
    v = int(hooks, 16)
    return [name for bit, name in HOOK_FLAGS if v & (1 << bit)]


def main():
    txs = [l.strip() for l in sys.stdin if l.strip()]
    pools = defaultdict(int)
    for tx in txs:
        pid = pool_id_for_tx(tx)
        if pid:
            pools[pid] += 1

    print(f"{len(txs)} V4 leader trades -> {len(pools)} distinct pools\n")
    hooks_tally = defaultdict(lambda: {"pools": 0, "trades": 0})
    currency_tally = defaultdict(lambda: {"pools": 0, "trades": 0})
    for pid, trades in sorted(pools.items(), key=lambda kv: -kv[1]):
        key, block = pool_key_for(pid)
        if key is None:
            print(f"{pid}  trades={trades}  UNRESOLVED (no Initialize log found)")
            continue
        ok = verify(pid, key)
        flags = hook_flags(key["hooks"])
        native = key["currency0"] == "0x" + "00" * 20
        print(
            f"{pid}  trades={trades}  verified={ok}  block={block}\n"
            f"    currency0={key['currency0']}{'  (NATIVE ETH)' if native else ''}\n"
            f"    currency1={key['currency1']}\n"
            f"    fee={key['fee']}{'  (DYNAMIC)' if key['fee'] == 0x800000 else ''}"
            f"  tickSpacing={key['tick_spacing']}\n"
            f"    hooks={key['hooks']}\n"
            f"    flags={flags or ['none']}\n"
        )
        h = hooks_tally[key["hooks"]]
        h["pools"] += 1
        h["trades"] += trades

        quote = "native-ETH" if native else "WETH-or-other"
        fee_kind = "dynamic-fee" if key["fee"] == 0x800000 else "static-fee"
        c = currency_tally[f"{quote} / {fee_kind}"]
        c["pools"] += 1
        c["trades"] += trades

    print("=== hook summary (leader flow only) ===")
    total_trades = sum(s["trades"] for s in hooks_tally.values())
    for hooks, stat in sorted(hooks_tally.items(), key=lambda kv: -kv[1]["trades"]):
        pct = 100 * stat["trades"] / total_trades if total_trades else 0
        flags = hook_flags(hooks)
        rewrites = any("RETURNS_DELTA" in f and "SWAP" in f for f in flags)
        print(
            f"{hooks}  pools={stat['pools']}  trades={stat['trades']} ({pct:.0f}%)"
            f"  can_rewrite_swap_amounts={rewrites}  flags={flags or ['none']}"
        )

    print("\n=== quote-currency / fee mix ===")
    for label, stat in sorted(currency_tally.items()):
        print(f"{label}: pools={stat['pools']} trades={stat['trades']}")


if __name__ == "__main__":
    main()
