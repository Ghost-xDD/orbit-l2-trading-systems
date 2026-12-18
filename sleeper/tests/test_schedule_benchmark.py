"""Local T+1s+25ms scheduling error via FakeClock. No live send."""

from __future__ import annotations

import math
from pathlib import Path

from clock import CLOCK_OFFSET_PAUSE_MS, DEFAULT_BOUNDARY_GUARD_MS, Clock, FakeClock


def test_p95_error_is_computed_against_t_plus_1s_25ms_target():
    from tools.schedule_benchmark import run_benchmark

    launch_ts = 1_000.0
    target = launch_ts + 1.0 + DEFAULT_BOUNDARY_GUARD_MS / 1000.0
    assert target == launch_ts + 1.025

    # 20 samples: 19 exact, one 40ms late. Nearest-rank p95 of |error| is 0.
    offsets_ms = [0.0] * 19 + [40.0]
    fake = FakeClock(wall=launch_ts, monotonic=0.0)
    clock = Clock(wall=fake.wall, monotonic=fake.monotonic)
    report = run_benchmark(
        samples=20,
        clock=clock,
        launch_ts=launch_ts,
        send_offsets_ms=offsets_ms,
        clock_offset_ms=0.0,
    )
    assert report["samples"] == 20
    assert report["target_s"] == 1.025
    assert report["p95_error_ms"] == 0.0
    assert report["auto_pause"] is False
    assert fake.monotonic() < 0.01


def test_p95_uses_all_twenty_injected_errors():
    from tools.schedule_benchmark import p95, run_benchmark

    offsets_ms = [float(i) for i in range(20)]  # 0..19
    fake = FakeClock(wall=0.0, monotonic=0.0)
    clock = Clock(wall=fake.wall, monotonic=fake.monotonic)
    report = run_benchmark(
        samples=20,
        clock=clock,
        launch_ts=50.0,
        send_offsets_ms=offsets_ms,
        clock_offset_ms=0.0,
    )
    expected = p95([abs(x) for x in offsets_ms])
    assert report["p95_error_ms"] == expected
    # nearest-rank 95th of 20 is index ceil(0.95*20)-1 = 18 → 18ms
    assert report["p95_error_ms"] == 18.0
    assert math.ceil(0.95 * 20) - 1 == 18


def test_clock_offset_over_20ms_is_auto_pause():
    from tools.schedule_benchmark import classify_clock_offset, run_benchmark

    assert CLOCK_OFFSET_PAUSE_MS == 20
    assert classify_clock_offset(20.0) == "ok"
    assert classify_clock_offset(20.001) == "auto-pause"
    assert classify_clock_offset(-21.0) == "auto-pause"

    fake = FakeClock()
    clock = Clock(wall=fake.wall, monotonic=fake.monotonic)
    report = run_benchmark(
        samples=20,
        clock=clock,
        launch_ts=0.0,
        send_offsets_ms=[0.0] * 20,
        clock_offset_ms=21.0,
    )
    assert report["auto_pause"] is True
    assert report["clock_offset_ms"] == 21.0
    assert report["offset_class"] == "auto-pause"


def test_schedule_benchmark_cli_samples_20(tmp_path: Path):
    import json
    import os
    import subprocess
    import sys

    root = Path(__file__).resolve().parents[1]
    env = {**os.environ, "PYTHONPATH": str(root)}
    proc = subprocess.run(
        [sys.executable, "-m", "tools.schedule_benchmark", "--samples", "20"],
        cwd=root,
        capture_output=True,
        text=True,
        timeout=15,
        env=env,
        check=False,
    )
    assert proc.returncode == 0, proc.stderr
    report = json.loads(proc.stdout)
    assert report["samples"] == 20
    assert "p95_error_ms" in report
    assert "auto_pause" in report
