"""Hot-path fire: feed → CREATE2 → T+1 quote. Send only when live=True."""

from __future__ import annotations

from collections.abc import Callable, Iterable
from dataclasses import dataclass
from typing import Any

from eth_abi import decode, encode
from eth_account import Account
from eth_utils import to_canonical_address, to_checksum_address

from clock import Clock, entries_allowed
from feed import DecodeGate, FeedBatch, FeedCursor, FeedTx
from pons import (
    BPS,
    LAUNCH_AND_BUY,
    SELECTOR_BUY,
    SELECTOR_LAUNCH_AND_BUY,
    SELECTOR_SELL,
    ZERO_ADDRESS,
    CurveModel,
    FeePolicySnapshot,
    LaunchSnapshot,
    NotEthPair,
    SnipeTerms,
    decode_launch_and_buy,
    min_tokens_out,
    predict_launch,
)
from state import (
    SKIPPED_GRADUATION,
    SKIPPED_HAIRCUT,
    SKIPPED_LATE,
    SKIPPED_NO_FUNDS,
    SKIPPED_PAUSED,
    SKIPPED_SNIPE_TAX,
    EntryPlan,
    NonceStuck,
    StateOwner,
)

FEED_SILENCE_S = 5.0
GAS_RESERVE_WEI = 10**15
DETECT_FEED = "feed"
DETECT_RPC = "rpc"
CHAIN_ID = 4663
ENTRY_GAS = 400_000
MAX_FEE_WEI = 1_000_000_000
MAX_PRIORITY_WEI = 0
_LAUNCH_CANON = to_canonical_address(LAUNCH_AND_BUY)


def _addr(value: str) -> str:
    return value.lower()


def encode_curve_buy(quote_in: int, min_out: int, recipient: str) -> bytes:
    return SELECTOR_BUY + encode(
        ["uint256", "uint256", "address"], [quote_in, min_out, recipient]
    )


def _decode_buy(data: bytes) -> tuple[int, int, str] | None:
    if len(data) < 4 or data[:4] != SELECTOR_BUY:
        return None
    try:
        quote_in, min_out, recipient = decode(["uint256", "uint256", "address"], data[4:])
    except Exception:
        return None
    return int(quote_in), int(min_out), to_checksum_address(recipient)


def _decode_sell(data: bytes) -> tuple[int, int, str] | None:
    if len(data) < 4 or data[:4] != SELECTOR_SELL:
        return None
    try:
        tokens_in, min_out, recipient = decode(["uint256", "uint256", "address"], data[4:])
    except Exception:
        return None
    return int(tokens_in), int(min_out), to_checksum_address(recipient)


def _parse_int(value: Any) -> int:
    if value is None:
        return 0
    if isinstance(value, int):
        return value
    text = str(value)
    if text.startswith(("0x", "0X")):
        return int(text, 16)
    return int(text)


def _tx_from_rpc(raw: Any) -> FeedTx | None:
    if not isinstance(raw, dict):
        return None
    from_ = raw.get("from")
    to = raw.get("to")
    if not from_ or not to:
        return None
    data = raw.get("input") or raw.get("data") or b""
    if isinstance(data, str):
        hex_data = data[2:] if data.startswith("0x") else data
        data = bytes.fromhex(hex_data) if hex_data else b""
    else:
        data = bytes(data)
    tx_hash = raw.get("hash") or "0x" + "00" * 32
    return FeedTx(
        tx_hash=str(tx_hash),
        from_=to_checksum_address(from_),
        to=to_checksum_address(to),
        input=data,
        value=_parse_int(raw.get("value")),
    )


@dataclass(frozen=True)
class ShadowIntent:
    to: str
    value: int
    data: bytes
    predicted_snipe_bps: int
    predicted_out: int
    min_tokens_out: int
    leader_tx_hash: str
    detect_source: str


