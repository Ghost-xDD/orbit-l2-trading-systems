#!/usr/bin/env python3
"""FIFO keep-judge and Exact hop split.

Run: cd research/dune && python3 test_fifo_lanes.py
"""
from fifo_lanes import EXACT_TOS, keep_fifo, lane_for, split_reports


def _report(**kw):
    base = {
        "wallet": "0x" + "11" * 20,
        "fifo_n1": {"n": 80, "wr": 0.60, "med": 0.15},
        "leader_session": {"n": 80, "wr": 0.50, "med": 0.00},
        "timing": {"n": 80, "pct_sell_le_5s": 0.05},
        "hops": [{"to": "", "lp": "pons_v2"}] * 80,
    }
    base.update(kw)
    return base


def test_keep_requires_fifo_edge_on_wr_and_median():
    ok, why = keep_fifo(_report())
    assert ok and why == "keep"
    no_wr, why = keep_fifo(_report(fifo_n1={"n": 80, "wr": 0.40, "med": 0.20}))
    assert not no_wr and why == "no_edge"
    no_med, why = keep_fifo(_report(fifo_n1={"n": 80, "wr": 0.70, "med": -0.01}))
    assert not no_med and why == "no_edge"


def test_packed_rejected_even_if_fifo_wr_is_high():
    packed = _report(
        fifo_n1={"n": 80, "wr": 0.90, "med": 0.50},
        leader_session={"n": 80, "wr": 0.10, "med": 0.00},
        timing={"n": 80, "pct_sell_le_5s": 0.80},
    )
    ok, why = keep_fifo(packed)
    assert not ok and why == "packed"


def test_thin_closed_sample_rejected():
    thin = _report(
        fifo_n1={"n": 8, "wr": 0.90, "med": 0.50},
        leader_session={"n": 8, "wr": 0.10, "med": 0.00},
        timing={"n": 8, "pct_sell_le_5s": 0.00},
    )
    ok, why = keep_fifo(thin)
    assert not ok and why == "thin"


def test_dead_to_with_fifo_edge_is_lane_x_not_dropped():
    hops = [{"to": "0x" + "dead" * 10, "lp": ""}] * 50
    row = _report(hops=hops)
    assert lane_for(hops) == "x"
    p, x = split_reports([row])
    assert p == []
    assert x[0]["wallet"] == row["wallet"]
    assert "0xdead" not in EXACT_TOS


def test_pons_gmgn_majority_is_lane_p():
    hops = [{"to": "", "lp": "pons_v2"}] * 40 + [{"to": "", "lp": "flap"}] * 10
    assert lane_for(hops) == "p"
    gmgn = [{"to": "0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc", "lp": ""}] * 30
    assert lane_for(gmgn) == "p"


def test_unknown_to_is_not_a_reject_on_keep():
    hops = [{"to": "0x" + "ab" * 20, "lp": "mystery_router"}] * 60
    row = _report(hops=hops)
    ok, why = keep_fifo(row)
    assert ok and why == "keep"
    p, x = split_reports([row])
    assert p == []
    assert len(x) == 1


if __name__ == "__main__":
    test_keep_requires_fifo_edge_on_wr_and_median()
    test_packed_rejected_even_if_fifo_wr_is_high()
    test_thin_closed_sample_rejected()
    test_dead_to_with_fifo_edge_is_lane_x_not_dropped()
    test_pons_gmgn_majority_is_lane_p()
    test_unknown_to_is_not_a_reject_on_keep()
    print("ok")
