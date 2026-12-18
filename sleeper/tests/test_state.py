"""Single-writer JSON state, durable claim, nonce, boot paused."""

import json
import os
from pathlib import Path
from unittest.mock import patch

import pytest

from state import (
    DEFAULT_STATE_PATH,
    SKIPPED_GRADUATION,
    SKIPPED_HAIRCUT,
    SKIPPED_LATE,
    SKIPPED_NO_FUNDS,
    SKIPPED_PAUSED,
    SKIPPED_POSITION_OPEN,
    SKIPPED_SNIPE_TAX,
    TAPE_CAP,
    ClaimResult,
    DisarmCandidate,
    EntryPlan,
    ExpireCandidate,
    ReviveCandidate,
    Knobs,
    NonceStuck,
    SetKnobs,
    ClearCandidates,
    DropCandidatesNotMatching,
    SetLeader,
    SetMaster,
    StateOwner,
    UpsertCandidate,
    clamp_backfill_hours,
)


LEADER = "0x00fd13758751bc179794e47a97d7237e3c64b6a9"
HASH_A = "0x" + "aa" * 32
HASH_B = "0x" + "bb" * 32
HASH_C = "0x" + "cc" * 32
RAW_A = bytes.fromhex("f85f8e41" + "00" * 32)
RAW_B = bytes.fromhex("f85f8e41" + "ff" * 32)


@pytest.fixture
def owner(tmp_path: Path) -> StateOwner:
    return StateOwner(path=tmp_path / "state.json")


def test_default_state_path_is_var_lib_sleeper():
    assert DEFAULT_STATE_PATH == Path("/var/lib/sleeper/state.json")


def test_knobs_defaults_match_spec(owner: StateOwner):
    knobs = owner.snapshot().knobs
    assert knobs.buy_size_eth == 0.02
    assert knobs.slippage_pct == 20
    assert knobs.max_snipe_tax_bps == 700
    assert knobs.max_total_haircut_bps == 900
    assert knobs.boundary_guard_ms == 25
    assert knobs.entry_deadline_ms == 250
    assert knobs.backfill_hours == 6
    assert knobs.candidates_page_size == 25
    assert knobs.exit.mode == "hold_secs"
    assert knobs.exit.hold_secs == 4


def test_clamp_backfill_hours():
    assert clamp_backfill_hours(6) == 6
    assert clamp_backfill_hours(1) == 1
    assert clamp_backfill_hours(24) == 24
    assert clamp_backfill_hours(0) == 1
    assert clamp_backfill_hours(25) == 24
    assert clamp_backfill_hours("nope") == 6


def test_old_state_json_without_backfill_hours_defaults_to_6(tmp_path: Path):
    path = tmp_path / "state.json"
    path.write_text('{"knobs":{"buy_size_eth":0.02}}', encoding="utf-8")
    owner = StateOwner(path=path)
    assert owner.snapshot().knobs.backfill_hours == 6


def test_tape_skip_reason_literals():
    assert SKIPPED_PAUSED == "skipped:paused"
    assert SKIPPED_LATE == "skipped:late"
    assert SKIPPED_NO_FUNDS == "skipped:no_funds"
    assert SKIPPED_POSITION_OPEN == "skipped:position_open"
    assert SKIPPED_SNIPE_TAX == "skipped:snipe_tax"
    assert SKIPPED_HAIRCUT == "skipped:haircut"
    assert SKIPPED_GRADUATION == "skipped:graduation"
    assert TAPE_CAP == 200


