"""Nitro JSON envelope → FeedBatch: sequence is L2 block, watermark catchup."""

from __future__ import annotations

import base64
import json
from pathlib import Path

import brotli
import eth_keys.backends
import pytest
from eth_utils import to_canonical_address, to_checksum_address

from feed import (
    DecodeGate,
    FeedCursor,
    decode_l2_transactions,
    parse_feed_frame,
    require_fast_ecdsa,
)

FIXTURES = Path(__file__).parent / "fixtures" / "feed"
EXPECTED_FROM = to_checksum_address("0x668698b46a4bcd1c7396646c7bd628a6ed864f8d")
ZERO_HASH = "0x" + "00" * 32
ZERO_ADDR = "0x" + "00" * 20


def _read(name: str) -> str:
    return (FIXTURES / name).read_text()


def _bin(name: str) -> bytes:
    return (FIXTURES / name).read_bytes()


def test_ecdsa_backend_is_coincurve_not_pure_python():
    assert "CoinCurve" in require_fast_ecdsa()


def test_ecdsa_guard_rejects_pure_python_backend(monkeypatch):
    class NativeECCBackend:
        pass

    monkeypatch.setattr(
        eth_keys.backends, "get_backend_class", lambda: NativeECCBackend, raising=True
    )
    with pytest.raises(RuntimeError, match="coincurve is required"):
        require_fast_ecdsa()


def _gate(interesting, recover=None, selectors=()):
    return DecodeGate(
        interesting_tos=frozenset(to_canonical_address(a) for a in interesting),
        recover_tos=(
            None
            if recover is None
            else frozenset(to_canonical_address(a) for a in recover)
        ),
        full_decode_selectors=selectors,
    )


UNRELATED_ADDR = "0x9f8f72aa9304c8b593d555f12ef6589cc3a579a2"


def test_gate_skips_signed_txs_with_an_unrelated_to():
    raw = _bin("l2_batch.bin")
    unfiltered = decode_l2_transactions(raw)
    assert len(unfiltered) >= 10
    gated = decode_l2_transactions(raw, _gate([UNRELATED_ADDR]))
    assert gated == [], "no tx in the fixture targets an unrelated address"


def test_gate_byte_scan_fails_open_on_a_padding_collision():
    """The scan is a pre-filter, not the decision.

    Calldata is full of zero padding, so scanning for a low-entropy address
    matches almost any payload. That only costs a decode: `to` is still checked
    properly downstream, so a false positive can never fire on the wrong curve.
    """
    raw = _bin("l2_batch.bin")
    gated = decode_l2_transactions(raw, _gate([ZERO_ADDR]))
    assert gated, "a padding collision passes the scan"
    assert all(tx.to != ZERO_ADDR for tx in gated), "none actually target it"


def test_gate_keeps_the_matching_to_and_recovers_its_sender():
    raw = _bin("l2_batch.bin")
    target = decode_l2_transactions(raw)[0]
    gated = decode_l2_transactions(raw, _gate([target.to], recover=[target.to]))
    assert [tx.tx_hash for tx in gated] == [
        tx.tx_hash for tx in decode_l2_transactions(raw) if tx.to == target.to
    ]
    assert gated[0].from_ == target.from_


def test_gate_folds_without_recovering_when_to_is_not_in_recover_set():
    raw = _bin("l2_batch.bin")
    target = decode_l2_transactions(raw)[0]
    gated = decode_l2_transactions(raw, _gate([target.to], recover=[ZERO_ADDR]))
    assert gated, "the tx must still be decoded"
    assert gated[0].to == target.to
    assert gated[0].input == target.input
    assert gated[0].from_ == "", "curve folds do not need a sender"


def test_launch_selector_anywhere_in_the_message_forces_a_full_decode():
    """A curve buy batched behind launchAndBuy targets an unpredicted curve."""
    raw = _bin("l2_batch.bin")
    full = decode_l2_transactions(raw)
    selector = full[0].input[:4]
    assert selector
    gated = decode_l2_transactions(
        raw, _gate([ZERO_ADDR], recover=[ZERO_ADDR], selectors=(selector,))
    )
    assert len(gated) == len(full)
    assert [tx.from_ for tx in gated] == [tx.from_ for tx in full]


def test_default_path_still_recovers_every_sender():
    raw = _bin("l2_batch.bin")
    txs = decode_l2_transactions(raw)
    assert txs
    for tx in txs:
        assert tx.from_ and tx.from_ != ZERO_ADDR


def test_empty_messages_yield_no_batches():
    assert parse_feed_frame('{"version":1,"messages":[]}') == []


def test_docs_envelope_keeps_sequence_and_l2_timestamp_not_l1_block():
    batches = parse_feed_frame(_read("envelope_docs.json"))
    assert len(batches) == 1
    batch = batches[0]
    assert batch.sequence == 25_757_171
    assert batch.timestamp == 1_671_691_403
    assert batch.block_number == 25_757_171
    assert batch.block_number != 16_238_523
    assert batch.block_number == batch.sequence


def test_signed_tx_fixture_recovers_desk_golden_sender():
    raw = _bin("signed_tx.bin")
    txs = decode_l2_transactions(b"\x04" + raw)
    assert len(txs) == 1
    tx = txs[0]
    assert tx.from_ == EXPECTED_FROM
    assert tx.tx_hash != ZERO_HASH
    assert tx.tx_hash.startswith("0x") and len(tx.tx_hash) == 66
    assert tx.input
    assert tx.value == 5_000_000_000_000_000
    assert tx.to is not None
    assert tx.to != ZERO_ADDR


