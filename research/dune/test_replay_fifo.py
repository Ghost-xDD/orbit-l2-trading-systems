#!/usr/bin/env python3
"""FIFO replay matches the 1c66 cached tape; packed/thin are rejected later.

Run: cd research/dune && python3 test_replay_fifo.py
"""
import json
from pathlib import Path

from fifo_lanes import keep_fifo, lane_for
from replay_fifo_modes import EXIT_SLIP, N1_S, enter_n1, replay_wallet

HERE = Path(__file__).resolve().parent
ACTS = HERE / "out" / "acts_1c66.json"
MODES = HERE / "out" / "modes_1c66.json"


def test_n1_constants_match_the_1c66_script():
    assert N1_S == 0.1
    assert EXIT_SLIP == 0.005


def test_enter_n1_interpolates_along_the_next_fill():
    buys = [{"ts": 0.0, "px": 100.0}, {"ts": 1.0, "px": 110.0}]
    px, how = enter_n1(buys)
    assert how == "interp"
    # w = min(1, 0.1/1) = 0.1 → 100*(1-0.1)+110*0.1 = 101
    assert abs(px - 101.0) < 1e-12


def test_1c66_fifo_n1_matches_modes_json():
    acts = json.loads(ACTS.read_text())
    expected = json.loads(MODES.read_text())["modes"]
    got = replay_wallet(acts)
    for key in ("fifo_n1", "leader_session"):
        assert got[key]["n"] == expected[key]["n"]
        assert abs(got[key]["wr"] - expected[key]["wr"]) < 1e-12
        assert abs(got[key]["med"] - expected[key]["med"]) < 1e-12
    assert abs(got["timing"]["pct_sell_le_5s"] - expected["timing"]["pct_sell_le_5s"]) < 1e-12
    assert got["fifo_n1"]["wr"] > got["leader_session"]["wr"]
    assert got["fifo_n1"]["med"] > got["leader_session"]["med"]


def test_1c66_is_keep_and_lane_p():
    acts = json.loads(ACTS.read_text())
    got = replay_wallet(acts)
    ok, why = keep_fifo(got)
    assert ok and why == "keep"
    assert lane_for(got["hops"]) == "p"


if __name__ == "__main__":
    test_n1_constants_match_the_1c66_script()
    test_enter_n1_interpolates_along_the_next_fill()
    test_1c66_fifo_n1_matches_modes_json()
    test_1c66_is_keep_and_lane_p()
    print("ok")