def test_submit_does_not_write_disk_until_drain(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    owner.submit(SetLeader(LEADER))
    assert not path.exists()
    owner.drain()
    assert path.exists()
    assert owner.snapshot().leader == LEADER


def test_boot_effective_master_is_paused_even_if_requested_armed(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    owner.submit(SetMaster("armed"))
    owner.drain()
    live = owner.snapshot()
    assert live.requested_master == "armed"
    assert live.effective_master == "armed"

    reloaded = StateOwner(path=path)
    boot = reloaded.snapshot()
    assert boot.requested_master == "armed"
    assert boot.effective_master == "paused"


def test_crash_mid_write_leaves_previous_valid_file(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    owner.submit(SetLeader(LEADER))
    owner.drain()
    previous = path.read_text()
    assert json.loads(previous)["leader"] == LEADER

    def crash_replace(_src: str, _dst: str) -> None:
        raise OSError("simulated crash after temp fsync")

    owner.submit(SetLeader("0x" + "11" * 20))
    with patch("state.os.replace", crash_replace):
        with pytest.raises(OSError, match="simulated crash"):
            owner.drain()

    assert path.read_text() == previous
    recovered = StateOwner(path=path)
    assert recovered.snapshot().leader == LEADER


def test_claim_attempt_is_durable_before_returning_permission(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    result = owner.claim_attempt(HASH_A, raw_tx=RAW_A)
    assert isinstance(result, ClaimResult)
    assert result.send_permitted is True
    assert result.raw_tx == RAW_A
    assert json.loads(path.read_text())["attempted"] == [HASH_A]
    assert bytes.fromhex(json.loads(path.read_text())["pending_raw_tx"][2:]) == RAW_A

    reloaded = StateOwner(path=path)
    snap = reloaded.snapshot()
    assert HASH_A in snap.attempted
    assert snap.pending_raw_tx == RAW_A


def test_reclaim_older_hash_returns_its_own_raw_not_later_launch(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    first = owner.claim_attempt(HASH_A, raw_tx=RAW_A)
    assert first.send_permitted is True
    assert first.raw_tx == RAW_A

    owner.confirm_fill(
        leader_tx_hash=HASH_A,
        token="0x" + "aa" * 20,
        curve="0x" + "bb" * 20,
        hold_deadline_unix=1_700_000_004.0,
        entry_tx_hash="0x" + "cc" * 32,
    )
    assert owner.snapshot().pending_entry is None

    # Fill left an open position that would skip B. Drop it so the next
    # launch can be claimed (the overwrite that unkeyed pending_raw_tx allows).
    data = json.loads(path.read_text())
    data["open_position"] = None
    path.write_text(json.dumps(data))
    owner = StateOwner(path=path)

    claimed_b = owner.claim_attempt(HASH_B, raw_tx=RAW_B)
    assert claimed_b.send_permitted is True
    assert claimed_b.raw_tx == RAW_B

    again = owner.claim_attempt(HASH_A, raw_tx=None)
    assert again.send_permitted is False
    assert again.already_attempted is True
    assert again.raw_tx == RAW_A
    assert again.raw_tx != RAW_B


def test_never_rebuy_attempted_launch_hash_keeps_identical_raw(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    first = owner.claim_attempt(HASH_A, raw_tx=RAW_A)
    assert first.send_permitted is True

    second = owner.claim_attempt(HASH_A, raw_tx=RAW_B)
    assert second.send_permitted is False
    assert second.already_attempted is True
    assert second.raw_tx == RAW_A
    assert second.raw_tx != RAW_B

    reloaded = StateOwner(path=path)
    again = reloaded.claim_attempt(HASH_A, raw_tx=None)
    assert again.send_permitted is False
    assert again.already_attempted is True
    assert again.raw_tx == RAW_A
    assert reloaded.peek_next() == 0


def test_second_matching_launch_tapes_skipped_position_open(owner: StateOwner):
    first = owner.claim_attempt(HASH_A, raw_tx=RAW_A)
    assert first.send_permitted is True
    second = owner.claim_attempt(HASH_B, raw_tx=RAW_B)
    assert second.send_permitted is False
    assert second.reason == SKIPPED_POSITION_OPEN
    tape = owner.snapshot().tape
    assert tape[-1].reason == SKIPPED_POSITION_OPEN
    assert tape[-1].leader_tx_hash == HASH_B
    assert HASH_B not in owner.snapshot().attempted
    assert owner.snapshot().pending_entry is not None
    assert owner.snapshot().pending_entry.leader_tx_hash == HASH_A


def test_open_position_also_blocks_and_tapes_position_open(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    owner.claim_attempt(HASH_A, raw_tx=RAW_A)
    owner.confirm_fill(
        leader_tx_hash=HASH_A,
        token="0x" + "aa" * 20,
        curve="0x" + "bb" * 20,
        hold_deadline_unix=1_700_000_004.0,
        entry_tx_hash="0x" + "cc" * 32,
    )
    assert owner.snapshot().pending_entry is None
    assert owner.snapshot().open_position is not None

    blocked = owner.claim_attempt(HASH_B, raw_tx=RAW_B)
    assert blocked.send_permitted is False
    assert blocked.reason == SKIPPED_POSITION_OPEN


def test_boot_resumes_snapshotted_exit_rule(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    owner.claim_attempt(HASH_A, raw_tx=RAW_A)
    owner.confirm_fill(
        leader_tx_hash=HASH_A,
        token="0x" + "aa" * 20,
        curve="0x" + "bb" * 20,
        hold_deadline_unix=1_700_000_004.0,
        entry_tx_hash="0x" + "cc" * 32,
        exit_tx_hash=None,
    )
    reloaded = StateOwner(path=path)
    pos = reloaded.snapshot().open_position
    assert pos is not None
    assert pos.exit.mode == "hold_secs"
    assert pos.exit.hold_secs == 4
    assert pos.exit.hold_deadline_unix == 1_700_000_004.0
    assert pos.exit.entry_tx_hash == "0x" + "cc" * 32
    assert pos.exit.exit_tx_hash is None


def test_record_skip_writes_known_tape_reasons(owner: StateOwner):
    owner.record_skip(HASH_A, SKIPPED_PAUSED)
    owner.record_skip(HASH_A, SKIPPED_LATE)
    owner.record_skip(HASH_A, SKIPPED_NO_FUNDS)
    reasons = [row.reason for row in owner.snapshot().tape]
    assert reasons == [SKIPPED_PAUSED, SKIPPED_LATE, SKIPPED_NO_FUNDS]


def test_tape_caps_at_200(owner: StateOwner):
    for i in range(TAPE_CAP + 10):
        owner.record_skip(f"0x{i:064x}", SKIPPED_PAUSED)
    snap = owner.snapshot()
    assert len(snap.tape) == TAPE_CAP
    assert snap.tape[0].leader_tx_hash == f"0x{10:064x}"
    assert snap.tape[-1].leader_tx_hash == f"0x{TAPE_CAP + 9:064x}"


def test_nonce_reserve_rollback_stuck_recover_replace(owner: StateOwner):
    owner.seed_nonce(7)
    assert owner.reserve() == 7
    assert owner.reserve() == 8
    owner.rollback()
    assert owner.reserve() == 8
    owner.mark_stuck(8, tx_hash=HASH_A, exit_reconciliation=False)
    with pytest.raises(NonceStuck, match="nonce_stuck"):
        owner.reserve()
    assert owner.stuck().nonce == 8
    owner.recover_at(9)
    assert owner.stuck() is None
    assert owner.reserve() == 9

    owner.mark_stuck(9, tx_hash=HASH_B, exit_reconciliation=True)
    owner.replace_stuck()
    assert owner.stuck() is None
    assert owner.peek_next() == 9
    assert owner.reserve() == 9


def test_ambiguous_send_does_not_allocate_fresh_nonce(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    owner.seed_nonce(3)
    reserved = owner.reserve()
    assert reserved == 3
    claimed = owner.claim_attempt(HASH_A, raw_tx=RAW_A, nonce=reserved)
    assert claimed.send_permitted is True
    owner.mark_stuck(3, tx_hash=None, exit_reconciliation=False)

    reloaded = StateOwner(path=path)
    again = reloaded.claim_attempt(HASH_A, raw_tx=None)
    assert again.raw_tx == RAW_A
    with pytest.raises(NonceStuck):
        reloaded.reserve()
    reloaded.replace_stuck()
    assert reloaded.reserve() == 3


def test_set_knobs_persists(owner: StateOwner):
    knobs = Knobs(
        buy_size_eth=0.03,
        slippage_pct=10,
        max_snipe_tax_bps=50,
        max_total_haircut_bps=200,
        boundary_guard_ms=10,
        entry_deadline_ms=100,
    )
    knobs.exit.mode = "manual"
    knobs.exit.hold_secs = 3
    owner.submit(SetKnobs(knobs))
    owner.drain()
    got = owner.snapshot().knobs
    assert got.buy_size_eth == 0.03
    assert got.exit.mode == "manual"
    assert got.exit.hold_secs == 3


def test_upsert_disarm_expire_candidate_commands(owner: StateOwner):
    dest = "0xae60166000000000000000000000000000000001"
    owner.submit(
        UpsertCandidate(
            addr=dest,
            leader=LEADER,
            arm_eth=0.09,
            lifecycle="watching_across",
            armed=False,
            funding_tx=HASH_A,
            watching_since=1_700_000_000.0,
        )
    )
    owner.drain()
    row = owner.snapshot().candidates[dest.lower()]
    assert row["lifecycle"] == "watching_across"
    assert row["armed"] is False
    assert row["arm_eth"] == 0.09
    assert row["funding_tx"] == HASH_A
    nonce_before = owner.peek_next()

    owner.submit(
        UpsertCandidate(
            addr=dest,
            leader=LEADER,
            arm_eth=0.09,
            across_ts=1_700_003_600.0,
            lifecycle="armed",
            armed=True,
            funding_tx=HASH_A,
            bridge_tx=HASH_B,
        )
    )
    owner.drain()
    armed = owner.snapshot().candidates[dest.lower()]
    assert armed["lifecycle"] == "armed"
    assert armed["armed"] is True
    assert armed["bridge_tx"] == HASH_B

    owner.submit(DisarmCandidate(dest))
    owner.drain()
    disarmed = owner.snapshot().candidates[dest.lower()]
    assert disarmed["lifecycle"] == "disarmed"
    assert disarmed["armed"] is False

    owner.submit(ExpireCandidate(dest))
    owner.drain()
    expired = owner.snapshot().candidates[dest.lower()]
    assert expired["lifecycle"] == "expired"
    assert expired["armed"] is False
    assert owner.peek_next() == nonce_before


def test_clear_candidates_drops_all_rows(owner: StateOwner):
    dest = "0xae60166000000000000000000000000000000001"
    owner.submit(
        UpsertCandidate(addr=dest, leader=LEADER, lifecycle="armed", armed=True)
    )
    owner.drain()
    assert dest.lower() in owner.snapshot().candidates
    owner.submit(ClearCandidates())
    owner.drain()
    assert owner.snapshot().candidates == {}


def test_drop_candidates_not_matching_keeps_only_that_leader(owner: StateOwner):
    keep = "0xae60166000000000000000000000000000000001"
    drop = "0xd8a1727a00000000000000000000000000000002"
    other = "0x1111111111111111111111111111111111111111"
    owner.submit(UpsertCandidate(addr=keep, leader=LEADER, lifecycle="armed", armed=True))
    owner.submit(
        UpsertCandidate(addr=drop, leader=other, lifecycle="disarmed", armed=False)
    )
    owner.drain()
    owner.submit(DropCandidatesNotMatching(LEADER))
    owner.drain()
    snap = owner.snapshot().candidates
    assert keep.lower() in snap
    assert drop.lower() not in snap


def test_revive_unlocks_disarmed_so_upsert_can_rearm(owner: StateOwner):
    dest = "0xae60166000000000000000000000000000000001"
    owner.submit(
        UpsertCandidate(addr=dest, leader=LEADER, lifecycle="armed", armed=True)
    )
    owner.drain()
    owner.submit(DisarmCandidate(dest))
    owner.drain()
    owner.submit(
        UpsertCandidate(addr=dest, leader=LEADER, lifecycle="armed", armed=True)
    )
    owner.drain()
    assert owner.snapshot().candidates[dest.lower()]["lifecycle"] == "disarmed"

    owner.submit(ReviveCandidate(dest))
    owner.drain()
    revived = owner.snapshot().candidates[dest.lower()]
    assert revived["lifecycle"] == "watching_across"
    assert revived["armed"] is False

    owner.submit(
        UpsertCandidate(addr=dest, leader=LEADER, lifecycle="armed", armed=True)
    )
    owner.drain()
    armed = owner.snapshot().candidates[dest.lower()]
    assert armed["lifecycle"] == "armed"
    assert armed["armed"] is True


def test_feed_watermark_round_trip(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    assert owner.snapshot().feed_watermark is None
    owner.set_watermark(48_462_964)
    assert owner.snapshot().feed_watermark == 48_462_964
    assert json.loads(path.read_text())["feed_watermark"] == 48_462_964
    reloaded = StateOwner(path=path)
    assert reloaded.snapshot().feed_watermark == 48_462_964


def test_entry_plan_survives_state_reload(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    plan = EntryPlan(
        entry_tx_hash=HASH_B,
        launch_ts=1_700_000_000,
        hold_deadline_unix=1_700_000_005.0,
        token="0x1234567890123456789012345678901234567890",
        curve="0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        pair_token="0x0000000000000000000000000000000000000000",
        pool_fee=0,
        tick_spacing=200,
        recipient="0xcccccccccccccccccccccccccccccccccccccccc",
    )
    claimed = owner.claim_attempt(HASH_A, raw_tx=RAW_A, nonce=3, plan=plan)
    assert claimed.send_permitted is True

    reloaded = StateOwner(path=path)
    stored = reloaded.snapshot().pending_entry
    assert stored is not None and stored.plan is not None
    assert stored.plan.entry_tx_hash == HASH_B
    assert stored.plan.hold_deadline_unix == 1_700_000_005.0
    assert stored.plan.curve == "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    assert stored.plan.tick_spacing == 200
    assert reloaded.snapshot().raw_by_hash[HASH_B] == RAW_A


def test_state_json_without_plan_still_loads(tmp_path: Path):
    path = tmp_path / "state.json"
    path.write_text(
        json.dumps(
            {
                "pending_entry": {
                    "leader_tx_hash": HASH_A,
                    "raw_tx": "0x0102",
                    "nonce": 0,
                }
            }
        ),
        encoding="utf-8",
    )
    pending = StateOwner(path=path).snapshot().pending_entry
    assert pending is not None
    assert pending.plan is None
    assert pending.raw_tx == b"\x01\x02"


def test_clear_pending_entry_releases_nonce_only_when_nothing_was_sent(
    tmp_path: Path,
):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.seed_nonce(4)
    reserved = owner.reserve()
    owner.claim_attempt(HASH_A, raw_tx=RAW_A, nonce=reserved)
    assert owner.peek_next() == 5

    owner.clear_pending_entry("shadow_no_send")

    assert owner.snapshot().pending_entry is None
    assert owner.peek_next() == 4
    assert owner.snapshot().tape[-1].reason == "shadow_no_send"


def test_clear_pending_entry_keeps_nonce_after_a_mined_revert(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.seed_nonce(4)
    reserved = owner.reserve()
    owner.claim_attempt(HASH_A, raw_tx=RAW_A, nonce=reserved)
    assert owner.peek_next() == 5

    owner.clear_pending_entry("entry_reverted")

    assert owner.snapshot().pending_entry is None
    assert owner.peek_next() == 5
    assert owner.snapshot().tape[-1].reason == "entry_reverted"


def test_clear_pending_entry_leaves_an_advanced_nonce_alone(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.seed_nonce(4)
    reserved = owner.reserve()
    owner.claim_attempt(HASH_A, raw_tx=RAW_A, nonce=reserved)
    owner.reserve()
    assert owner.peek_next() == 6

    owner.clear_pending_entry("entry_reverted")

    assert owner.peek_next() == 6


def test_close_position_unblocks_the_next_entry(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.claim_attempt(HASH_A, raw_tx=RAW_A)
    owner.confirm_fill(
        leader_tx_hash=HASH_A,
        token="0x1234567890123456789012345678901234567890",
        curve="0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        hold_deadline_unix=1.0,
        entry_tx_hash=HASH_B,
    )
    assert owner.snapshot().open_position is not None

    owner.close_position(HASH_B)

    assert owner.snapshot().open_position is None
    assert owner.snapshot().tape[-1].reason == "exit_confirmed"
    assert owner.claim_attempt(HASH_C, raw_tx=RAW_A).send_permitted is True


def test_set_hold_deadline_prefers_the_open_position(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    plan = EntryPlan(entry_tx_hash=HASH_B, hold_deadline_unix=10.0)
    owner.claim_attempt(HASH_A, raw_tx=RAW_A, plan=plan)

    owner.set_hold_deadline(11.0)
    assert owner.snapshot().pending_entry.plan.hold_deadline_unix == 11.0

    owner.confirm_fill(
        leader_tx_hash=HASH_A,
        token="0x1234567890123456789012345678901234567890",
        curve="0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        hold_deadline_unix=11.0,
        entry_tx_hash=HASH_B,
    )
    owner.set_hold_deadline(12.0)
    assert owner.snapshot().open_position.exit.hold_deadline_unix == 12.0


def test_set_exit_tx_hash_round_trips_and_clears(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.confirm_fill(
        leader_tx_hash=HASH_A,
        token="0x1234567890123456789012345678901234567890",
        curve="0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        hold_deadline_unix=1.0,
        entry_tx_hash=HASH_B,
    )
    owner.set_exit_tx_hash(HASH_C)
    assert owner.snapshot().open_position.exit.exit_tx_hash == HASH_C
    owner.set_exit_tx_hash(None)
    assert owner.snapshot().open_position.exit.exit_tx_hash is None


def test_confirm_fill_mode_override_writes_manual(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.confirm_fill(
        leader_tx_hash=HASH_A,
        token="0x1234567890123456789012345678901234567890",
        curve="0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        hold_deadline_unix=1.0,
        entry_tx_hash=HASH_B,
        mode="manual",
    )
    assert owner.snapshot().open_position.exit.mode == "manual"


def test_open_position_without_presign_fields_still_loads(tmp_path: Path):
    path = tmp_path / "state.json"
    path.write_text(
        json.dumps(
            {
                "open_position": {
                    "leader_tx_hash": HASH_A,
                    "token": "0x1234567890123456789012345678901234567890",
                    "curve": "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "exit": {
                        "mode": "hold_secs",
                        "hold_secs": 4,
                        "hold_deadline_unix": 1.0,
                        "entry_tx_hash": HASH_B,
                    },
                }
            }
        ),
        encoding="utf-8",
    )
    pos = StateOwner(path=path).snapshot().open_position
    assert pos is not None
    assert pos.exit.presigned_tx_hash is None
    assert pos.exit.presigned_nonce is None
    assert pos.exit.presigned_v4 is False


def test_set_presigned_survives_reload(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    owner.confirm_fill(
        leader_tx_hash=HASH_A,
        token="0x1234567890123456789012345678901234567890",
        curve="0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        hold_deadline_unix=1.0,
        entry_tx_hash=HASH_B,
    )
    owner.store_raw(HASH_C, RAW_A)
    owner.set_presigned(tx_hash=HASH_C, nonce=7, v4=False)

    reloaded = StateOwner(path=path)
    pos = reloaded.snapshot().open_position
    assert pos.exit.presigned_tx_hash == HASH_C
    assert pos.exit.presigned_nonce == 7
    assert pos.exit.presigned_v4 is False
    assert reloaded.snapshot().raw_by_hash[HASH_C] == RAW_A
