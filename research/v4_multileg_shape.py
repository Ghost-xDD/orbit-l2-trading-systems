"""Are the multi-leg V4 leader routes linear chains, or split routes?

This decides how much work multi-leg support actually is. A linear chain
(WETH -> A -> B -> token) maps directly onto one `PathKey[]` and is a loop
inside a single `unlockCallback`. A split route (input fanned across
parallel paths, outputs merged) needs multiple paths plus portion weights,
which is a materially bigger build and a bigger simulation surface.

For each tx we reconstruct every swap leg as (tokenIn, amountIn) ->
(tokenOut, amountOut), then test whether the legs form a single path where
each leg's output feeds the next leg's input.

Sign conventions differ by venue and are easy to get backwards:
  - V3 `Swap` emits the *pool's* delta: positive = pool received (swapper
    paid it in), negative = pool paid out.
  - V4 `Swap` emits the *swapper's* delta: negative = swapper paid in,
    positive = swapper received.
  - V2 `Swap` emits explicit amount{0,1}{In,Out} and needs no sign logic.
"""

import json
import os
import subprocess
import sys
from collections import Counter, defaultdict

RPC = os.environ["RPC"]
POOL_MANAGER = "0x8366a39CC670B4001A1121B8F6A443A643e40951"

V2_SWAP = "0xd78ad95fa46c994b6551d0da85fc275fe613ce37657fb8d5e3d130840159d822"
V3_SWAP = "0xc42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67"
V4_SWAP = "0x40e9cecb9f5f1f1c5b9c97dec2917b7ee92e57ba5563708daca94dd84ad7112f"
INITIALIZE = "0xdd466e674ea557f56295e2d0218a125ea4b4f0f6f3307b95f85e6110838d6438"

_v4_cache = {}
_v3_cache = {}


def cast(*args):
    return subprocess.run(
        ["cast", *args, "--rpc-url", RPC], capture_output=True, text=True, check=True
    ).stdout.strip()


def word(data, i):
    return data[i * 32 : (i + 1) * 32]


def signed(b):
    return int.from_bytes(b, "big", signed=True)


def v4_currencies(pool_id):
    if pool_id not in _v4_cache:
        logs = json.loads(
            cast("logs", "--from-block", "0", "--to-block", "latest",
                 "--address", POOL_MANAGER, INITIALIZE, pool_id, "--json")
        )
        pair = None
        for log in logs:
            t = log["topics"]
            if t[1].lower() == pool_id:
                pair = ("0x" + t[2][-40:], "0x" + t[3][-40:])
                break
        _v4_cache[pool_id] = pair
    return _v4_cache[pool_id]


def v3_currencies(pool):
    if pool not in _v3_cache:
        try:
            t0 = cast("call", pool, "token0()(address)").lower()
            t1 = cast("call", pool, "token1()(address)").lower()
            _v3_cache[pool] = (t0, t1)
        except subprocess.CalledProcessError:
            _v3_cache[pool] = None
    return _v3_cache[pool]


def legs_for(receipt):
    """Return ordered [(venue, tokenIn, amtIn, tokenOut, amtOut)]."""
    out = []
    for log in receipt["logs"]:
        topics = log.get("topics") or []
        if not topics:
            continue
        t = topics[0].lower()
        data = bytes.fromhex(log["data"][2:])

        if t == V4_SWAP:
            pair = v4_currencies(topics[1].lower())
            if not pair:
                continue
            a0, a1 = signed(word(data, 0)), signed(word(data, 1))
            # swapper delta: negative = paid in, positive = received
            if a0 < 0:
                out.append(("v4", pair[0], -a0, pair[1], a1))
            else:
                out.append(("v4", pair[1], -a1, pair[0], a0))

        elif t == V3_SWAP:
            pair = v3_currencies(log["address"].lower())
            if not pair:
                continue
            a0, a1 = signed(word(data, 0)), signed(word(data, 1))
            # pool delta: positive = pool received (swapper paid in)
            if a0 > 0:
                out.append(("v3", pair[0], a0, pair[1], -a1))
            else:
                out.append(("v3", pair[1], a1, pair[0], -a0))

        elif t == V2_SWAP:
            pair = v3_currencies(log["address"].lower())  # same token0/token1 ABI
            if not pair:
                continue
            a0in = int.from_bytes(word(data, 0), "big")
            a1in = int.from_bytes(word(data, 1), "big")
            a0out = int.from_bytes(word(data, 2), "big")
            a1out = int.from_bytes(word(data, 3), "big")
            if a0in > 0:
                out.append(("v2", pair[0], a0in, pair[1], a1out))
            else:
                out.append(("v2", pair[1], a1in, pair[0], a0out))
    return out


