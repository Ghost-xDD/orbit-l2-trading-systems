"""Runtime wiring: reconciler construction, exit wake-up, feed → exiter."""

from __future__ import annotations

import asyncio
from pathlib import Path

import pytest

from clock import Clock, FakeClock
from feed import FeedBatch, FeedTx
from state import EntryPlan, StateOwner
from web import Settings

TOKEN = "0x1234567890123456789012345678901234567890"
CURVE = "0xAAaAaAAAaAAaAaAaAaAAAAAAAAaaaAaaAAAaAAaA"
LEADER = "0x" + "aa" * 32
ENTRY = "0x" + "ee" * 32
NOW = 1_700_000_000.0


def _runtime(tmp_path: Path, **kwargs):
    from app import SleeperRuntime

    owner = StateOwner(path=tmp_path / "state.json")
    fake = FakeClock(wall=NOW, monotonic=0.0)
    runtime = SleeperRuntime(
        state=owner,
        settings=Settings(state_path=str(tmp_path / "state.json")),
        clock=Clock(wall=fake.wall, monotonic=fake.monotonic),
        **kwargs,
    )
    return runtime, owner, fake


def test_runtime_builds_a_reconciler(tmp_path: Path):
    runtime, _owner, _fake = _runtime(tmp_path)
    assert runtime.reconciler is not None
    assert runtime.reconciler.poll() is None


def test_next_wake_targets_the_exit_deadline(tmp_path: Path):
    from app import HOT_TICK_S

    runtime, owner, _fake = _runtime(tmp_path)
    owner.confirm_fill(
        leader_tx_hash=LEADER,
        token=TOKEN,
        curve=CURVE,
        hold_deadline_unix=NOW + 0.01,
        entry_tx_hash=ENTRY,
    )
    runtime.tick_hot()
    assert runtime.next_wake_s() < HOT_TICK_S


def test_next_wake_targets_a_pending_entry_deadline(tmp_path: Path):
    from app import HOT_TICK_S

    runtime, owner, _fake = _runtime(tmp_path)
    owner.claim_attempt(
        LEADER,
        raw_tx=b"\x01",
        nonce=0,
        plan=EntryPlan(entry_tx_hash=ENTRY, hold_deadline_unix=NOW + 0.01),
    )
    runtime.tick_hot()
    assert runtime.next_wake_s() < HOT_TICK_S


def test_feed_batches_reach_the_exiter(tmp_path: Path):
    runtime, owner, _fake = _runtime(tmp_path)
    owner.claim_attempt(
        LEADER,
        raw_tx=b"\x01",
        nonce=0,
        plan=EntryPlan(entry_tx_hash=ENTRY, hold_deadline_unix=NOW + 4.0, curve=CURVE),
    )
    batch = FeedBatch(
        sequence=1,
        block_number=1,
        timestamp=int(NOW) + 2,
        txs=(FeedTx(tx_hash=ENTRY, from_=TOKEN, to=CURVE, input=b"\x00" * 4, value=0),),
    )

    runtime.exiter.on_batch(batch)

    plan = owner.snapshot().pending_entry.plan
    assert plan.hold_deadline_unix == float(int(NOW) + 2) + 4


def test_position_close_resets_the_exit_engine(tmp_path: Path):
    runtime, owner, _fake = _runtime(tmp_path)
    owner.confirm_fill(
        leader_tx_hash=LEADER,
        token=TOKEN,
        curve=CURVE,
        hold_deadline_unix=NOW,
        entry_tx_hash=ENTRY,
    )
    runtime.exiter._exit_built = True

    runtime.on_exit_closed(ENTRY, 42)

    assert owner.snapshot().open_position is None
    assert runtime.exiter._exit_built is False


@pytest.mark.asyncio
async def test_reconcile_poll_error_alerts_and_continues(tmp_path: Path):
    runtime, _owner, _fake = _runtime(tmp_path)
    n = {"i": 0}

    def poll() -> str | None:
        n["i"] += 1
        if n["i"] == 1:
            raise RuntimeError("rpc exploded at https://secret.example")
        runtime.stop()
        return None

    runtime.reconciler.poll = poll
    runtime._stop = asyncio.Event()
    await runtime._reconcile_task()

    assert n["i"] >= 2
    assert runtime.telegram_queue
    msg = runtime.telegram_queue[-1]
    assert "https://" not in msg
    assert "secret" not in msg


def test_tick_hot_snapshots_after_ticks_so_next_wake_sees_current_deadline(
    tmp_path: Path,
):
    from app import HOT_TICK_S

    runtime, owner, _fake = _runtime(tmp_path)
    owner.confirm_fill(
        leader_tx_hash=LEADER,
        token=TOKEN,
        curve=CURVE,
        hold_deadline_unix=NOW + 10.0,
        entry_tx_hash=ENTRY,
    )
    original = runtime.fire.tick

    def tick_and_reanchor() -> None:
        original()
        owner.set_hold_deadline(NOW + 0.01)

    runtime.fire.tick = tick_and_reanchor
    runtime.tick_hot()
    assert runtime.next_wake_s() < HOT_TICK_S


@pytest.mark.asyncio
async def test_consume_feed_wakes_after_exiter_on_batch(tmp_path: Path):
    runtime, owner, _fake = _runtime(tmp_path)
    owner.claim_attempt(
        LEADER,
        raw_tx=b"\x01",
        nonce=0,
        plan=EntryPlan(entry_tx_hash=ENTRY, hold_deadline_unix=NOW + 4.0, curve=CURVE),
    )
    batch = FeedBatch(
        sequence=1,
        block_number=1,
        timestamp=int(NOW) + 2,
        txs=(FeedTx(tx_hash=ENTRY, from_=TOKEN, to=CURVE, input=b"\x00" * 4, value=0),),
    )
    runtime.fire.ingest = lambda _frame: [batch]
    runtime._stop = asyncio.Event()
    runtime._wake = asyncio.Event()

    async def frames():
        yield "{}"

    runtime._feed_connect = lambda _url: frames()
    await runtime._consume_feed("ws://127.0.0.1:9642/feed")
    assert runtime._wake.is_set()
