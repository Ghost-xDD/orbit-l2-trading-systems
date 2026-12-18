"""Receipt → state transitions. The receipt source is a stub; no sockets."""

from __future__ import annotations

from pathlib import Path
from typing import Any

from eth_utils import keccak

from state import EntryPlan, StateOwner

LEADER = "0x" + "aa" * 32
ENTRY = "0x" + "ee" * 32
TOKEN = "0x1234567890123456789012345678901234567890"
CURVE = "0xAAaAaAAAaAAaAaAaAaAAAAAAAAaaaAaaAAAaAAaA"
EOA = "0x1111111111111111111111111111111111111111"
RAW = b"\x02\xf8\x01"
TRANSFER = "0x" + keccak(text="Transfer(address,address,uint256)").hex()
AMOUNT = 214639401772705844651006


def _transfer_log(to_addr: str = EOA, token: str = TOKEN, amount: int = AMOUNT) -> dict[str, Any]:
    return {
        "address": token,
        "topics": [TRANSFER, "0x" + "00" * 32, "0x" + to_addr[2:].rjust(64, "0")],
        "data": hex(amount),
    }


def _receipt(**kwargs: Any) -> dict[str, Any]:
    values: dict[str, Any] = {
        "status": "0x1",
        "to": CURVE,
        "from": EOA,
        "blockNumber": "0x2ecb349",
        "logs": [_transfer_log()],
    }
    values.update(kwargs)
    return values


def _reconciler(owner: StateOwner, receipt: Any, **kwargs: Any):
    from reconcile import SendReconciler

    fills: list[Any] = []
    alerts: list[str] = []

    def get_receipt(tx_hash: str) -> dict[str, Any] | None:
        if isinstance(receipt, Exception):
            raise receipt
        return receipt

    rec = SendReconciler(
        state=owner,
        get_receipt=kwargs.pop("get_receipt", get_receipt),
        sleeper_eoa=EOA,
        on_fill=fills.append,
        alert=alerts.append,
        **kwargs,
    )
    return rec, fills, alerts


def _plan(**kwargs: Any) -> EntryPlan:
    values: dict[str, Any] = {
        "entry_tx_hash": ENTRY,
        "launch_ts": 1_700_000_000,
        "hold_deadline_unix": 1_700_000_005.0,
        "token": TOKEN,
        "curve": CURVE,
        "pair_token": "0x0000000000000000000000000000000000000000",
        "pool_fee": 0,
        "tick_spacing": 200,
        "recipient": EOA,
    }
    values.update(kwargs)
    return EntryPlan(**values)