def split_route_and_fee_legs(legs):
    """Separate the actual trade path from hook-generated fee legs.

    The launchpad hooks here take their cut by immediately swapping a small
    slice of the swap output back to the quote currency, which shows up as
    extra `Swap` logs in the same receipt. Those are side effects of our
    swap, not hops we would ever have to execute ourselves — the hook does
    them automatically. A leg is a fee leg when it sells back a small
    fraction (<5%) of what an earlier leg just produced.
    """
    produced = {}  # token -> amount produced by the path so far
    path, fees = [], []
    for leg in legs:
        _, tin, ain, _, _ = leg
        prior = produced.get(tin)
        if prior and ain <= prior // 20:
            fees.append(leg)
            continue
        path.append(leg)
        produced[leg[3]] = produced.get(leg[3], 0) + leg[4]
    return path, fees


def classify(path):
    """Given the fee-stripped path, is it a single linear chain?"""
    if len(path) <= 1:
        return "single hop"
    ins = Counter(l[1] for l in path)
    if any(n > 1 for n in ins.values()):
        return f"{len(path)} hops: SPLIT (input token feeds multiple hops)"
    chained = sum(
        1
        for a, b in zip(path, path[1:])
        if a[3] == b[1] and (b[2] == 0 or abs(a[4] - b[2]) <= max(1, a[4] // 100))
    )
    if chained == len(path) - 1:
        return f"{len(path)} hops: linear chain"
    return f"{len(path)} hops: non-linear"


def main():
    txs = [l.strip() for l in sys.stdin if l.strip()]
    shapes = Counter()
    venue_mix = Counter()
    fee_bps_seen = []
    examples = defaultdict(list)
    for tx in txs:
        receipt = json.loads(cast("receipt", tx, "--json"))
        legs = legs_for(receipt)
        if not legs:
            continue
        path, fees = split_route_and_fee_legs(legs)
        shape = classify(path)
        shapes[shape] += 1
        venue_mix["+".join(sorted({l[0] for l in path}))] += 1
        if fees:
            # what fraction of the path output did the hook skim?
            for f in fees:
                produced = next((l[4] for l in path if l[3] == f[1]), 0)
                if produced:
                    fee_bps_seen.append(10_000 * f[2] / produced)
        if len(examples[shape]) < 1:
            examples[shape].append((tx, path, fees))

    print("=== route shapes (hook fee legs stripped) ===")
    for shape, n in shapes.most_common():
        print(f"{n:3d}  {shape}")

    print("\n=== venues used per path ===")
    for mix, n in venue_mix.most_common():
        print(f"{n:3d}  {mix}")

    if fee_bps_seen:
        print(
            f"\n=== hook skim: {len(fee_bps_seen)} fee legs, "
            f"{min(fee_bps_seen):.0f}-{max(fee_bps_seen):.0f} bps of hop output "
            f"(median {sorted(fee_bps_seen)[len(fee_bps_seen) // 2]:.0f} bps) ==="
        )

    print("\n=== one worked example per shape ===")
    for shape, exs in examples.items():
        tx, path, fees = exs[0]
        print(f"\n{shape}   {tx}")
        for venue, tin, ain, tout, aout in path:
            print(f"    PATH [{venue}] {ain:>26d} {tin[:10]}…  ->  {aout:>26d} {tout[:10]}…")
        for venue, tin, ain, tout, aout in fees:
            print(f"    hook [{venue}] {ain:>26d} {tin[:10]}…  ->  {aout:>26d} {tout[:10]}…")


if __name__ == "__main__":
    main()
