"""Replay TROBI (bundle) and FlockFall (open) goldens. Fixture-only, no send."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

FIXTURES = Path(__file__).parent / "fixtures"
SLEEPER_ROOT = Path(__file__).resolve().parents[1]
OUR_WALLET = "0x1111111111111111111111111111111111111111"


def test_replay_v1_set_is_exactly_two_goldens_bundle_and_open():
    from tools.replay import replay_goldens

    report = replay_goldens(
        tax_ceilings=(700, 50),
        hold_secs=(3, 4),
        fixtures_dir=FIXTURES,
        buy_size_wei=20_000_000_000_000_000,
        sleeper_eoa=OUR_WALLET,
    )
    assert report["launch_count"] == 2
    assert report["launch_count"] != 10
    names = [row["name"] for row in report["cohorts"]]
    assert names == ["trobi", "flockfall"]
    by_name = {row["name"]: row for row in report["cohorts"]}
    assert by_name["trobi"]["type"] == "bundle"
    assert by_name["trobi"]["allowlist_len"] == 7
    assert by_name["flockfall"]["type"] == "open"
    assert by_name["flockfall"]["allowlist_len"] == 0
    note = report.get("note") or report.get("disclaimer") or ""
    assert "ten" not in names
    assert "v1" in note.lower() or "golden" in note.lower()


def test_plus_one_entry_passes_700_bps_and_fails_50():
    from tools.replay import replay_goldens

    report = replay_goldens(
        tax_ceilings=(700, 50),
        hold_secs=(3, 4),
        fixtures_dir=FIXTURES,
        buy_size_wei=20_000_000_000_000_000,
        sleeper_eoa=OUR_WALLET,
    )
    for row in report["cohorts"]:
        entry = row["entry"]
        assert entry["predicted_snipe_bps"] == 618
        assert entry["total_haircut_bps"] == 718
        assert entry["tokens_out"] > 0
        ceilings = {item["ceiling_bps"]: item["pass"] for item in entry["tax_ceilings"]}
        assert ceilings[700] is True
        assert ceilings[50] is False


def test_hold_3_and_4_are_reporting_dimensions_without_sell_fixtures():
    from tools.replay import replay_goldens

    report = replay_goldens(
        tax_ceilings=(700, 50),
        hold_secs=(3, 4),
        fixtures_dir=FIXTURES,
        buy_size_wei=20_000_000_000_000_000,
        sleeper_eoa=OUR_WALLET,
    )
    for row in report["cohorts"]:
        holds = {item["hold_secs"]: item for item in row["holds"]}
        assert set(holds) == {3, 4}
        for item in holds.values():
            note = (item.get("note") or "").lower()
            assert "sell" in note and "fixture" in note
            assert item.get("exit") is None
            assert item.get("net_return") is None


def test_replay_does_not_import_live_rpc_or_signing():
    import tools.replay as replay

    source = Path(replay.__file__).read_text()
    lowered = source.lower()
    assert "eth_sendrawtransaction" not in lowered
    assert "private_key" not in lowered
    assert "https://" not in source
    assert "wss://" not in source


def test_replay_cli_runs_against_on_disk_fixtures():
    env = {**os.environ, "PYTHONPATH": str(SLEEPER_ROOT)}
    proc = subprocess.run(
        [
            sys.executable,
            "-m",
            "tools.replay",
            "--tax-ceilings",
            "700,50",
            "--hold-secs",
            "3,4",
        ],
        cwd=SLEEPER_ROOT,
        capture_output=True,
        text=True,
        timeout=15,
        env=env,
        check=False,
    )
    assert proc.returncode == 0, proc.stderr
    report = json.loads(proc.stdout)
    assert report["launch_count"] == 2
    by_name = {row["name"]: row for row in report["cohorts"]}
    assert by_name["trobi"]["type"] == "bundle"
    assert by_name["flockfall"]["type"] == "open"
    text = (proc.stderr or "") + proc.stdout
    assert "bundle" in text
    assert "open" in text
