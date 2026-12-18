"""Entry fill reconcile, ERC-20 approval, curve/V4 exit. Live send defaults off."""

from __future__ import annotations

import threading
from collections.abc import Callable
from dataclasses import dataclass, replace
from typing import Any

from eth_abi import encode
from eth_utils import keccak, to_checksum_address

from clock import Clock, FakeClock
from feed import FeedBatch, FeedTx
from pons import (
    FACTORY,
    MEME_HOOK,
    SELECTOR_SELL,
    ZERO_ADDRESS,
    CurveModel,
    LaunchSnapshot,
    PoolKey,
    predicted_pool_key,
)
from state import OpenPosition, StateOwner
from web import DumpCommand

SELECTOR_APPROVE = bytes.fromhex("095ea7b3")
SELECTOR_TRANSFER = bytes.fromhex("a9059cbb")
SELECTOR_CREATE_POOL = bytes.fromhex("2f53ef2f")
SELECTOR_EXECUTE = keccak(
    text="execute((bool,address,address,uint24,int24,address,address)[],uint256,uint256)"
)[:4]
MAX_UINT256 = 2**256 - 1
# Must match fire.MAX_FEE_WEI / fire.MAX_PRIORITY_WEI. The old 1-wei maxFeePerGas
# would have been rejected as underpriced, silently blocking every exit.
EXIT_MAX_FEE_WEI = 1_000_000_000
EXIT_MAX_PRIORITY_WEI = 0
GAS_APPROVE = 100_000
GAS_CURVE_SELL = 400_000
GAS_V4_SELL = 600_000
GAS_BY_KIND = {
    "approve": GAS_APPROVE,
    "curve_sell": GAS_CURVE_SELL,
    "v4_sell": GAS_V4_SELL,
}
ROBINHOOD_CHAIN_ID = 4663
V4_STATUS = frozenset({"readyToGraduate", "graduated"})


class LiveSendBlocked(Exception):
    """Live broadcast is fail-closed until an injected transport exists."""


@dataclass(frozen=True)
class FillReceipt:
    tx_hash: str
    status: int
    leader_tx_hash: str
    token: str
    curve: str
    pair_token: str = ZERO_ADDRESS
    token_amount: int = 0
    recipient: str = ZERO_ADDRESS
    entry_nonce: int = 0
    pool_fee: int = 0
    tick_spacing: int = 200


@dataclass
class UnsignedIntent:
    to: str
    value: int
    data: bytes
    nonce: int | None
    kind: str
    raw: bytes | None = None
    tx_hash: str | None = None


def _addr(value: str) -> str:
    return value.lower()


def encode_approve(spender: str, amount: int = MAX_UINT256) -> bytes:
    return SELECTOR_APPROVE + encode(["address", "uint256"], [spender, amount])


def encode_curve_sell(token_amount: int, min_quote_out: int, recipient: str) -> bytes:
    return SELECTOR_SELL + encode(
        ["uint256", "uint256", "address"], [token_amount, min_quote_out, recipient]
    )


def token_from_pool_key(pool_key: PoolKey) -> str:
    zero = _addr(ZERO_ADDRESS)
    if _addr(pool_key.currency0) == zero:
        return pool_key.currency1
    if _addr(pool_key.currency1) == zero:
        return pool_key.currency0
    raise ValueError("PoolKey must describe a native/token pool")


def sell_hop(pool_key: PoolKey) -> dict[str, Any]:
    return {
        "is_v4": True,
        "token_in": token_from_pool_key(pool_key),
        "token_out": ZERO_ADDRESS,
        "fee": pool_key.fee,
        "tick_spacing": pool_key.tick_spacing,
        "hooks": pool_key.hooks,
        "v3_pool": ZERO_ADDRESS,
    }


def encode_v4_sell(pool_key: PoolKey, amount_in: int, min_amount_out: int) -> bytes:
    hop = sell_hop(pool_key)
    encoded = encode(
        [
            "(bool,address,address,uint24,int24,address,address)[]",
            "uint256",
            "uint256",
        ],
        [
            [
                (
                    hop["is_v4"],
                    hop["token_in"],
                    hop["token_out"],
                    hop["fee"],
                    hop["tick_spacing"],
                    hop["hooks"],
                    hop["v3_pool"],
                )
            ],
            amount_in,
            min_amount_out,
        ],
    )
    return SELECTOR_EXECUTE + encoded