@dataclass
class PendingLaunch:
    leader_tx_hash: str
    launch_ts: int
    target: float
    deadline: float
    token: str
    curve: str
    creator: str
    creator_fee_recipient: str
    exemptions: tuple[str, ...]
    model: CurveModel
    terms: SnipeTerms
    detect_source: str
    never_send: bool
    sequence: int
    block_number: int
    recipient: str
    pair_token: str = ZERO_ADDRESS
    pool_fee: int = 0
    tick_spacing: int = 200
    paused_skip_recorded: bool = False


@dataclass(frozen=True)
class SignedTx:
    raw: bytes
    tx_hash: str


def sign_curve_buy(
    *,
    private_key: str | bytes,
    nonce: int,
    to: str,
    value: int,
    data: bytes,
    chain_id: int = CHAIN_ID,
    gas: int = ENTRY_GAS,
) -> SignedTx:
    signed = Account.from_key(private_key).sign_transaction(
        {
            "type": 2,
            "chainId": chain_id,
            "nonce": nonce,
            "gas": gas,
            "maxFeePerGas": MAX_FEE_WEI,
            "maxPriorityFeePerGas": MAX_PRIORITY_WEI,
            "to": to,
            "value": value,
            "data": data,
        }
    )
    raw = getattr(signed, "raw_transaction", None) or getattr(signed, "rawTransaction")
    digest = signed.hash.hex()
    tx_hash = digest if digest.startswith("0x") else "0x" + digest
    return SignedTx(raw=bytes(raw), tx_hash=tx_hash)


