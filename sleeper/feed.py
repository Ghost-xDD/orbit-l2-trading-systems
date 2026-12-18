"""Nitro sequencer feed decode: JSON envelope → FeedBatch (no websocket)."""

from __future__ import annotations

import base64
import json
from dataclasses import dataclass, replace
from typing import Any

import brotli
from eth_account import Account
from eth_account._utils.legacy_transactions import Transaction
from eth_account.typed_transactions import TypedTransaction
from eth_utils import keccak, to_canonical_address, to_checksum_address
from hexbytes import HexBytes

MAX_BATCH_DEPTH = 16
MAX_L2_MESSAGE_SIZE = 256 * 1024 * 1024


def require_fast_ecdsa() -> str:
    """Refuse to run on eth-keys' pure-Python backend.

    Sender recovery runs on every signed tx in every block. The native backend
    takes ~3.99ms per tx against coincurve's ~0.128ms, which exceeds the chain's
    own block rate and makes the relay kick us as a slow client.
    """
    from eth_keys.backends import get_backend_class

    name = get_backend_class().__name__
    if "CoinCurve" not in name:
        raise RuntimeError(
            f"eth-keys resolved {name}; coincurve is required to drain the feed"
        )
    return name


@dataclass(frozen=True)
class FeedTx:
    tx_hash: str
    #: Empty when a `DecodeGate` skipped sender recovery for this `to`.
    from_: str
    to: str | None
    input: bytes
    value: int


@dataclass(frozen=True)
class DecodeGate:
    """Which signed txs are worth an ECDSA recovery on the hot path.

    Sender recovery is ~2.6x an RLP field decode and ~765x a byte scan, so the
    raw payload is scanned for a relevant `to` before it is parsed at all, and
    the sender is recovered only where a `from_` is actually used.
    """

    interesting_tos: frozenset[bytes]
    recover_tos: frozenset[bytes] | None = None
    full_decode_selectors: tuple[bytes, ...] = ()

    def wants(self, raw: bytes) -> bool:
        return any(addr in raw for addr in self.interesting_tos)

    def needs_sender(self, to_canonical: bytes | None) -> bool:
        if self.recover_tos is None:
            return True
        return to_canonical is not None and to_canonical in self.recover_tos


@dataclass(frozen=True)
class FeedBatch:
    sequence: int
    block_number: int
    timestamp: int
    txs: tuple[FeedTx, ...]
    catchup: bool = False
    never_send: bool = False


@dataclass
class FeedCursor:
    """Last processed sequence. Reconnect overlap is catchup / never_send."""

    watermark: int | None = None

    def ingest(self, text: str, gate: DecodeGate | None = None) -> list[FeedBatch]:
        out: list[FeedBatch] = []
        for batch in parse_feed_frame(text, gate=gate):
            is_catchup = (
                self.watermark is not None and batch.sequence <= self.watermark
            )
            if is_catchup:
                out.append(replace(batch, catchup=True, never_send=True))
                continue
            out.append(batch)
            self.watermark = batch.sequence
        return out


def parse_feed_frame(text: str, gate: DecodeGate | None = None) -> list[FeedBatch]:
    env = json.loads(text)
    messages = env.get("messages") or []
    out: list[FeedBatch] = []
    seen: set[int] = set()
    for item in messages:
        parsed = _parse_item(item)
        if parsed is None:
            continue
        sequence, timestamp, l2_raw = parsed
        if sequence in seen:
            continue
        seen.add(sequence)
        txs = decode_l2_transactions(l2_raw, gate)
        out.append(
            FeedBatch(
                sequence=sequence,
                block_number=sequence,
                timestamp=timestamp,
                txs=tuple(txs),
            )
        )
    return out


def decode_l2_transactions(
    data: bytes, gate: DecodeGate | None = None
) -> list[FeedTx]:
    payloads: list[bytes] = []
    _collect_signed_payloads(data, 0, payloads)
    if gate is not None and gate.full_decode_selectors:
        # A curve buy batched behind `launchAndBuy` in the same message targets a
        # curve we have not predicted yet, so its `to` cannot be in the gate.
        # Seeing a launch anywhere in the message means decode all of it.
        if any(sel in raw for raw in payloads for sel in gate.full_decode_selectors):
            gate = None
    out: list[FeedTx] = []
    for raw in payloads:
        if gate is not None and not gate.wants(raw):
            continue
        tx = _decode_signed_tx(raw, gate)
        if tx is not None:
            out.append(tx)
    return out