class ExitEngine:
    """Reconcile fill → approve → snapshotted exit. Never broadcasts by default."""

    def __init__(
        self,
        state: StateOwner,
        clock: Clock | FakeClock,
        *,
        sleeper_eoa: str,
        live: bool = False,
        private_key: str | bytes | None = None,
        swapper_v4: str | None = None,
        dump_log: list | None = None,
        token_balance: int | Callable[[], int] = 0,
        model: CurveModel | None = None,
        curve_status: str | Callable[[], str] = "curve",
        broadcast: Callable[[bytes], None] | None = None,
        alert: Callable[[str], None] | None = None,
    ) -> None:
        self.state = state
        self.clock = clock
        self.sleeper_eoa = to_checksum_address(sleeper_eoa)
        self.live = live
        self.private_key = private_key
        self.swapper_v4 = to_checksum_address(swapper_v4) if swapper_v4 else None
        self.dump_log = dump_log if dump_log is not None else []
        self.token_balance = token_balance
        self.model = model if model is not None else CurveModel.from_pins()
        self.curve_status = curve_status
        self._broadcast = broadcast
        self.alert = alert
        self.intents: list[UnsignedIntent] = []
        self.dry_sends: list[bytes] = []
        # on_fill runs on the reconciler thread while tick runs on the event
        # loop. Without this, tick can see a passed deadline with _exit_built
        # still False while on_fill is midway through pre-signing.
        self._lock = threading.RLock()
        self._exit_built = False
        self._copy_signal = False
        self._graduated_from_feed = False
        self._presigned: UnsignedIntent | None = None
        self._presigned_v4 = False
        self._reanchored: set[str] = set()
        self._restore_presign()
        self._force_stale_to_manual()

    def on_fill(self, receipt: FillReceipt) -> OpenPosition | None:
        if receipt.status != 1:
            return None
        with self._lock:
            snap = self.state.snapshot()
            pending = snap.pending_entry
            plan = pending.plan if pending is not None else None
            deadline = plan.hold_deadline_unix if plan is not None else None
            # Unknown deadline (no plan, or a plan with no hold) is already
            # expired: never mint a fresh 4s hold on a LIVE restart.
            if deadline is None:
                deadline = float(self.clock.wall())
                stale = True
            else:
                deadline = float(deadline)
                stale = float(self.clock.wall()) >= deadline
            self.state.confirm_fill(
                leader_tx_hash=receipt.leader_tx_hash,
                token=receipt.token,
                curve=receipt.curve,
                hold_deadline_unix=deadline,
                entry_tx_hash=receipt.tx_hash,
                recipient=receipt.recipient,
                pair_token=receipt.pair_token,
                token_amount=receipt.token_amount,
                pool_fee=receipt.pool_fee,
                tick_spacing=receipt.tick_spacing,
                # Boot safety (decision 5): tick only auto-builds for hold_secs
                # and copy_deployer_sell, so a reconciled stale position cannot
                # self-broadcast.
                mode="manual" if stale else None,
            )
            self._exit_built = False
            self._copy_signal = False
            self._presigned = None
            self._presigned_v4 = False
            if stale:
                return self.state.snapshot().open_position
            approve = self._queue_approve(receipt.token, receipt.curve)
            if approve.raw is not None:
                self.send_raw(approve.raw)
            self._presign_exit()
            return self.state.snapshot().open_position

    def tick(self) -> None:
        with self._lock:
            if self._dump_requested():
                self.honor_dump()
                return
            pos = self.state.snapshot().open_position
            if pos is None or self._exit_built:
                return
            mode = pos.exit.mode
            if mode == "hold_secs":
                deadline = pos.exit.hold_deadline_unix
                if deadline is not None and self.clock.wall() >= deadline:
                    self._fire_exit()
                return
            if mode == "copy_deployer_sell" and self._copy_signal:
                self._fire_exit()

    def honor_dump(self) -> None:
        with self._lock:
            self._fire_exit()
            self._consume_dump()

    def _dump_requested(self) -> bool:
        return any(isinstance(item, DumpCommand) for item in self.dump_log)

    def _consume_dump(self) -> None:
        """A dump applies to one position only.

        Left in the log it became a latch: every later fill was sold on the
        first tick after `on_fill`, so the hold deadline was never reached.
        Keep it only while the buy is still in flight, so a dump pressed
        between broadcast and fill still sells that fill.
        """
        if not self._exit_built:
            snap = self.state.snapshot()
            if snap.pending_entry is not None or snap.open_position is not None:
                return
        self.dump_log[:] = [
            item for item in self.dump_log if not isinstance(item, DumpCommand)
        ]

    def on_batch(self, batch: FeedBatch) -> None:
        with self._lock:
            snap = self.state.snapshot()
            pending = snap.pending_entry
            plan = pending.plan if pending is not None else None
            entry_hash = plan.entry_tx_hash if plan is not None else None
            if entry_hash and entry_hash not in self._reanchored:
                for tx in batch.txs:
                    if _addr(tx.tx_hash) != _addr(entry_hash):
                        continue
                    self._reanchored.add(entry_hash)
                    observed = float(batch.timestamp) + int(snap.knobs.exit.hold_secs)
                    if plan.hold_deadline_unix != observed:
                        self.state.set_hold_deadline(observed)
                    break
            pos = snap.open_position
            if pos is None:
                return
            token = _addr(pos.token)
            curve = _addr(pos.curve)
            recipient = _addr(pos.recipient or "")
            for tx in batch.txs:
                self._note_graduation(tx, token)
                if not recipient or _addr(tx.from_) != recipient:
                    continue
                if tx.to is None or len(tx.input) < 4:
                    continue
                dest = _addr(tx.to)
                selector = tx.input[:4]
                if dest == curve and selector == SELECTOR_SELL:
                    self._copy_signal = True
                elif dest == token and selector == SELECTOR_TRANSFER:
                    self._copy_signal = True

    def send_raw(self, raw: bytes, live: bool = False) -> None:
        use_live = bool(live or self.live)
        if not use_live:
            self.dry_sends.append(raw)
            return
        if self._broadcast is None or self.private_key is None:
            raise LiveSendBlocked("live send is fail-closed")
        self._broadcast(raw)

    def rebroadcast(self, tx_hash: str) -> bytes:
        raw = self.state.snapshot().raw_by_hash.get(tx_hash)
        if raw is None:
            raise KeyError(tx_hash)
        self.send_raw(raw)
        return raw

    def _status(self) -> str:
        if self._graduated_from_feed:
            return "graduated"
        value = self.curve_status() if callable(self.curve_status) else self.curve_status
        return str(value)

    def _use_v4(self) -> bool:
        return self._status() in V4_STATUS

    def _token_amount(self, pos: OpenPosition) -> int:
        """Size the sell from the fill, unless the chain says the tokens are gone.

        The fill snapshot is what we received. A live `balanceOf` of 0 means they
        already left (the sell mined, or they were dumped), so trusting the
        snapshot would skip the zero-balance valve and leave the desk blocked.
        A transport failure must not look like a zero — fall back to the snapshot.
        """
        stored = int(pos.token_amount or 0)
        try:
            raw = (
                self.token_balance()
                if callable(self.token_balance)
                else self.token_balance
            )
            live = int(raw or 0)
        except Exception:
            return stored
        if live <= 0:
            return 0
        return stored if stored else live

    def _min_quote_out(self, token_amount: int) -> int:
        quoted = self.model.quote_sell(token_amount)
        slip = int(self.state.snapshot().knobs.slippage_pct)
        return quoted.quote_out * (100 - slip) // 100

    def _queue_approve(
        self, token: str, spender: str, nonce: int | None = None
    ) -> UnsignedIntent:
        slot = self.state.reserve() if nonce is None else int(nonce)
        intent = UnsignedIntent(
            to=to_checksum_address(token),
            value=0,
            data=encode_approve(spender),
            nonce=slot,
            kind="approve",
        )
        return self._finish(intent)

    def _restore_presign(self) -> None:
        """Rebuild in-memory `_presigned` from the open position after a restart."""
        snap = self.state.snapshot()
        pos = snap.open_position
        if pos is None:
            return
        tx_hash = pos.exit.presigned_tx_hash
        nonce = pos.exit.presigned_nonce
        if not tx_hash or nonce is None:
            return
        raw = snap.raw_by_hash.get(tx_hash)
        if raw is None:
            return
        use_v4 = bool(pos.exit.presigned_v4)
        self._presigned = UnsignedIntent(
            to=(self.swapper_v4 or pos.curve) if use_v4 else pos.curve,
            value=0,
            data=b"",
            nonce=int(nonce),
            kind="v4_sell" if use_v4 else "curve_sell",
            raw=raw,
            tx_hash=tx_hash,
        )
        self._presigned_v4 = use_v4

    def _force_stale_to_manual(self) -> None:
        """A restored hold whose deadline is already past must not auto-sell."""
        pos = self.state.snapshot().open_position
        if pos is None or pos.exit.mode != "hold_secs":
            return
        deadline = pos.exit.hold_deadline_unix
        if deadline is None or float(self.clock.wall()) >= float(deadline):
            self.state.set_exit_mode("manual")

    def _presign_exit(self) -> None:
        """Sign the sell now so the deadline is a single socket write."""
        pos = self.state.snapshot().open_position
        if pos is None:
            return
        amount = self._token_amount(pos)
        if amount <= 0:
            return
        use_v4 = self._use_v4()
        self._presigned = self._sign_sell(pos, amount, use_v4)
        self._presigned_v4 = use_v4
        if self._presigned.tx_hash:
            self.state.set_presigned(
                tx_hash=self._presigned.tx_hash,
                nonce=self._presigned.nonce,
                v4=use_v4,
            )

    def _sign_sell(
        self,
        pos: OpenPosition,
        amount: int,
        use_v4: bool,
        nonce: int | None = None,
    ) -> UnsignedIntent:
        if use_v4 and self.swapper_v4 is None:
            # Never return silently here: this branch is reachable now that
            # on_batch is wired, and a quiet return means the position never
            # exits at all. A logged bad exit beats an invisible non-exit.
            self._alert(
                "sleeper v4 exit selected but SLEEPER_SWAPPER_V4 is unset; "
                "falling back to the curve sell"
            )
            self.state.record_skip(pos.leader_tx_hash, "exit_v4_fallback_curve")
            use_v4 = False
        if use_v4:
            approve = self._queue_approve(
                pos.token, self.swapper_v4 or ZERO_ADDRESS, nonce=nonce
            )
            if approve.raw is not None:
                self.send_raw(approve.raw)
            return self._queue_v4_sell(pos, amount, nonce=None)
        return self._queue_curve_sell(pos, amount, nonce=nonce)

    def _fire_exit(self) -> None:
        """Send the exit sell. One socket write when the pre-signed branch holds."""
        with self._lock:
            if self._exit_built:
                return
            pos = self.state.snapshot().open_position
            if pos is None:
                return
            amount = self._token_amount(pos)
            if amount <= 0:
                if pos.exit.exit_tx_hash:
                    # Hash is already recorded; the reconciler will close from
                    # the receipt. Closing here would tape exit_no_balance over
                    # a sale that mined.
                    self._exit_built = True
                    return
                # Decision 4: a zero balance means it never really filled.
                self._release_nonce(
                    self._presigned.nonce if self._presigned is not None else None
                )
                self._presigned = None
                self._exit_built = True
                self._alert(f"sleeper exit skipped: zero balance for {pos.token}")
                self.state.close_position(None, reason="exit_no_balance")
                return
            use_v4 = self._use_v4()
            intent = self._presigned
            if intent is None or intent.raw is None or self._presigned_v4 != use_v4:
                # Reuse the reserved slot rather than reserving a second one,
                # which would leave a permanent gap in the nonce sequence.
                intent = self._sign_sell(
                    pos,
                    amount,
                    use_v4,
                    nonce=intent.nonce if intent is not None else None,
                )
            if intent.tx_hash:
                # Before the send, never after. The node can accept the raw and
                # still fail the client, and `Reconciler.poll` only resolves an
                # exit it holds a hash for. Recording after a raise loses a sale
                # that already landed, and the position can never close.
                self.state.set_exit_tx_hash(intent.tx_hash)
            if intent.raw is not None:
                try:
                    self.send_raw(intent.raw)
                except Exception:
                    self._alert("sleeper exit send failed")
                    return
            self._exit_built = True
            self._presigned = None

    def _queue_curve_sell(
        self, pos: OpenPosition, amount: int, nonce: int | None = None
    ) -> UnsignedIntent:
        slot = self.state.reserve() if nonce is None else int(nonce)
        min_out = self._min_quote_out(amount)
        intent = UnsignedIntent(
            to=to_checksum_address(pos.curve),
            value=0,
            data=encode_curve_sell(amount, min_out, self.sleeper_eoa),
            nonce=slot,
            kind="curve_sell",
        )
        return self._finish(intent)

    def _queue_v4_sell(
        self, pos: OpenPosition, amount: int, nonce: int | None = None
    ) -> UnsignedIntent:
        slot = self.state.reserve() if nonce is None else int(nonce)
        snap = LaunchSnapshot(
            token=pos.token,
            curve=pos.curve,
            pair_token=pos.pair_token or ZERO_ADDRESS,
            pool_fee=pos.pool_fee,
            tick_spacing=pos.tick_spacing,
        )
        key = predicted_pool_key(snap, MEME_HOOK)
        intent = UnsignedIntent(
            to=self.swapper_v4 or ZERO_ADDRESS,
            value=0,
            data=encode_v4_sell(key, amount, 0),
            nonce=slot,
            kind="v4_sell",
        )
        return self._finish(intent)

    def _finish(self, intent: UnsignedIntent) -> UnsignedIntent:
        signed = self._maybe_sign(intent)
        self.intents.append(signed)
        return signed

    def _tx_dict(self, intent: UnsignedIntent) -> dict[str, Any]:
        return {
            "chainId": ROBINHOOD_CHAIN_ID,
            "nonce": intent.nonce or 0,
            "maxFeePerGas": EXIT_MAX_FEE_WEI,
            "maxPriorityFeePerGas": EXIT_MAX_PRIORITY_WEI,
            # Fixed rather than estimated: eth_estimateGas on a sell before the
            # approve confirms would revert.
            "gas": GAS_BY_KIND.get(intent.kind, GAS_CURVE_SELL),
            "to": intent.to,
            "value": intent.value,
            "data": intent.data,
            "type": 2,
        }

    def _maybe_sign(self, intent: UnsignedIntent) -> UnsignedIntent:
        if self.private_key is None:
            return intent
        from eth_account import Account

        signed = Account.from_key(self.private_key).sign_transaction(self._tx_dict(intent))
        raw = bytes(signed.raw_transaction)
        digest = signed.hash.hex()
        tx_hash = digest if digest.startswith("0x") else "0x" + digest
        self.state.store_raw(tx_hash, raw)
        return replace(intent, raw=raw, tx_hash=tx_hash)

    def reset_for_next(self) -> None:
        """Clear per-position scratch so the next trade starts clean.

        Without this, _exit_built stays True and the next position never exits.
        """
        with self._lock:
            self._exit_built = False
            self._presigned = None
            self._presigned_v4 = False
            self._copy_signal = False
            self._graduated_from_feed = False
            self.intents.clear()
            self._reanchored.clear()
            # A dump that never resolved must not carry into the next position.
            self.dump_log[:] = [
                item for item in self.dump_log if not isinstance(item, DumpCommand)
            ]

    def _release_nonce(self, nonce: int | None) -> None:
        """Give back a reserved nonce that will never be broadcast."""
        if nonce is None:
            return
        if self.state.peek_next() == int(nonce) + 1:
            self.state.rollback()

    def _alert(self, text: str) -> None:
        if self.alert is not None:
            self.alert(text)

    def _note_graduation(self, tx: FeedTx, token: str) -> None:
        if tx.to is None or len(tx.input) < 36:
            return
        if _addr(tx.to) != _addr(FACTORY):
            return
        if tx.input[:4] != SELECTOR_CREATE_POOL:
            return
        called = to_checksum_address(tx.input[16:36])
        if _addr(called) == token:
            self._graduated_from_feed = True