class ShadowFire:
    """Hot-path scheduler. Quotes always; broadcasts only when live=True."""

    def __init__(
        self,
        state: StateOwner,
        clock: Clock,
        *,
        fee_policy: FeePolicySnapshot,
        snipe_terms: SnipeTerms,
        sleeper_eoa: str,
        armed: Iterable[str] = (),
        balance_wei: int | Callable[[], int] = 0,
        get_block: Callable[[Any], Any] | None = None,
        clock_offset_ms: float = 0.0,
        live: bool = False,
        private_key: str | bytes | None = None,
        broadcast: Callable[[bytes], None] | None = None,
    ) -> None:
        if not isinstance(fee_policy, FeePolicySnapshot):
            raise TypeError("fee_policy is required")
        self.state = state
        self.clock = clock
        self.fee_policy = fee_policy
        self.snipe_terms = snipe_terms
        self.sleeper_eoa = sleeper_eoa
        self.balance_wei = balance_wei
        self.get_block = get_block
        self.clock_offset_ms = clock_offset_ms
        self.live = live
        self.private_key = private_key
        self.broadcast = broadcast
        self.cursor = FeedCursor(watermark=state.snapshot().feed_watermark)
        self.intents: list[ShadowIntent] = []
        self._armed = {_addr(item) for item in armed}
        self._pending: list[PendingLaunch] = []
        self._feed_was_healthy = False
        self._last_feed_mono: float | None = None
        self._rpc_crawled = False
        self.last_sequence: int | None = None
        self.last_l2_ts: int | None = None
        self.feed_lag_ms: float | None = None
        self._canon_memo: dict[str, bytes] = {}

    @property
    def armed(self) -> frozenset[str]:
        return frozenset(self._armed)

    def set_armed(self, addresses: Iterable[str]) -> None:
        self._armed = {_addr(item) for item in addresses}

    @property
    def pending_launches(self) -> list[PendingLaunch]:
        return self._pending

    def decode_gate(self) -> DecodeGate:
        """Recover senders only for launches; fold curve buys without a `from_`."""
        tos = {_LAUNCH_CANON}
        for pending in self._pending:
            canon = self._canon(pending.curve)
            if canon is not None:
                tos.add(canon)
        return DecodeGate(
            interesting_tos=frozenset(tos),
            recover_tos=frozenset({_LAUNCH_CANON}),
            full_decode_selectors=(SELECTOR_LAUNCH_AND_BUY,),
        )

    def _canon(self, address: str) -> bytes | None:
        cached = self._canon_memo.get(address)
        if cached is None:
            try:
                cached = to_canonical_address(address)
            except Exception:
                return None
            self._canon_memo[address] = cached
        return cached

    def ingest(self, text: str) -> list[FeedBatch]:
        before = self.cursor.watermark
        batches = self.cursor.ingest(text, gate=self.decode_gate())
        advanced = self.cursor.watermark != before
        if advanced:
            self.state.set_watermark(self.cursor.watermark)
        decoded = any(batch.txs for batch in batches)
        if advanced or decoded:
            self._last_feed_mono = self.clock.monotonic()
            self._rpc_crawled = False
        for batch in batches:
            if not batch.catchup:
                self._feed_was_healthy = True
                self.last_sequence = batch.sequence
                self.last_l2_ts = int(batch.timestamp)
                self.feed_lag_ms = (self.clock.wall() - float(batch.timestamp)) * 1000.0
            self.on_batch(batch, detect_source=DETECT_FEED)
        return batches

    def on_batch(self, batch: FeedBatch, *, detect_source: str = DETECT_FEED) -> None:
        if detect_source == DETECT_FEED and not batch.catchup:
            self._feed_was_healthy = True
            self._last_feed_mono = self.clock.monotonic()
        if not batch.catchup:
            self.last_sequence = batch.sequence
            self.last_l2_ts = int(batch.timestamp)
            self.feed_lag_ms = (self.clock.wall() - float(batch.timestamp)) * 1000.0
        for tx in batch.txs:
            self._fold_curve(tx, batch)
            self._maybe_schedule(tx, batch, detect_source=detect_source)

    def tick(self) -> None:
        self._maybe_rpc_fallback()
        self._fire_due()

    def _is_armed(self, address: str) -> bool:
        return _addr(address) in self._armed

    def _balance(self) -> int:
        value = self.balance_wei() if callable(self.balance_wei) else self.balance_wei
        return int(value)

    def _buy_size_wei(self) -> int:
        return int(round(self.state.snapshot().knobs.buy_size_eth * 10**18))

    def _is_helper_launch(self, tx: FeedTx) -> bool:
        if tx.to is None or len(tx.input) < 4:
            return False
        if _addr(tx.to) != _addr(LAUNCH_AND_BUY):
            return False
        return tx.input[:4] == SELECTOR_LAUNCH_AND_BUY

    def _fold_curve(self, tx: FeedTx, batch: FeedBatch) -> None:
        if tx.to is None or len(tx.input) < 4:
            return
        for pending in self._pending:
            if _addr(tx.to) != _addr(pending.curve):
                continue
            elapsed = max(0, int(batch.timestamp) - pending.launch_ts)
            if tx.input[:4] == SELECTOR_BUY:
                decoded = _decode_buy(tx.input)
                if decoded is None:
                    continue
                quote_in, _min_out, recipient = decoded
                pending.model.apply_buy(
                    quote_in=quote_in,
                    recipient=recipient,
                    elapsed=elapsed,
                    terms=pending.terms,
                    creator=pending.creator,
                    creator_fee_recipient=pending.creator_fee_recipient,
                    exemptions=pending.exemptions,
                )
            elif tx.input[:4] == SELECTOR_SELL:
                decoded = _decode_sell(tx.input)
                if decoded is None:
                    continue
                tokens_in, _min_out, _recipient = decoded
                pending.model.apply_sell(tokens_in)

    def _maybe_schedule(
        self, tx: FeedTx, batch: FeedBatch, *, detect_source: str
    ) -> None:
        if not self._is_helper_launch(tx):
            return
        if not self._is_armed(tx.from_):
            return
        if any(item.leader_tx_hash == tx.tx_hash for item in self._pending):
            return
        if tx.tx_hash in self.state.snapshot().attempted:
            return
        predicted = predict_launch(tx.input, tx.from_, fee_policy=self.fee_policy)
        if predicted is None or isinstance(predicted, NotEthPair):
            return
        if not isinstance(predicted, LaunchSnapshot):
            return
        call = decode_launch_and_buy(tx.input)
        if call is None:
            return
        model = CurveModel.from_pins(creator_tax_bps=call.params.creator_tax_bps)
        model.apply_buy(
            quote_in=call.quote_in,
            recipient=call.recipient,
            elapsed=0,
            terms=self.snipe_terms,
            creator=tx.from_,
            creator_fee_recipient=call.params.creator_fee_recipient,
            exemptions=call.snipe_tax_exemptions,
        )
        knobs = self.state.snapshot().knobs
        start, deadline = self.clock.send_window(
            float(batch.timestamp),
            boundary_guard_ms=knobs.boundary_guard_ms,
            entry_deadline_ms=knobs.entry_deadline_ms,
        )
        never_send = bool(batch.never_send or batch.catchup)
        self._pending.append(
            PendingLaunch(
                leader_tx_hash=tx.tx_hash,
                launch_ts=int(batch.timestamp),
                target=start,
                deadline=deadline,
                token=predicted.token,
                curve=predicted.curve,
                creator=tx.from_,
                creator_fee_recipient=call.params.creator_fee_recipient,
                exemptions=call.snipe_tax_exemptions,
                model=model,
                terms=self.snipe_terms,
                detect_source=detect_source,
                never_send=never_send,
                sequence=batch.sequence,
                block_number=batch.block_number,
                recipient=call.recipient,
                pair_token=predicted.pair_token,
                pool_fee=predicted.pool_fee,
                tick_spacing=predicted.tick_spacing,
            )
        )
        if never_send:
            self.state.record_attempted(tx.tx_hash)

    def _fire_due(self) -> None:
        knobs = self.state.snapshot().knobs
        now = self.clock.wall()
        for pending in list(self._pending):
            status = self.clock.classify(
                now,
                float(pending.launch_ts),
                boundary_guard_ms=knobs.boundary_guard_ms,
                entry_deadline_ms=knobs.entry_deadline_ms,
            )
            if status == "wait":
                continue
            if status == "late":
                self.state.record_skip(pending.leader_tx_hash, SKIPPED_LATE)
                if pending.never_send:
                    self.state.record_attempted(pending.leader_tx_hash)
                self._pending.remove(pending)
                continue
            self._try_shadow(pending, knobs)

    def _try_shadow(self, pending: PendingLaunch, knobs: Any) -> None:
        if pending.never_send:
            self.state.record_attempted(pending.leader_tx_hash)
            self._pending.remove(pending)
            return
        snap = self.state.snapshot()
        if not entries_allowed(snap.effective_master, self.clock_offset_ms):
            if not pending.paused_skip_recorded:
                self.state.record_skip(pending.leader_tx_hash, SKIPPED_PAUSED)
                pending.paused_skip_recorded = True
            return
        if not self._is_armed(pending.creator):
            return
        buy_size = self._buy_size_wei()
        if self._balance() < buy_size + GAS_RESERVE_WEI:
            self.state.record_skip(pending.leader_tx_hash, SKIPPED_NO_FUNDS)
            self._pending.remove(pending)
            return
        quoted = pending.model.quote_buy(
            quote_in=buy_size,
            recipient=self.sleeper_eoa,
            elapsed=1,
            terms=pending.terms,
            creator=pending.creator,
            creator_fee_recipient=pending.creator_fee_recipient,
            exemptions=pending.exemptions,
        )
        snipe_bps = quoted.snipe * BPS // buy_size if buy_size else 0
        haircut_bps = (
            (quoted.fee + quoted.snipe + quoted.tax) * BPS // buy_size if buy_size else 0
        )
        if snipe_bps > knobs.max_snipe_tax_bps:
            self.state.record_skip(pending.leader_tx_hash, SKIPPED_SNIPE_TAX)
            self._pending.remove(pending)
            return
        if haircut_bps > knobs.max_total_haircut_bps:
            self.state.record_skip(pending.leader_tx_hash, SKIPPED_HAIRCUT)
            self._pending.remove(pending)
            return
        if quoted.refund > 0:
            self.state.record_skip(pending.leader_tx_hash, SKIPPED_GRADUATION)
            self._pending.remove(pending)
            return
        if buy_size <= 0 or quoted.tokens_out <= 0:
            self._pending.remove(pending)
            return
        floor = min_tokens_out(quoted.tokens_out, knobs.slippage_pct)
        data = encode_curve_buy(buy_size, floor, self.sleeper_eoa)
        raw_tx: bytes | None = None
        nonce: int | None = None
        entry_tx_hash: str | None = None
        if self.live:
            if self.private_key is None or self.broadcast is None:
                self._pending.remove(pending)
                return
            try:
                nonce = self.state.reserve()
            except NonceStuck:
                self._pending.remove(pending)
                return
            signed = sign_curve_buy(
                private_key=self.private_key,
                nonce=nonce,
                to=pending.curve,
                value=buy_size,
                data=data,
            )
            raw_tx = signed.raw
            entry_tx_hash = signed.tx_hash
        plan = EntryPlan(
            entry_tx_hash=entry_tx_hash,
            launch_ts=pending.launch_ts,
            hold_deadline_unix=float(pending.launch_ts) + 1.0 + int(knobs.exit.hold_secs),
            token=pending.token,
            curve=pending.curve,
            pair_token=pending.pair_token,
            pool_fee=pending.pool_fee,
            tick_spacing=pending.tick_spacing,
            recipient=pending.recipient,
        )
        claimed = self.state.claim_attempt(
            pending.leader_tx_hash, raw_tx=raw_tx, nonce=nonce, plan=plan
        )
        if not claimed.send_permitted:
            if nonce is not None:
                # The reserve above happens before the claim, so a denial that
                # kept the nonce left `next` ahead of the chain forever. The
                # following live send then signed a nonce the chain never
                # reaches and sat unmined behind the gap.
                self.state.rollback()
            self._pending.remove(pending)
            return
        self.intents.append(
            ShadowIntent(
                to=pending.curve,
                value=buy_size,
                data=data,
                predicted_snipe_bps=snipe_bps,
                predicted_out=quoted.tokens_out,
                min_tokens_out=floor,
                leader_tx_hash=pending.leader_tx_hash,
                detect_source=pending.detect_source,
            )
        )
        if self.live and raw_tx is not None and self.broadcast is not None:
            try:
                self.broadcast(raw_tx)
            except Exception:
                # The node can reject a send we already persisted. Re-raising
                # kills the event loop; systemd then restarts onto a ghost
                # pending_entry. Leave the pending for the reconciler.
                pass
        self._pending.remove(pending)

    def _maybe_rpc_fallback(self) -> None:
        fetcher = self.get_block
        if fetcher is None or self._rpc_crawled or not self._feed_was_healthy:
            return
        if self._last_feed_mono is None:
            return
        if self.clock.monotonic() - self._last_feed_mono < FEED_SILENCE_S:
            return
        latest = fetcher("latest")
        if not latest:
            return
        number = _parse_int(latest.get("number"))
        block = fetcher(number - 2)
        self._rpc_crawled = True
        if not block:
            return
        parsed: list[FeedTx] = []
        for raw in block.get("transactions") or []:
            tx = _tx_from_rpc(raw)
            if tx is None or not self._is_helper_launch(tx):
                continue
            parsed.append(tx)
        if not parsed:
            return
        ts = _parse_int(block.get("timestamp"))
        seq = _parse_int(block.get("number")) or (number - 2)
        self.on_batch(
            FeedBatch(
                sequence=seq,
                block_number=seq,
                timestamp=ts,
                txs=tuple(parsed),
            ),
            detect_source=DETECT_RPC,
        )
