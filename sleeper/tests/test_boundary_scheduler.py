"""T+1 boundary scheduler driven by FakeClock — no real sleep."""

from __future__ import annotations

from pathlib import Path

from tests.test_fire_predicate import (
    _cohort,
    arm_clock,
    follow_batch,
    launch_batch,
    make_fire,
)
from state import SKIPPED_LATE


def test_window_waits_then_shadows_once_inside_half_open_interval(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, _owner = make_fire(tmp_path, armed={cohort["from"]})
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    pending = fire.pending_launches[0]
    assert pending.target == cohort["timestamp"] + 1.025

    fake._wall = cohort["timestamp"] + 1.024
    fire.tick()
    assert fire.intents == []

    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert len(fire.intents) == 1
    first = fire.intents[0]

    fire.tick()
    assert fire.intents == [first]


def test_after_deadline_tapes_skipped_late_and_does_not_chase(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, owner = make_fire(tmp_path, armed={cohort["from"]})
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    fake._wall = cohort["timestamp"] + 1.250
    fire.tick()
    assert fire.intents == []
    assert owner.snapshot().tape[-1].reason == SKIPPED_LATE
    fake._wall = cohort["timestamp"] + 5.0
    fire.tick()
    assert fire.intents == []
    assert [row.reason for row in owner.snapshot().tape] == [SKIPPED_LATE]


def test_same_second_curve_flow_updates_model_without_delaying_schedule(tmp_path: Path):
    cohort = _cohort("trobi")
    fire, fake, _owner = make_fire(tmp_path, armed={cohort["from"]})
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    target_before = fire.pending_launches[0].target
    reserves_before = fire.pending_launches[0].model.real_quote_reserve
    n1 = [row for row in cohort["follow_curve_txs"] if row["elapsed"] == 0]
    assert len(n1) == 7
    for row in n1:
        fire.on_batch(follow_batch(cohort, row))
    pending = fire.pending_launches[0]
    assert pending.target == target_before
    assert pending.model.real_quote_reserve > reserves_before
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert len(fire.intents) == 1


def test_scheduler_does_not_sleep_real_time(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, _owner = make_fire(tmp_path, armed={cohort["from"]})
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert fake.monotonic() < 0.01
    assert fire.intents