def test_no_pending_and_no_position_is_idle(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    rec, fills, _ = _reconciler(owner, _receipt())
    assert rec.poll() is None
    assert fills == []


def test_receipt_not_mined_stays_pending(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.claim_attempt(LEADER, raw_tx=RAW, nonce=0, plan=_plan())
    rec, fills, _ = _reconciler(owner, None)
    assert rec.poll() == "entry_pending"
    assert owner.snapshot().pending_entry is not None
    assert fills == []


def test_transport_error_is_pending_not_reverted(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.claim_attempt(LEADER, raw_tx=RAW, nonce=0, plan=_plan())
    rec, _, _ = _reconciler(owner, RuntimeError("connection reset"))
    assert rec.poll() == "entry_pending"
    assert owner.snapshot().pending_entry is not None


def test_status_one_builds_a_fill_with_the_transfer_amount(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.claim_attempt(LEADER, raw_tx=RAW, nonce=0, plan=_plan())
    rec, fills, _ = _reconciler(owner, _receipt())

    assert rec.poll() == "entry_filled"

    assert len(fills) == 1
    fill = fills[0]
    assert fill.status == 1
    assert fill.tx_hash == ENTRY
    assert fill.leader_tx_hash == LEADER
    assert fill.token.lower() == TOKEN.lower()
    assert fill.curve.lower() == CURVE.lower()
    assert fill.token_amount == AMOUNT
    assert fill.entry_nonce == 0


def test_transfer_to_another_address_is_not_credited(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.claim_attempt(LEADER, raw_tx=RAW, nonce=0, plan=_plan())
    other = "0x1111111111111111111111111111111111111111"
    rec, fills, _ = _reconciler(owner, _receipt(logs=[_transfer_log(to_addr=other)]))

    assert rec.poll() == "entry_filled"
    assert fills[0].token_amount == 0


def test_status_zero_clears_pending_and_keeps_the_spent_nonce(tmp_path: Path):
    """A mined revert still consumes the nonce.

    Live 2026-08-29 a slippage revert at nonce 29 rolled `nonce.next` back to
    29 while the chain was at 30. The next LIVE send signed 29, got nonce too
    low, and killed the process.
    """
    owner = StateOwner(path=tmp_path / "state.json")
    owner.seed_nonce(0)
    reserved = owner.reserve()
    owner.claim_attempt(LEADER, raw_tx=RAW, nonce=reserved, plan=_plan())
    rec, fills, alerts = _reconciler(owner, _receipt(status="0x0"))

    assert rec.poll() == "entry_reverted"

    assert owner.snapshot().pending_entry is None
    assert owner.peek_next() == 1
    assert fills == []
    assert alerts
    assert owner.claim_attempt("0x" + "bb" * 32, raw_tx=RAW).send_permitted is True


def test_missing_entry_hash_is_derived_from_the_stored_raw(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.claim_attempt(LEADER, raw_tx=RAW, nonce=0, plan=_plan(entry_tx_hash=None))
    seen: list[str] = []

    def get_receipt(tx_hash: str) -> dict[str, Any]:
        seen.append(tx_hash)
        return _receipt()

    rec, fills, _ = _reconciler(owner, None, get_receipt=get_receipt)
    assert rec.poll() == "entry_filled"
    assert seen == ["0x" + keccak(RAW).hex()]
    assert fills[0].tx_hash == "0x" + keccak(RAW).hex()


def test_missing_plan_rebuilds_the_curve_from_receipt_to(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.claim_attempt(LEADER, raw_tx=RAW, nonce=0)
    rec, fills, _ = _reconciler(owner, _receipt())

    assert rec.poll() == "entry_filled"
    fill = fills[0]
    assert fill.curve.lower() == CURVE.lower()
    assert fill.token.lower() == TOKEN.lower()
    assert fill.token_amount == AMOUNT


def test_shadow_entry_without_raw_is_cleared_so_the_desk_unblocks(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.seed_nonce(4)
    reserved = owner.reserve()
    owner.claim_attempt(
        LEADER, raw_tx=None, nonce=reserved, plan=_plan(entry_tx_hash=None)
    )
    rec, fills, _ = _reconciler(owner, _receipt())

    assert rec.poll() == "entry_reverted"
    snap = owner.snapshot()
    assert snap.pending_entry is None
    # The tape reason must not read like a failed send: nothing was broadcast.
    assert snap.tape[-1].reason == "shadow_no_send"
    assert fills == []
    assert owner.peek_next() == 4


def test_no_receipt_source_is_a_noop(tmp_path: Path):
    from reconcile import SendReconciler

    owner = StateOwner(path=tmp_path / "state.json")
    owner.claim_attempt(LEADER, raw_tx=RAW, nonce=0, plan=_plan())
    rec = SendReconciler(state=owner, get_receipt=None, sleeper_eoa=EOA)
    assert rec.poll() is None
    assert owner.snapshot().pending_entry is not None


def _with_position(tmp_path: Path, exit_hash: str | None = ENTRY) -> StateOwner:
    owner = StateOwner(path=tmp_path / "state.json")
    owner.claim_attempt(LEADER, raw_tx=RAW, nonce=0, plan=_plan())
    owner.confirm_fill(
        leader_tx_hash=LEADER,
        token=TOKEN,
        curve=CURVE,
        hold_deadline_unix=1_700_000_005.0,
        entry_tx_hash=ENTRY,
        token_amount=AMOUNT,
    )
    if exit_hash is not None:
        owner.set_exit_tx_hash(exit_hash)
    return owner


def test_position_without_an_exit_hash_is_idle(tmp_path: Path):
    owner = _with_position(tmp_path, exit_hash=None)
    rec, _, _ = _reconciler(owner, _receipt())
    assert rec.poll() is None


def test_exit_receipt_pending_keeps_the_position(tmp_path: Path):
    owner = _with_position(tmp_path)
    rec, _, _ = _reconciler(owner, None)
    assert rec.poll() == "exit_pending"
    assert owner.snapshot().open_position is not None


def test_exit_receipt_confirms_and_closes_the_position(tmp_path: Path):
    owner = _with_position(tmp_path)
    closed: list[tuple[str | None, int]] = []
    rec, _, _ = _reconciler(
        owner,
        _receipt(),
        on_closed=lambda tx, block: (closed.append((tx, block)), owner.close_position(tx))[0],
    )

    assert rec.poll() == "exit_closed"

    assert closed == [(ENTRY, 0x2ECB349)]
    assert owner.snapshot().open_position is None
    assert owner.claim_attempt("0x" + "bb" * 32, raw_tx=RAW).send_permitted is True


def test_exit_revert_keeps_the_position_and_alerts(tmp_path: Path):
    owner = _with_position(tmp_path)
    reverted: list[str] = []
    rec, _, alerts = _reconciler(
        owner,
        _receipt(status="0x0"),
        on_exit_reverted=lambda tx: (
            reverted.append(tx),
            owner.set_exit_tx_hash(None),
        )[0],
    )

    assert rec.poll() == "exit_reverted"

    assert reverted == [ENTRY]
    assert owner.snapshot().open_position is not None
    assert owner.snapshot().open_position.exit.exit_tx_hash is None
    assert alerts