def _parse_item(item: Any) -> tuple[int, int, bytes] | None:
    if not isinstance(item, dict):
        return None
    seq = item.get("sequenceNumber")
    if seq is None:
        return None
    wrap = item.get("message") or {}
    if not isinstance(wrap, dict):
        wrap = {}
    inner = wrap.get("message") or {}
    if not isinstance(inner, dict):
        inner = {}
    header = inner.get("header") or {}
    if not isinstance(header, dict):
        header = {}
    timestamp = header.get("timestamp")
    if timestamp is None:
        timestamp = 0
    l2_b64 = inner.get("l2Msg")
    if l2_b64 is None:
        l2_b64 = inner.get("l2msg")
    if l2_b64 is None or str(l2_b64).strip() == "":
        return None
    try:
        raw = base64.b64decode(str(l2_b64).strip(), validate=True)
    except Exception:
        return None
    return int(seq), int(timestamp), raw


def _collect_signed_payloads(data: bytes, depth: int, out: list[bytes]) -> None:
    """Walk the L2 message tree gathering raw signed-tx bytes only.

    Separating the walk from the parse lets the whole message be inspected
    before deciding which payloads are worth an RLP decode or a recovery.
    """
    if not data:
        return
    kind = data[0]
    payload = data[1:]
    if kind == 3:
        if depth >= MAX_BATCH_DEPTH:
            return
        pos = 0
        while pos < len(payload):
            if pos + 8 > len(payload):
                break
            length = int.from_bytes(payload[pos : pos + 8], "big")
            pos += 8
            too_long = length > MAX_L2_MESSAGE_SIZE or pos + length > len(payload)
            if length == 0 or too_long:
                break
            segment = payload[pos : pos + length]
            pos += length
            try:
                _collect_signed_payloads(segment, depth + 1, out)
            except Exception:
                continue
        return
    if kind == 4:
        if payload:
            out.append(payload)
        return
    if kind == 6:
        return
    if kind == 9:
        try:
            decompressed = brotli.decompress(payload)
        except Exception:
            return
        if len(decompressed) > MAX_L2_MESSAGE_SIZE:
            return
        _collect_signed_payloads(
            decompressed, depth + 1 if depth < 255 else 255, out
        )
        return


def _canonical(to_addr: str | None) -> bytes | None:
    if to_addr is None:
        return None
    try:
        return to_canonical_address(to_addr)
    except Exception:
        return None


def _decode_signed_tx(raw: bytes, gate: DecodeGate | None = None) -> FeedTx | None:
    if not raw:
        return None
    try:
        fields = _tx_fields(raw)
    except Exception:
        return None
    to_raw = fields.get("to")
    to_addr = _normalize_to(to_raw)
    from_ = ""
    if gate is None or gate.needs_sender(_canonical(to_addr)):
        try:
            from_ = to_checksum_address(Account.recover_transaction(raw))
        except Exception:
            return None
    data = fields.get("data", b"")
    if data is None:
        data = b""
    if isinstance(data, str):
        hex_data = data[2:] if data.startswith("0x") else data
        data = bytes.fromhex(hex_data) if hex_data else b""
    else:
        data = bytes(data)
    value = int(fields.get("value") or 0)
    tx_hash = "0x" + keccak(raw).hex()
    return FeedTx(
        tx_hash=tx_hash,
        from_=from_,
        to=to_addr,
        input=data,
        value=value,
    )


def _tx_fields(raw: bytes) -> dict[str, Any]:
    wrapped = HexBytes(raw)
    if raw[0] <= 0x7F:
        return TypedTransaction.from_bytes(wrapped).as_dict()
    txn = Transaction.from_bytes(wrapped)
    if hasattr(txn, "as_dict"):
        return dict(txn.as_dict())
    return dict(txn)


def _normalize_to(value: Any) -> str | None:
    if value is None or value == "" or value == b"":
        return None
    if isinstance(value, (bytes, bytearray, memoryview)) and len(value) == 0:
        return None
    try:
        return to_checksum_address(value)
    except Exception:
        return None
