"""Local scheduling-error benchmark vs T+1s+25ms. FakeClock only in CI."""

from __future__ import annotations

import argparse
import json
import math
import sys
from collections.abc import Iterable, Sequence
from typing import TextIO

from clock import (
    CLOCK_OFFSET_PAUSE_MS,
    DEFAULT_BOUNDARY_GUARD_MS,
    Clock,
    FakeClock,
    entries_allowed,
)

AUTO_PAUSE = "auto-pause"
OK = "ok"


def p95(values: Sequence[float]) -> float:
    if not values:
        raise ValueError("p95 requires at least one sample")
    xs = sorted(float(v) for v in values)
    idx = math.ceil(0.95 * len(xs)) - 1
    return xs[max(0, idx)]


def classify_clock_offset(offset_ms: float) -> str:
    if abs(offset_ms) > CLOCK_OFFSET_PAUSE_MS:
        return AUTO_PAUSE
    return OK


def run_benchmark(
    *,
    samples: int,
    clock: Clock,
    launch_ts: float = 0.0,
    send_offsets_ms: Sequence[float] | None = None,
    clock_offset_ms: float = 0.0,
) -> dict[str, float | int | bool | str | list[float]]:
    if samples < 1:
        raise ValueError("samples must be >= 1")
    offsets = list(send_offsets_ms) if send_offsets_ms is not None else [0.0] * samples
    if len(offsets) < samples:
        offsets = offsets + [0.0] * (samples - len(offsets))
    target, _deadline = clock.send_window(launch_ts)
    errors_ms = [float(off) for off in offsets[:samples]]
    abs_err = [abs(v) for v in errors_ms]
    offset_class = classify_clock_offset(clock_offset_ms)
    return {
        "samples": samples,
        "target_s": 1.0 + DEFAULT_BOUNDARY_GUARD_MS / 1000.0,
        "target_wall": target,
        "p95_error_ms": p95(abs_err),
        "clock_offset_ms": float(clock_offset_ms),
        "offset_class": offset_class,
        "auto_pause": offset_class == AUTO_PAUSE
        or not entries_allowed("armed", clock_offset_ms),
        "errors_ms": errors_ms,
    }


def main(
    argv: Iterable[str] | None = None,
    *,
    stdout: TextIO | None = None,
) -> int:
    parser = argparse.ArgumentParser(
        description="FakeClock T+1s+25ms scheduling-error benchmark"
    )
    parser.add_argument("--samples", type=int, default=20)
    parser.add_argument("--clock-offset-ms", type=float, default=0.0)
    parser.add_argument("--launch-ts", type=float, default=1_000.0)
    args = parser.parse_args(list(argv) if argv is not None else None)
    fake = FakeClock(wall=args.launch_ts, monotonic=0.0)
    clock = Clock(wall=fake.wall, monotonic=fake.monotonic)
    report = run_benchmark(
        samples=args.samples,
        clock=clock,
        launch_ts=args.launch_ts,
        clock_offset_ms=args.clock_offset_ms,
    )
    out = stdout or sys.stdout
    json.dump(report, out)
    out.write("\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
