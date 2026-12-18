"""Rank per-frame hot-path costs so the drain fix targets the real bottleneck."""

from __future__ import annotations

import statistics
import time
from pathlib import Path
from tempfile import TemporaryDirectory

from eth_account import Account
from eth_utils import to_checksum_address

from feed import _tx_fields
from state import StateOwner, TapeEntry


def timed(label: str, fn, n: int) -> float:
    fn()
    samples = []
    for _ in range(n):
        t0 = time.perf_counter()
        fn()
        samples.append((time.perf_counter() - t0) * 1000.0)
    med = statistics.median(samples)
    print(f"{label:<34} median {med:8.3f} ms   p95 {sorted(samples)[int(n*0.95)-1]:8.3f} ms")
    return med


def main() -> None:
    acct = Account.create()
    signed = acct.sign_transaction(
        {
            "type": 2,
            "chainId": 4663,
            "nonce": 7,
            "gas": 400_000,
            "maxFeePerGas": 10**9,
            "maxPriorityFeePerGas": 0,
            "to": to_checksum_address("0xe33e9e479df8802cb0866d5d05258bec4cf62948"),
            "value": 10**16,
            "data": b"\xf8\x5f\x8e\x41" + b"\x11" * 320,
        }
    )
    raw = bytes(signed.raw_transaction)

    print(f"raw tx {len(raw)} bytes\n--- per signed tx ---")
    rec = timed("Account.recover_transaction", lambda: Account.recover_transaction(raw), 400)
    fields = timed("_tx_fields (rlp decode only)", lambda: _tx_fields(raw), 400)
    scan = timed(
        "bytes.find(to) + selector scan",
        lambda: raw.find(bytes.fromhex("e33e9e479df8802cb0866d5d05258bec4cf62948")),
        400,
    )
    print(f"  -> recover is {rec/fields:.1f}x rlp decode, {rec/max(scan,1e-6):.0f}x byte scan")

    with TemporaryDirectory() as tmp:
        owner = StateOwner(path=Path(tmp) / "state.json")
        for i in range(200):
            owner._state.tape.append(TapeEntry(leader_tx_hash="0x" + f"{i:064x}", reason="x"))
        for i in range(40):
            owner._state.candidates[f"0x{i:040x}"] = {
                "addr": f"0x{i:040x}",
                "leader": "0x00fd13758751bc179794e47a97d7237e3c64b6a9",
                "arm_eth": 0.1,
                "across_ts": 1.0,
                "lifecycle": "armed",
                "armed": True,
                "funding_tx": "0x" + "11" * 32,
                "bridge_tx": "0x" + "22" * 32,
                "watching_since": 1.0,
            }
        for i in range(60):
            owner._state.raw_by_hash["0x" + f"{i:064x}"] = raw

        print("\n--- per state op (200-entry tape, 40 candidates, 60 raw) ---")
        persist = timed("set_watermark (atomic+2x fsync)", lambda: owner.set_watermark(1), 200)
        snap = timed("snapshot (deepcopy)", owner.snapshot, 200)

    print("\n--- modelled per second ---")
    for blocks, txs in ((4, 30), (4, 80), (10, 50)):
        decode_ms = blocks * txs * rec
        gate_ms = blocks * txs * scan
        persist_ms = blocks * persist
        # per-frame tick_hot: snapshot in tick_hot + _fire_due + _try_shadow path
        tick_ms = blocks * snap * 2
        total = decode_ms + persist_ms + tick_ms
        print(
            f"{blocks} blk/s x {txs} tx: recover {decode_ms:7.1f} ms  "
            f"persist {persist_ms:6.1f} ms  tick_hot {tick_ms:6.1f} ms  "
            f"=> {total/1000:5.2f} s of CPU per wall second "
            f"(gated decode would be {gate_ms:.1f} ms)"
        )


if __name__ == "__main__":
    main()
