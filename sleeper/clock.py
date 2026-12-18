"""Wall vs monotonic clocks, T+1 send window, clock-offset auto-pause."""

from __future__ import annotations

import time
from collections.abc import Callable

CLOCK_OFFSET_PAUSE_MS = 20
DEFAULT_BOUNDARY_GUARD_MS = 25
DEFAULT_ENTRY_DEADLINE_MS = 250
SKIPPED_LATE = "skipped:late"


class FakeClock:
    """Injectable wall/monotonic pair for tests."""

    def __init__(self, wall: float = 0.0, monotonic: float = 0.0) -> None:
        self._wall = wall
        self._monotonic = monotonic

    def wall(self) -> float:
        return self._wall

    def monotonic(self) -> float:
        return self._monotonic

    def advance(self, seconds: float) -> None:
        self._wall += seconds
        self._monotonic += seconds


class Clock:
    def __init__(
        self,
        wall: Callable[[], float] | None = None,
        monotonic: Callable[[], float] | None = None,
    ) -> None:
        self._wall = wall if wall is not None else time.time
        self._monotonic = monotonic if monotonic is not None else time.monotonic

    def wall(self) -> float:
        return self._wall()

    def monotonic(self) -> float:
        return self._monotonic()

    def send_window(
        self,
        launch_ts: float,
        boundary_guard_ms: int = DEFAULT_BOUNDARY_GUARD_MS,
        entry_deadline_ms: int = DEFAULT_ENTRY_DEADLINE_MS,
    ) -> tuple[float, float]:
        """Half-open send window [T+1s+guard, T+1s+deadline)."""
        one = launch_ts + 1.0
        start = one + boundary_guard_ms / 1000.0
        deadline = one + entry_deadline_ms / 1000.0
        return start, deadline

    def classify(
        self,
        now_wall: float,
        launch_ts: float,
        boundary_guard_ms: int = DEFAULT_BOUNDARY_GUARD_MS,
        entry_deadline_ms: int = DEFAULT_ENTRY_DEADLINE_MS,
    ) -> str:
        start, deadline = self.send_window(
            launch_ts,
            boundary_guard_ms=boundary_guard_ms,
            entry_deadline_ms=entry_deadline_ms,
        )
        if now_wall < start:
            return "wait"
        if now_wall >= deadline:
            return "late"
        return "send"

    def skip_reason(
        self,
        now_wall: float,
        launch_ts: float,
        boundary_guard_ms: int = DEFAULT_BOUNDARY_GUARD_MS,
        entry_deadline_ms: int = DEFAULT_ENTRY_DEADLINE_MS,
    ) -> str | None:
        if self.classify(now_wall, launch_ts, boundary_guard_ms, entry_deadline_ms) == "late":
            return SKIPPED_LATE
        return None


def entries_allowed(effective_master: str, offset_ms: float) -> bool:
    """Pause and clock-offset > 20ms block entries only."""
    if effective_master != "armed":
        return False
    if abs(offset_ms) > CLOCK_OFFSET_PAUSE_MS:
        return False
    return True