def test_envelope_signed_tx_wraps_kind4_and_uses_sequence_as_l2_block():
    batches = parse_feed_frame(_read("envelope_signed_tx.json"))
    assert len(batches) == 1
    batch = batches[0]
    assert batch.sequence == 48_462_964
    assert batch.timestamp == 1_787_936_689
    assert batch.block_number == 48_462_964
    assert batch.block_number != 123_456
    assert len(batch.txs) == 1
    assert batch.txs[0].from_ == EXPECTED_FROM
    assert not batch.catchup
    assert not batch.never_send


def test_l2_batch_extracts_signed_txs_in_order_with_a_value():
    raw = _bin("l2_batch.bin")
    assert raw[0] == 3
    txs = decode_l2_transactions(raw)
    assert len(txs) >= 10
    assert any(tx.value > 0 for tx in txs)
    hashes = [tx.tx_hash for tx in txs]
    assert hashes[0] == decode_l2_transactions(b"\x04" + _bin("signed_tx.bin"))[0].tx_hash
    for tx in txs:
        assert tx.tx_hash != ZERO_HASH
        assert tx.from_ != ZERO_ADDR
        assert int(tx.from_, 16) != 0


def test_duplicate_sequence_in_one_frame_does_not_emit_txs_twice():
    batches = parse_feed_frame(_read("envelope_duplicate_seq.json"))
    txs = [tx for batch in batches for tx in batch.txs]
    hashes = [tx.tx_hash for tx in txs]
    assert len(hashes) == 1
    assert hashes[0] == decode_l2_transactions(b"\x04" + _bin("signed_tx.bin"))[0].tx_hash


def test_cursor_marks_overlapping_reconnect_as_catchup_never_send():
    cursor = FeedCursor()
    live = cursor.ingest(_read("envelope_signed_tx.json"))
    assert len(live) == 1
    assert not live[0].catchup
    assert not live[0].never_send
    assert live[0].txs[0].from_ == EXPECTED_FROM
    assert cursor.watermark == 48_462_964

    again = cursor.ingest(_read("envelope_signed_tx.json"))
    assert len(again) == 1
    assert again[0].sequence == 48_462_964
    assert again[0].catchup is True
    assert again[0].never_send is True
    assert len(again[0].txs) == 1
    assert again[0].txs[0].from_ == EXPECTED_FROM
    assert cursor.watermark == 48_462_964


def test_cursor_historical_sequence_below_watermark_is_catchup():
    cursor = FeedCursor(watermark=48_462_964)
    older = json.loads(_read("envelope_docs.json"))
    older["messages"][0]["sequenceNumber"] = 48_462_963
    batches = cursor.ingest(json.dumps(older))
    assert len(batches) == 1
    assert batches[0].sequence == 48_462_963
    assert batches[0].catchup is True
    assert batches[0].never_send is True
    assert cursor.watermark == 48_462_964


def test_cursor_advances_watermark_for_newer_live_sequence():
    cursor = FeedCursor(watermark=48_462_964)
    newer = json.loads(_read("envelope_signed_tx.json"))
    newer["messages"][0]["sequenceNumber"] = 48_462_965
    batches = cursor.ingest(json.dumps(newer))
    assert len(batches) == 1
    assert batches[0].catchup is False
    assert batches[0].never_send is False
    assert cursor.watermark == 48_462_965


def test_kind_6_and_unknown_kinds_are_skipped():
    assert decode_l2_transactions(b"\x06\x01\x02\x03") == []
    assert decode_l2_transactions(b"\x01\xff") == []
    assert decode_l2_transactions(b"") == []


def test_kind_9_brotli_recurses_to_signed_tx():
    inner = b"\x04" + _bin("signed_tx.bin")
    txs = decode_l2_transactions(b"\x09" + brotli.compress(inner))
    assert len(txs) == 1
    assert txs[0].from_ == EXPECTED_FROM


def test_missing_l2msg_does_not_advance_watermark_later_copy_is_live():
    cursor = FeedCursor()
    good = _read("envelope_signed_tx.json")
    env = json.loads(good)
    del env["messages"][0]["message"]["message"]["l2Msg"]
    assert cursor.ingest(json.dumps(env)) == []
    assert cursor.watermark is None
    live = cursor.ingest(good)
    assert len(live) == 1
    assert live[0].catchup is False
    assert live[0].never_send is False
    assert live[0].sequence == 48_462_964
    assert cursor.watermark == 48_462_964


def test_undecodable_l2msg_does_not_advance_watermark():
    cursor = FeedCursor()
    env = json.loads(_read("envelope_signed_tx.json"))
    env["messages"][0]["message"]["message"]["l2Msg"] = "!!!not-valid-base64!!!"
    assert cursor.ingest(json.dumps(env)) == []
    assert cursor.watermark is None


def test_decoded_empty_tx_list_may_advance_watermark():
    cursor = FeedCursor()
    env = json.loads(_read("envelope_signed_tx.json"))
    env["messages"][0]["message"]["message"]["l2Msg"] = base64.b64encode(b"\x06").decode()
    batches = cursor.ingest(json.dumps(env))
    assert len(batches) == 1
    assert batches[0].txs == ()
    assert batches[0].catchup is False
    assert cursor.watermark == 48_462_964


def test_nested_kind_3_length_prefixes_keep_order():
    first = b"\x04" + _bin("signed_tx.bin")
    skip = b"\x06"
    nested = (
        b"\x03"
        + len(first).to_bytes(8, "big")
        + first
        + len(skip).to_bytes(8, "big")
        + skip
        + len(first).to_bytes(8, "big")
        + first
    )
    txs = decode_l2_transactions(nested)
    assert [tx.from_ for tx in txs] == [EXPECTED_FROM, EXPECTED_FROM]
    assert txs[0].tx_hash == txs[1].tx_hash
