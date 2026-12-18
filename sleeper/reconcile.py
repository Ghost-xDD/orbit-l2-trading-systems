"""Watch our own broadcast transactions and turn receipts into state moves.

Runs on a background thread. `poll()` performs blocking JSON-RPC, so it must
never be called from `tick_hot` — `tests/test_hot_path_no_rpc.py` guards that.
"""

from __future__ import annotations

from collections.abc import Callable
from typing import Any

from eth_utils import keccak, to_checksum_address

from exit import FillReceipt
from state import EntryPlan, OpenPosition, PendingEntry, SleeperState, StateOwner

TRANSFER_TOPIC = "0x" + keccak(text="Transfer(address,address,uint256)").hex()
ZERO_ADDRESS = "0x0000000000000000000000000000000000000000"


def _int(value: Any) -> int:
    if value is None:
        return 0
    if isinstance(value, int):
        return value
    text = str(value)
    if not text:
        return 0
    return int(text, 16) if text.startswith(("0x", "0X")) else int(text)


def _same_hex(left: str | None, right: str | None) -> bool:
    if not left or not right:
        return False
    return left.lower() == right.lower()


def _is_addr(topic: str, addr: str) -> bool:
    try:
        return _int(topic) == _int(addr)
    except ValueError:
        return False


class SendReconciler:
    """Receipts in, state transitions out. Knows nothing about exit encoding."""

    def __init__(
        self,
        *,
        state: StateOwner,
        get_receipt: Callable[[str], dict[str, Any] | None] | None,
        sleeper_eoa: str,
        on_fill: Callable[[FillReceipt], Any] | None = None,
        on_closed: Callable[[str | None, int], None] | None = None,
        on_exit_reverted: Callable[[str], None] | None = None,
        alert: Callable[[str], None] | None = None,
    ) -> None:
        self.state = state
        self.get_receipt = get_receipt
        self.sleeper_eoa = to_checksum_address(sleeper_eoa)
        self.on_fill = on_fill
        self.on_closed = on_closed
        self.on_exit_reverted = on_exit_reverted
        self.alert = alert

    def poll(self) -> str | None:
        """One reconcile pass. Returns a short outcome tag for tests and logs."""
        if self.get_receipt is None:
            return None
        snap = self.state.snapshot()
        if snap.pending_entry is not None:
            return self._resolve_entry(snap)
        pos = snap.open_position
        if pos is not None and pos.exit.exit_tx_hash:
            return self._resolve_exit(pos)
        return None

    def _resolve_entry(self, snap: SleeperState) -> str:
        pending = snap.pending_entry
        assert pending is not None
        plan = pending.plan
        tx_hash = (plan.entry_tx_hash if plan is not None else None) or self._derive(
            pending.raw_tx
        )
        if not tx_hash:
            # A SHADOW entry, or a live one with no raw stored. Nothing to
            # reconcile and nothing was sent, so release the block.
            self.state.clear_pending_entry("shadow_no_send")
            return "entry_reverted"
        try:
            receipt = self.get_receipt(tx_hash)  # type: ignore[misc]
        except Exception:
            return "entry_pending"
        if receipt is None:
            return "entry_pending"
        if _int(receipt.get("status")) != 1:
            self.state.clear_pending_entry("entry_reverted")
            self._notify(f"sleeper entry reverted: {tx_hash}")
            return "entry_reverted"
        fill = self._fill_from(pending, plan, receipt, tx_hash)
        if fill is None:
            self._notify(
                f"sleeper entry {tx_hash} filled but no curve could be recovered; "
                "clear it by hand"
            )
            return "entry_pending"
        if self.on_fill is not None:
            self.on_fill(fill)
        return "entry_filled"

    def _resolve_exit(self, pos: OpenPosition) -> str:
        tx_hash = pos.exit.exit_tx_hash or ""
        try:
            receipt = self.get_receipt(tx_hash)  # type: ignore[misc]
        except Exception:
            return "exit_pending"
        if receipt is None:
            return "exit_pending"
        if _int(receipt.get("status")) != 1:
            self._notify(f"sleeper exit REVERTED: {tx_hash}; position still open")
            if self.on_exit_reverted is not None:
                self.on_exit_reverted(tx_hash)
            return "exit_reverted"
        if self.on_closed is not None:
            self.on_closed(tx_hash, _int(receipt.get("blockNumber")))
        return "exit_closed"

    def _fill_from(
        self,
        pending: PendingEntry,
        plan: EntryPlan | None,
        receipt: dict[str, Any],
        tx_hash: str,
    ) -> FillReceipt | None:
        logged_token, amount = self._credited(receipt)
        # The buy was sent straight to the curve, so `to` recovers it for an
        # entry written before EntryPlan existed.
        curve = (plan.curve if plan is not None else None) or receipt.get("to")
        token = (plan.token if plan is not None else None) or logged_token
        if not curve or not token:
            return None
        return FillReceipt(
            tx_hash=tx_hash,
            status=1,
            leader_tx_hash=pending.leader_tx_hash,
            token=to_checksum_address(token),
            curve=to_checksum_address(curve),
            pair_token=(plan.pair_token if plan is not None else None) or ZERO_ADDRESS,
            token_amount=amount,
            recipient=(plan.recipient if plan is not None else None) or self.sleeper_eoa,
            entry_nonce=int(pending.nonce or 0),
            pool_fee=int(plan.pool_fee) if plan is not None else 0,
            tick_spacing=int(plan.tick_spacing) if plan is not None else 200,
        )

    def _credited(self, receipt: dict[str, Any]) -> tuple[str | None, int]:
        token: str | None = None
        total = 0
        for log in receipt.get("logs") or []:
            topics = [str(item) for item in (log.get("topics") or [])]
            if len(topics) < 3 or not _same_hex(topics[0], TRANSFER_TOPIC):
                continue
            if not _is_addr(topics[2], self.sleeper_eoa):
                continue
            total += _int(log.get("data"))
            if token is None:
                token = log.get("address")
        return token, total

    @staticmethod
    def _derive(raw: bytes | None) -> str | None:
        if not raw:
            return None
        return "0x" + keccak(raw).hex()

    def _notify(self, text: str) -> None:
        if self.alert is not None:
            self.alert(text)
