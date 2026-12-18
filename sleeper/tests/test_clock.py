"""Wall vs monotonic clocks, T+1 send window, clock-offset auto-pause."""

from clock import (
    CLOCK_OFFSET_PAUSE_MS,
    DEFAULT_BOUNDARY_GUARD_MS,
    DEFAULT_ENTRY_DEADLINE_MS,
    SKIPPED_LATE,
    Clock,
    FakeClock,
    entries_allowed,
)


def test_defaults_match_spec():
    assert DEFAULT_BOUNDARY_GUARD_MS == 25
    assert DEFAULT_ENTRY_DEADLINE_MS == 250
    assert CLOCK_OFFSET_PAUSE_MS == 20
    assert SKIPPED_LATE == "skipped:late"


def test_fake_clock_send_window_is_half_open_t_plus_1025_to_1250ms():
    launch_t = 1_000.0
    clock = Clock(wall=FakeClock(wall=launch_t).wall, monotonic=FakeClock().monotonic)
    start, deadline = clock.send_window(launch_t)
    assert start == launch_t + 1.025
    assert deadline == launch_t + 1.250

    early = FakeClock(wall=launch_t + 1.024)
    assert clock.classify(early.wall(), launch_t) == "wait"

    open_edge = FakeClock(wall=launch_t + 1.025)
    assert clock.classify(open_edge.wall(), launch_t) == "send"

    last_inside = FakeClock(wall=launch_t + 1.249)
    assert clock.classify(last_inside.wall(), launch_t) == "send"

    closed_edge = FakeClock(wall=launch_t + 1.250)
    assert clock.classify(closed_edge.wall(), launch_t) == "late"


def test_after_deadline_is_skipped_late_and_does_not_chase():
    launch_t = 50.0
    clock = Clock()
    now = launch_t + 1.250
    assert clock.classify(now, launch_t) == "late"
    assert clock.skip_reason(now, launch_t) == SKIPPED_LATE
    later = launch_t + 5.0
    assert clock.classify(later, launch_t) == "late"
    assert clock.skip_reason(later, launch_t) == SKIPPED_LATE


def test_thirty_ms_offset_auto_pauses_entries():
    assert entries_allowed("armed", offset_ms=20) is True
    assert entries_allowed("armed", offset_ms=20.0) is True
    assert entries_allowed("armed", offset_ms=30) is False
    assert entries_allowed("armed", offset_ms=-30) is False
    assert entries_allowed("armed", offset_ms=20.001) is False


def test_pause_blocks_entries_only():
    assert entries_allowed("paused", offset_ms=0) is False
    assert entries_allowed("armed", offset_ms=0) is True
    assert entries_allowed("paused", offset_ms=5) is False


def test_wall_and_monotonic_are_independent():
    fake = FakeClock(wall=1_700_000_000.0, monotonic=12.5)
    clock = Clock(wall=fake.wall, monotonic=fake.monotonic)
    assert clock.wall() == 1_700_000_000.0
    assert clock.monotonic() == 12.5
    fake.advance(0.1)
    assert clock.wall() == 1_700_000_000.1
    assert clock.monotonic() == 12.6
