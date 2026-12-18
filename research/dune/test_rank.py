#!/usr/bin/env python3
"""Fixtures for rank.py. Run: cd research/dune && python3 test_rank.py"""
import contextlib
import io
import json
import random
import sys
import tempfile
from pathlib import Path

import rank

HEADER = (
    "wallet,source,is_seed,days_active,n_txs,n_fills,n_tokens,n_to,swap_share,"
    "med_buy_usd,usdg_share,weth_share,native_share,other_share,routed_share,n_sessions,"
    "n_resolved,n_wins,wr_session,med_hold_s,med_hold_win_s,med_hold_loss_s,"
    "pct_le_60s,pct_le_300s,mixed_quote_share,session_pnl_usd,n_token_pos,"
    "rt70,tw70,rt80,tw80,rt90,tw90,rt95,tw95,rt100,tw100,"
    "unresolved_cost_share,clone_overlap,n_shared_tokens,share_of_own_tokens,"
    "median_lead_s,same_second_share,hours_since_last,n_token_pos_14,wr_last14"
)


def _row(addr, source="lane_a", rt80=100, tw80=85, **kw):
    vals = {
        "wallet": addr, "source": source, "is_seed": "false", "days_active": 25,
        "n_txs": 900, "n_fills": 1800, "n_tokens": 120, "n_to": 3,
        "swap_share": 0.01, "med_buy_usd": 70, "usdg_share": 0.7,
        "weth_share": 0.2, "native_share": 0.1, "other_share": 0.0,
        "routed_share": 0.0,
        "n_sessions": 140, "n_resolved": 120, "n_wins": 100,
        "wr_session": 0.833, "med_hold_s": 900, "med_hold_win_s": 700,
        "med_hold_loss_s": 1200, "pct_le_60s": 0.05, "pct_le_300s": 0.2,
        "mixed_quote_share": 0.02, "session_pnl_usd": 5000,
        "n_token_pos": 130, "rt70": rt80 + 5, "tw70": tw80 + 3,
        "rt80": rt80, "tw80": tw80, "rt90": rt80 - 5, "tw90": tw80 - 4,
        "rt95": rt80 - 10, "tw95": tw80 - 8, "rt100": rt80 - 20,
        "tw100": tw80 - 15, "unresolved_cost_share": 0.1, "clone_overlap": 0,
        "n_shared_tokens": 0, "share_of_own_tokens": 0.0,
        "median_lead_s": "", "same_second_share": "",
        "hours_since_last": 12, "n_token_pos_14": 80, "wr_last14": 0.70,
    }
    vals.update(kw)
    return ",".join(str(vals[c]) for c in HEADER.split(","))


def _csv(tmp, rows):
    p = Path(tmp) / "v2_features.csv"
    p.write_text(HEADER + "\n" + "\n".join(rows) + "\n")
    return str(p)


def _label(wr30):
    return {"wr30": wr30, "profit30_usd": 100, "n_sessions": 30}


def _flat_rate(rate_tw=50, rt=100, **extra):
    """Same resolved count and win count at every threshold."""
    out = {}
    for t in (70, 80, 90, 95, 100):
        out[f"rt{t}"] = rt
        out[f"tw{t}"] = rate_tw
    out.update(extra)
    return out


def test_load_features_coerces_numbers_and_blanks(tmp):
    path = _csv(tmp, [_row("0xaaa1")])
    rows = rank.load_features(path)
    assert len(rows) == 1
    r = rows[0]
    assert r["wallet"] == "0xaaa1"
    assert r["rt80"] == 100.0
    assert r["days_active"] == 25.0
    # Lane A rows have no co-trade columns; blanks must become None, not 0.0,
    # so "did not co-trade" is distinguishable from "lead time of zero".
    assert r["median_lead_s"] is None
    assert r["is_seed"] is False


def test_load_features_tolerates_an_unknown_column(tmp):
    path = Path(tmp) / "v2_features.csv"
    path.write_text(HEADER + ",mystery\n" + _row("0xaaa1") + ",surprise\n")
    rows = rank.load_features(str(path))
    assert rows[0]["wallet"] == "0xaaa1"
    assert rows[0]["rt80"] == 100.0
    assert rows[0]["mystery"] == "surprise"


def test_wr_at_reads_the_requested_threshold(tmp):
    rows = rank.load_features(_csv(tmp, [_row("0xaaa1", rt80=50, tw80=40)]))
    assert rank.wr_at(rows[0], 80) == (40.0, 50.0)
    assert rank.wr_at(rows[0], 90) == (36.0, 45.0)


def test_wr_at_raises_on_missing_column_but_allows_zero():
    try:
        rank.wr_at({"tw80": 4.0}, 80)
    except KeyError:
        pass
    else:
        raise AssertionError("missing rt80 must raise KeyError, not default to 0")
    try:
        rank.wr_at({"rt80": 4.0}, 80)
    except KeyError:
        pass
    else:
        raise AssertionError("missing tw80 must raise KeyError, not default to 0")
    assert rank.wr_at({"tw80": 0.0, "rt80": 0.0}, 80) == (0.0, 0.0)


def test_wr_at_rejects_wins_exceeding_resolved():
    try:
        rank.wr_at({"wallet": "0xdead", "tw80": 106.0, "rt80": 100.0}, 80)
    except ValueError as e:
        msg = str(e)
        assert "0xdead" in msg
        assert "tw80" in msg
        assert "rt80" in msg
    else:
        raise AssertionError("tw80 > rt80 must raise, not return a rate above 1")
    try:
        rank.wr_at({"wallet": "0xbeef", "tw80": 1.0, "rt80": -4.0}, 80)
    except ValueError as e:
        msg = str(e)
        assert "0xbeef" in msg
        assert "rt80" in msg
    else:
        raise AssertionError("negative rt80 must raise before wr_lower_bound")


def test_wr_at_rejects_blank_rt_from_csv(tmp):
    cols = HEADER.split(",")
    parts = _row("0xcafe", rt80=100, tw80=0).split(",")
    parts[cols.index("rt80")] = ""
    path = _csv(tmp, [",".join(parts)])
    row = rank.load_features(path)[0]
    assert row["rt80"] is None
    try:
        rank.wr_at(row, 80)
    except ValueError as e:
        assert "0xcafe" in str(e) and "rt80" in str(e)
    else:
        raise AssertionError("blank rt80 from CSV must raise at wr_at")


def test_wr_at_rejects_blank_counts_as_malformed():
    # SQL COALESCE's tw/rt; a blank is a broken export, not a zero sample.
    # load_features keeps the blank as None; wr_at must not collapse it to 0.
    # tw=0 so a `float(x or 0.0)` revert returns (0, 0) — a legitimate
    # empty sample — and is not rescued by the tw<=rt bounds check.
    row = {"wallet": "0xcafe", "tw80": 0.0, "rt80": None}
    assert row["rt80"] is None
    try:
        rank.wr_at(row, 80)
    except ValueError as e:
        msg = str(e)
        assert "0xcafe" in msg
        assert "rt80" in msg
    else:
        raise AssertionError("blank rt80 must raise, not become a zero sample")
    try:
        rank.wr_at({"wallet": "0xcafe", "tw80": None, "rt80": 0.0}, 80)
    except ValueError as e:
        assert "tw80" in str(e)
    else:
        raise AssertionError("blank tw80 must raise, not become a zero sample")


def test_load_labels_dedupes_and_lowercases(tmp):
    a = Path(tmp) / "a.json"
    b = Path(tmp) / "b.json"
    a.write_text(json.dumps([
        {"addr": "0xAAA1", "wr30": 0.9, "profit30_usd": 100, "n_sessions": 30}
    ]))
    b.write_text(json.dumps([
        {"addr": "0xaaa1", "wr30": 0.1, "profit30_usd": -5, "n_sessions": 2},
        {"addr": "0xbbb2", "wr30": 0.5, "profit30_usd": 10, "n_sessions": 20},
    ]))
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        labels = rank.load_labels([str(a), str(b)])
    assert buf.getvalue() == ""
    assert set(labels) == {"0xaaa1", "0xbbb2"}
    # First file wins on a collision.
    assert labels["0xaaa1"]["wr30"] == 0.9


def test_load_labels_skips_missing_wr30_and_counts_them(tmp):
    p = Path(tmp) / "labels.json"
    p.write_text(json.dumps([
        {"addr": "0xaaa1", "profit30_usd": 10, "n_sessions": 4},
        {"addr": "0xbbb2", "wr30": None, "profit30_usd": 10, "n_sessions": 4},
        {"addr": "0xccc3", "wr30": 0.0, "profit30_usd": 10, "n_sessions": 4},
        {"addr": "0xddd4", "wr30": 0.9, "profit30_usd": 10, "n_sessions": 4},
    ]))
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        labels = rank.load_labels([str(p)])
    assert set(labels) == {"0xccc3", "0xddd4"}
    assert labels["0xccc3"]["wr30"] == 0.0
    assert labels["0xddd4"]["wr30"] == 0.9
    assert rank._LABELS_SKIPPED_WR30 == 2
    logged = buf.getvalue()
    assert "wr30" in logged
    assert "skipped" in logged
    assert "2" in logged


def test_load_labels_does_not_log_when_nothing_is_skipped(tmp):
    p = Path(tmp) / "labels.json"
    p.write_text(json.dumps([
        {"addr": "0xaaa1", "wr30": 0.9, "profit30_usd": 10, "n_sessions": 4},
    ]))
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        rank.load_labels([str(p)])
    assert buf.getvalue() == ""


def test_calibrate_sweeps_every_threshold_and_scorer(tmp):
    # Twenty wallets (clear of MIN_INTERSECTION=8). Dune WR and GMGN wr30
    # agree in rank order, so Spearman must be strongly positive and the
    # top slice must be all hits.
    rows, labels = [], {}
    for i in range(20):
        addr = f"0xw{i:039x}"
        rows.append(_row(addr, rt80=100, tw80=50 + 2 * i))
        labels[addr] = _label(0.40 + 0.025 * i)
    path = _csv(tmp, rows)
    out = rank.calibrate(rank.load_features(path), labels, k=4)

    assert out["n_matched"] == 20
    assert out["n_hits"] == 4
    assert out["base_rate"] > 0
    assert out["n_intersection"] == 20
    assert out["n_intersection"] - rank.MIN_INTERSECTION >= 8
    assert out["calibration"] == "ok"
    for t in rank.THRESHOLDS:
        assert str(t) in out["threshold_sweep"]
        row = out["threshold_sweep"][str(t)]
        assert row["n_min_resolved"] == 20
        assert "mean_abs_gap" in row
        assert "selection_spearman" in row
        assert row["spearman"] is not None
    assert out["threshold_sweep"]["80"]["spearman"] > 0.9
    assert set(out["scorer_sweep"]) == {"raw", "shrunk", "lower_bound"}
    assert out["best_threshold"] in rank.THRESHOLDS
    assert out["best_scorer"] in ("raw", "shrunk", "lower_bound")
    # Uniform fallback is prior_k = 2.0. This fixture is dispersed enough
    # to moment-match; the real labeled population is ~6.2.
    assert out["prior_k"] > 3.0
    assert out["prior_a"] > 0
    assert out["prior_b"] > 0
    for kind in ("raw", "shrunk", "lower_bound"):
        sweep = out["scorer_sweep"][kind]
        assert sweep["k"] == 4
        assert sweep["precision_at_k"] == 1.0
        assert sweep["lift_vs_base"] > 1.0


def test_calibrate_reports_zero_spearman_when_dune_is_uninformative(tmp):
    # Identical Dune WR, varying GMGN. Spearman is the defined 0.0, not
    # the undefined None. Hits are first in input order so top-k lift
    # is real: this isolates the Spearman gate from the lift gate.
    rows, labels = [], {}
    for i in range(20):
        addr = f"0xz{i:039x}"
        rows.append(_row(addr, rt80=100, tw80=60))
        labels[addr] = _label(0.95 - 0.03 * i)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=4)
    assert out["threshold_sweep"]["80"]["spearman"] == 0.0
    assert out["n_hits"] >= 4
    assert out["scorer_sweep"]["raw"]["lift_vs_base"] > 1.0
    assert out["n_intersection"] >= rank.MIN_INTERSECTION + 8
    assert out["calibration"] == "weak"
    assert "best_threshold" in out
    assert "best_scorer" in out


def test_calibrate_backwards_ranking_is_weak(tmp):
    # Dune WR ascending, wr30 descending: Spearman is exactly -1.0.
    # Hits sit at the bottom of the Dune ranking, so top-k precision is 0.
    rows, labels = [], {}
    for i in range(20):
        addr = f"0xb{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=20 + 3 * i, rt=100)))
        labels[addr] = _label(0.95 - 0.04 * i)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=4)
    assert out["n_intersection"] == 20
    assert out["threshold_sweep"]["80"]["spearman"] == -1.0
    assert out["threshold_sweep"]["80"]["selection_spearman"] == -1.0
    assert out["n_hits"] == 4
    assert out["scorer_sweep"]["raw"]["precision_at_k"] == 0.0
    assert out["scorer_sweep"]["raw"]["lift_vs_base"] == 0.0
    assert out["calibration"] == "weak"
    assert out["best_threshold"] in rank.THRESHOLDS
    assert out["best_scorer"] in rank.SCORERS


def test_calibrate_no_hits_is_weak(tmp):
    # No wallet clears HIT_WR. Ranking can still be perfect; there is
    # nothing to lift. best_scorer is then SCORERS order among ties.
    rows, labels = [], {}
    for i in range(20):
        addr = f"0xn{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=20 + 3 * i, rt=100)))
        labels[addr] = _label(0.10 + 0.03 * i)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=4)
    assert out["n_hits"] == 0
    assert out["base_rate"] == 0.0
    assert max(labels[a]["wr30"] for a in labels) < rank.HIT_WR
    assert out["threshold_sweep"]["80"]["spearman"] == 1.0
    for kind in rank.SCORERS:
        assert out["scorer_sweep"][kind]["precision_at_k"] == 0.0
        assert out["scorer_sweep"][kind]["lift_vs_base"] is None
    assert out["best_scorer"] == "raw"
    assert out["calibration"] == "weak"
    assert out["best_threshold"] in rank.THRESHOLDS


def test_calibrate_ignores_unmatched_wallets(tmp):
    rows = [_row("0xaaa1"), _row("0xccc3")]
    labels = {"0xaaa1": _label(0.9)}
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels)
    assert out["n_matched"] == 1


def test_calibrate_unknown_when_nothing_matches(tmp):
    rows = [_row("0xaaa1")]
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), {})
    assert out["n_matched"] == 0
    assert out["n_hits"] == 0
    assert out["calibration"] == "unknown"
    assert "best_threshold" not in out
    assert "best_scorer" not in out
    assert "n_intersection" not in out
    assert "prior_a" in out
    assert "prior_b" in out
    assert "prior_k" in out


def test_calibrate_does_not_select_a_thin_coverage_threshold(tmp):
    # Empty samples are not scored as 0% WR. Ten low-wr30 wallets have
    # no sample at full close; ten high-wr30 wallets share one measured
    # rate. Scoring the missing samples as 0% WR made t=100 look ranked.
    flat = dict(rt70=100, tw70=50, rt80=100, tw80=50,
                rt90=100, tw90=50, rt95=100, tw95=50)
    rows, labels = [], {}
    for i in range(10):
        low = f"0xl{i:039x}"
        high = f"0xh{i:039x}"
        rows.append(_row(low, **flat, rt100=0, tw100=0))
        rows.append(_row(high, **flat, rt100=100, tw100=50))
        labels[low] = _label(0.1)
        labels[high] = _label(0.9)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels)
    sweep = out["threshold_sweep"]
    assert sweep["80"]["n_min_resolved"] == 20
    assert abs(sweep["80"]["spearman"]) < 1e-9
    assert abs(sweep["80"]["mean_abs_gap"] - 0.4) < 1e-9
    assert sweep["100"]["n_min_resolved"] == 10
    # Only the ten measured wallets enter the gap; |0.5 - 0.9| = 0.4,
    # not the artifact's 0.25 that averaged |0 - 0.1| over empty samples.
    assert abs(sweep["100"]["mean_abs_gap"] - 0.4) < 1e-9
    assert abs(sweep["100"]["spearman"]) < 1e-9
    assert out["n_intersection"] == 10
    assert sweep["100"]["selection_spearman"] == 0.0
    assert out["best_threshold"] != 100
    assert out["best_threshold"] in (70, 80, 90, 95)
    assert not hasattr(rank, "MIN_THRESHOLD_COVERAGE")


def test_calibrate_thin_own_set_does_not_win_the_intersection(tmp):
    # Reviewer fixture: t=95 own-set looks perfect because it drops the
    # four lowest wr30 (the four inversions). t=70 on all 20 is worse.
    # On the 16-wallet intersection both thresholds are perfectly ranked,
    # so the thin own-set no longer uniquely wins. 16 vs MIN_INTERSECTION
    # is +8 of margin.
    rows, labels = [], {}
    for i in range(4):
        addr = f"0xs{i:039x}"
        rows.append(_row(
            addr,
            rt70=80, tw70=76 - 4 * i,
            rt80=80, tw80=76 - 4 * i,
            rt90=80, tw90=76 - 4 * i,
            rt95=0, tw95=0,
            rt100=0, tw100=0,
        ))
        labels[addr] = _label(0.05 + 0.03 * i)
    for i in range(16):
        addr = f"0xc{i:039x}"
        tw = 20 + 3 * i
        rows.append(_row(
            addr,
            rt70=80, tw70=tw, rt80=80, tw80=tw,
            rt90=80, tw90=tw, rt95=80, tw95=tw,
            rt100=80, tw100=tw,
        ))
        labels[addr] = _label(0.25 + 0.04 * i)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=4)
    sweep = out["threshold_sweep"]
    assert sweep["95"]["n_min_resolved"] == 16
    assert sweep["70"]["n_min_resolved"] == 20
    assert sweep["95"]["spearman"] == 1.0
    assert sweep["70"]["spearman"] < sweep["95"]["spearman"]
    assert out["n_intersection"] == 16
    assert out["n_intersection"] - rank.MIN_INTERSECTION >= 8
    assert sweep["70"]["selection_spearman"] == 1.0
    assert sweep["95"]["selection_spearman"] == 1.0
    assert out["best_threshold"] == 70


def test_calibrate_selects_a_thin_threshold_that_wins_on_the_intersection(tmp):
    # Reviewer fixture: t=100 is the only threshold with a real ranking,
    # measured on a thinner set. The old coverage floor suppressed it
    # and picked t=70 at Spearman 0.0. Intersection comparison keeps it.
    # 16 comparable wallets vs MIN_INTERSECTION is +8 of margin.
    rows, labels = [], {}
    for i in range(14):
        addr = f"0xo{i:039x}"
        rows.append(_row(
            addr,
            rt70=80, tw70=40, rt80=80, tw80=40,
            rt90=80, tw90=40, rt95=80, tw95=40,
            rt100=0, tw100=0,
        ))
        labels[addr] = _label(0.10 + 0.02 * i)
    for i in range(16):
        addr = f"0xg{i:039x}"
        rows.append(_row(
            addr,
            rt70=80, tw70=40, rt80=80, tw80=40,
            rt90=80, tw90=40, rt95=80, tw95=40,
            rt100=80, tw100=20 + 4 * i,
        ))
        labels[addr] = _label(0.20 + 0.05 * i)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=4)
    sweep = out["threshold_sweep"]
    assert sweep["70"]["n_min_resolved"] == 30
    assert sweep["100"]["n_min_resolved"] == 16
    assert sweep["70"]["spearman"] == 0.0
    assert sweep["100"]["spearman"] == 1.0
    assert out["n_intersection"] == 16
    assert out["n_intersection"] - rank.MIN_INTERSECTION >= 8
    assert sweep["70"]["selection_spearman"] == 0.0
    assert sweep["100"]["selection_spearman"] == 1.0
    assert out["best_threshold"] == 100
    assert out["calibration"] == "ok"


def test_calibrate_small_intersection_is_weak(tmp):
    # Perfect ranking, real lift — but only four comparable wallets.
    # A Spearman on a handful is not evidence for a GMGN spend.
    rows, labels = [], {}
    for i in range(4):
        addr = f"0xm{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=20 + 10 * i, rt=80)))
        labels[addr] = _label(0.20 + 0.25 * i)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=2)
    assert out["n_intersection"] == 4
    assert out["n_intersection"] < rank.MIN_INTERSECTION
    assert rank.MIN_INTERSECTION - out["n_intersection"] >= 4
    assert out["threshold_sweep"]["80"]["spearman"] == 1.0
    assert out["scorer_sweep"]["raw"]["lift_vs_base"] > 1.0
    assert out["calibration"] == "weak"
    assert out["best_threshold"] in rank.THRESHOLDS
    assert out["best_scorer"] in rank.SCORERS


def test_calibrate_spearman_is_none_below_three_pairs(tmp):
    rows, labels = [], {}
    for i in range(2):
        addr = f"0xp{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=40 + 20 * i, rt=80)))
        labels[addr] = _label(0.2 + 0.6 * i)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=1)
    for t in rank.THRESHOLDS:
        row = out["threshold_sweep"][str(t)]
        assert row["spearman"] is None
        assert row["selection_spearman"] is None
        assert row["n_min_resolved"] == 2
        assert row["mean_abs_gap"] is not None
    assert out["n_intersection"] == 2
    assert out["calibration"] == "weak"


def test_calibrate_shrunk_and_lower_bound_beat_raw_on_small_samples(tmp):
    # Four 3-of-3 decoys (raw 100%, not hits), eight deep 85% hits, twelve
    # deep 40% fillers. Intersection is the 20 deep wallets (the decoys
    # sit at n=3). k=5 is smaller than n, so top-k is a real slice.
    # Raw puts the decoys first; shrunk / lower_bound must not.
    deep_hit = dict(rt70=100, tw70=85, rt80=100, tw80=85,
                    rt90=100, tw90=85, rt95=100, tw95=85,
                    rt100=100, tw100=85)
    deep_fill = dict(rt70=50, tw70=20, rt80=50, tw80=20,
                     rt90=50, tw90=20, rt95=50, tw95=20,
                     rt100=50, tw100=20)
    thin = dict(rt70=3, tw70=3, rt80=3, tw80=3,
                rt90=3, tw90=3, rt95=3, tw95=3,
                rt100=3, tw100=3)
    rows, labels = [], {}
    for i in range(4):
        addr = f"0xd{i:039x}"
        rows.append(_row(addr, **thin))
        labels[addr] = _label(0.20)
    for i in range(8):
        addr = f"0xg{i:039x}"
        rows.append(_row(addr, **deep_hit))
        labels[addr] = _label(0.90)
    for i in range(12):
        addr = f"0xf{i:039x}"
        rows.append(_row(addr, **deep_fill))
        labels[addr] = _label(0.30)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=5)
    raw = out["scorer_sweep"]["raw"]
    shrunk = out["scorer_sweep"]["shrunk"]
    lower = out["scorer_sweep"]["lower_bound"]
    assert raw["k"] == shrunk["k"] == lower["k"] == 5
    assert out["n_hits"] == 8
    assert out["base_rate"] == 0.3333
    assert out["n_intersection"] == 20
    assert out["n_intersection"] - rank.MIN_INTERSECTION >= 8
    assert shrunk["precision_at_k"] > raw["precision_at_k"]
    assert lower["precision_at_k"] > raw["precision_at_k"]
    assert shrunk["precision_at_k"] > out["base_rate"]
    assert lower["precision_at_k"] > out["base_rate"]
    assert shrunk["lift_vs_base"] > 1.0
    assert lower["lift_vs_base"] > 1.0
    assert raw["lift_vs_base"] is not None
    assert out["prior_k"] > 3.0
    assert out["prior_a"] > 0 and out["prior_b"] > 0
    assert out["calibration"] == "ok"


def test_calibrate_winning_threshold_own_set_backwards_is_weak(tmp):
    # Ten deep, correctly-ranked hits form the intersection (sel=1.0).
    # Eighty shallower wallets qualify only at t=70, with Dune WR
    # inverted against wr30 — the small-sample-fluke tail Task 5 will
    # rank. Lift is real (top-10 are the ten hits) so the only rotten
    # number is the winning threshold's own-set Spearman.
    rows, labels = [], {}
    for i in range(10):
        addr = f"0xh{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=85 + i, rt=100)))
        labels[addr] = _label(0.80 + 0.02 * i)
    for i in range(80):
        addr = f"0xt{i:039x}"
        rows.append(_row(
            addr,
            rt70=100, tw70=5 + i,
            rt80=20, tw80=10,
            rt90=15, tw90=7,
            rt95=10, tw95=4,
            rt100=5, tw100=2,
        ))
        labels[addr] = _label(0.70 - 0.007 * i)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=10)
    sweep70 = out["threshold_sweep"]["70"]
    assert out["n_matched"] == 90
    assert out["n_intersection"] == 10
    assert out["n_hits"] == 10
    assert out["best_threshold"] == 70
    assert sweep70["n_min_resolved"] == 90
    assert sweep70["selection_spearman"] == 1.0
    assert sweep70["spearman"] == -0.4046
    assert out["scorer_sweep"]["raw"]["lift_vs_base"] == 9.0
    assert out["calibration"] == "weak"


def test_calibrate_whole_population_topk_lift_is_exactly_one(tmp):
    # k >= n_matched: every scorer's top-k is the whole population, so
    # precision equals base_rate and every lift is exactly 1.0. Ranking
    # is perfect and the intersection is large — "weak" solely because
    # of the lift <= 1.0 clause.
    rows, labels = [], {}
    for i in range(20):
        addr = f"0xk{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=20 + 3 * i, rt=100)))
        labels[addr] = _label(0.40 + 0.025 * i)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=300)
    assert out["n_matched"] == 20
    assert out["n_intersection"] == 20
    assert out["n_hits"] > 0
    assert out["base_rate"] > 0
    assert out["threshold_sweep"]["80"]["spearman"] == 1.0
    assert out["threshold_sweep"]["80"]["selection_spearman"] == 1.0
    for kind in rank.SCORERS:
        assert out["scorer_sweep"][kind]["k"] == 20
        assert out["scorer_sweep"][kind]["precision_at_k"] == out["base_rate"]
        assert out["scorer_sweep"][kind]["lift_vs_base"] == 1.0
    assert out["calibration"] == "weak"
    assert "best_threshold" in out


def test_calibrate_thin_threshold_loses_strictly_on_the_intersection(tmp):
    # Same shape as the flagship anti-artifact test (4 dropped wallets
    # make t=95 thin) but t=95 is 0.9765 on the 16-wallet intersection
    # while t=70 is 1.0. 80/90/100 are also strictly below 1.0, so
    # reversing THRESHOLDS still picks 70.
    tw70 = [20 + 3 * i for i in range(16)]
    tw95 = tw70[:]
    tw95[0], tw95[2] = tw95[2], tw95[0]
    tw95[8], tw95[10] = tw95[10], tw95[8]
    tw_mid = tw70[:]
    tw_mid[0], tw_mid[1] = tw_mid[1], tw_mid[0]
    rows, labels = [], {}
    for i in range(4):
        addr = f"0xs{i:039x}"
        rows.append(_row(
            addr,
            rt70=80, tw70=76 - 4 * i,
            rt80=80, tw80=76 - 4 * i,
            rt90=80, tw90=76 - 4 * i,
            rt95=0, tw95=0,
            rt100=0, tw100=0,
        ))
        labels[addr] = _label(0.05 + 0.03 * i)
    for i in range(16):
        addr = f"0xc{i:039x}"
        rows.append(_row(
            addr,
            rt70=80, tw70=tw70[i],
            rt80=80, tw80=tw_mid[i],
            rt90=80, tw90=tw_mid[i],
            rt95=80, tw95=tw95[i],
            rt100=80, tw100=tw_mid[i],
        ))
        labels[addr] = _label(0.25 + 0.04 * i)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=2)
    sweep = out["threshold_sweep"]
    assert sweep["95"]["n_min_resolved"] == 16
    assert sweep["70"]["n_min_resolved"] == 20
    assert out["n_intersection"] == 16
    assert sweep["70"]["selection_spearman"] == 1.0
    assert sweep["95"]["selection_spearman"] == 0.9765
    assert sweep["95"]["selection_spearman"] < sweep["70"]["selection_spearman"]
    for t in (80, 90, 100):
        assert sweep[str(t)]["selection_spearman"] < 1.0
    assert out["best_threshold"] == 70


def test_calibrate_intersection_floor_is_eight(tmp):
    # Boundary of n_inter < MIN_INTERSECTION. Both populations are
    # perfectly ranked with real lift, so the label difference is the
    # floor alone. 7 is 1 below; 8 is exactly at the floor and must
    # still clear the significance bar (rho = 1.0 vs ≈ 0.62).
    def build(n, prefix):
        rows, labels = [], {}
        for i in range(n):
            addr = f"{prefix}{i:039x}"
            rows.append(_row(addr, **_flat_rate(rate_tw=10 + 10 * i, rt=80)))
            labels[addr] = _label(0.55 + 0.05 * i)
        return rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=2)

    out7 = build(7, "0x7")
    out8 = build(8, "0x8")
    assert out7["n_intersection"] == 7
    assert out7["n_intersection"] < rank.MIN_INTERSECTION
    assert out7["threshold_sweep"]["80"]["spearman"] == 1.0
    assert out7["scorer_sweep"]["raw"]["lift_vs_base"] > 1.0
    assert out7["calibration"] == "weak"
    assert out8["n_intersection"] == 8
    assert out8["n_intersection"] == rank.MIN_INTERSECTION
    assert out8["threshold_sweep"]["80"]["spearman"] == 1.0
    assert out8["scorer_sweep"]["raw"]["lift_vs_base"] > 1.0
    bar8 = rank.SPEARMAN_Z_05 / (8 - 1) ** 0.5
    assert rank.SPEARMAN_Z_05 == 1.645
    assert out8["threshold_sweep"]["80"]["selection_spearman"] >= bar8
    assert out8["calibration"] == "ok"


def test_calibrate_winning_threshold_own_set_below_bar_is_weak(tmp):
    # Selection-set Spearman is 1.0 (clears the bar). Own-set Spearman
    # is a small positive on the 10-hit head plus a 30-wallet inverted
    # shallow tail — above 0, below 1.645/sqrt(n_own - 1). A sign test
    # on the own set would still say "ok".
    rows, labels = [], {}
    for i in range(10):
        addr = f"0xh{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=85 + i, rt=100)))
        labels[addr] = _label(0.80 + 0.02 * i)
    for i in range(30):
        addr = f"0xu{i:039x}"
        rows.append(_row(
            addr,
            rt70=100, tw70=5 + i,
            rt80=20, tw80=10,
            rt90=15, tw90=7,
            rt95=10, tw95=4,
            rt100=5, tw100=2,
        ))
        labels[addr] = _label(0.70 - 0.015 * i)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=10)
    sweep70 = out["threshold_sweep"]["70"]
    n_own = sweep70["n_min_resolved"]
    own_bar = rank.SPEARMAN_Z_05 / (n_own - 1) ** 0.5
    sel_bar = rank.SPEARMAN_Z_05 / (out["n_intersection"] - 1) ** 0.5
    assert out["best_threshold"] == 70
    assert out["n_intersection"] == 10
    assert n_own == 40
    assert sweep70["selection_spearman"] == 1.0
    assert sweep70["selection_spearman"] >= sel_bar
    assert 0 < sweep70["spearman"] < own_bar
    assert own_bar - sweep70["spearman"] > 0.08
    assert out["scorer_sweep"]["raw"]["lift_vs_base"] > 1.0
    assert out["calibration"] == "weak"


def test_calibrate_anecdotal_positive_spearman_is_weak(tmp):
    # Intersection rho is 0 < rho < 1.645/sqrt(n_inter - 1). A flat
    # sign test would call this "ok"; the one-sided 5% bar does not.
    # Reverse the first 15 wr30 values of an otherwise increasing
    # 20-wallet book: sel ≈ 0.16 vs bar ≈ 0.38. Twenty extra wallets
    # qualify only at t=70 and are perfectly ranked, so the own-set
    # bar is cleared and "weak" is solely the selection-set bar. The
    # last five intersection wallets stay hits at the top of the Dune
    # order, so lift is real.
    wr30 = [0.20 + 0.04 * i for i in range(20)]
    wr30 = wr30[:15][::-1] + wr30[15:]
    rows, labels = [], {}
    for i in range(20):
        addr = f"0xq{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=20 + 3 * i, rt=100)))
        labels[addr] = _label(wr30[i])
    for i in range(20):
        addr = f"0xe{i:039x}"
        rows.append(_row(
            addr,
            rt70=100, tw70=5 + i,
            rt80=20, tw80=10,
            rt90=15, tw90=7,
            rt95=10, tw95=4,
            rt100=5, tw100=2,
        ))
        labels[addr] = _label(0.10 + 0.005 * i)
    out = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=5)
    assert out["best_threshold"] == 70
    win = out["threshold_sweep"]["70"]
    sel = win["selection_spearman"]
    own = win["spearman"]
    z = rank.SPEARMAN_Z_05
    sel_bar = z / (out["n_intersection"] - 1) ** 0.5
    own_bar = z / (win["n_min_resolved"] - 1) ** 0.5
    assert z == 1.645
    assert out["n_intersection"] == 20
    assert win["n_min_resolved"] == 40
    assert out["n_hits"] == 5
    assert sel == 0.1579
    assert 0 < sel < sel_bar
    assert sel_bar - sel > 0.15
    assert own >= own_bar
    assert out["scorer_sweep"]["raw"]["lift_vs_base"] > 1.0
    assert out["calibration"] == "weak"


def test_calibrate_does_not_mutate_input_rows(tmp):
    rows = rank.load_features(_csv(tmp, [_row("0xaaa1"), _row("0xbbb2")]))
    labels = {"0xaaa1": _label(0.9), "0xbbb2": _label(0.2)}
    before = [dict(r) for r in rows]
    rank.calibrate(rows, labels, k=1)
    assert rows == before
    for r in rows:
        assert "_s" not in r


def _cal(**kw):
    out = {
        "best_threshold": 80,
        "best_scorer": "lower_bound",
        "prior_a": 2.65,
        "prior_b": 3.55,
    }
    out.update(kw)
    return out


def _empty_meta():
    return {
        "n_picked": 0, "n_top": 0, "n_controls": 0,
        "n_railed_out": 0, "n_rows": 0, "by_source": {},
    }


def test_select_keeps_top_n_by_score_and_applies_the_sample_rail(tmp):
    rows = [_row(f"0xw{i:039x}", rt80=100, tw80=40 + i) for i in range(10)]
    # Well below MIN_RESOLVED_TOKENS=40. 9 and 20 leave margin; sitting
    # on the floor would die with a KeyError if the rail drifted.
    rows.append(_row("0xthin1", rt80=9, tw80=9))
    rows.append(_row("0xthin2", rt80=20, tw80=20))
    parsed = rank.load_features(_csv(tmp, rows))
    picked, meta = rank.select(parsed, _cal(), top=3, controls=0)
    addrs = [r["wallet"] for r in picked]
    assert "0xthin1" not in addrs and "0xthin2" not in addrs
    assert len(picked) == 3
    assert addrs[0] == f"0xw{9:039x}"
    assert meta["n_railed_out"] == 2


def test_select_adds_reproducible_controls_outside_the_top(tmp):
    rows = [_row(f"0xw{i:039x}", rt80=100, tw80=30 + i) for i in range(40)]
    parsed = rank.load_features(_csv(tmp, rows))
    # Distinct scores: shuffle would not change the top even without a
    # wallet tie-break. Re-reading the same CSV would pass a broken
    # property. Shuffle two copies so the draw is proven independent of
    # export row order.
    a = list(parsed)
    b = list(parsed)
    random.Random(1).shuffle(a)
    random.Random(2).shuffle(b)
    picked_a, meta_a = rank.select(a, _cal(), top=5, controls=7)
    picked_b, _ = rank.select(b, _cal(), top=5, controls=7)
    assert meta_a["n_top"] == 5 and meta_a["n_controls"] == 7
    assert len(picked_a) == 12
    assert sum(1 for r in picked_a if r["is_control"]) == 7
    assert len({r["wallet"] for r in picked_a}) == 12
    assert [r["wallet"] for r in picked_a] == [r["wallet"] for r in picked_b]


def test_select_tie_breaks_on_wallet_under_shuffled_input(tmp):
    # Equal scores: without a wallet tie-break, `rest` (and the control
    # draw) follows input order and a fixed CONTROL_SEED is not enough.
    rows = [_row(f"0xw{i:039x}", rt80=80, tw80=40) for i in range(10)]
    parsed = rank.load_features(_csv(tmp, rows))
    a = list(parsed)
    b = list(parsed)
    random.Random(3).shuffle(a)
    random.Random(4).shuffle(b)
    picked_a, _ = rank.select(a, _cal(), top=3, controls=4)
    picked_b, _ = rank.select(b, _cal(), top=3, controls=4)
    assert [r["wallet"] for r in picked_a] == [r["wallet"] for r in picked_b]
    expected_top = sorted(r["wallet"] for r in parsed)[:3]
    assert [r["wallet"] for r in picked_a if not r["is_control"]] == expected_top


def test_select_always_includes_the_seed_for_style_and_clone_math(tmp):
    rows = [_row(f"0xw{i:039x}", rt80=100, tw80=90) for i in range(5)]
    rows.append(_row(rank.SEED.lower(), rt80=100, tw80=10, is_seed="true"))
    parsed = rank.load_features(_csv(tmp, rows))
    picked, _ = rank.select(parsed, _cal(), top=2, controls=0)
    assert rank.SEED.lower() in {r["wallet"] for r in picked}


def test_select_keeps_a_thin_seed_past_the_sample_rail(tmp):
    rows = [_row(f"0xw{i:039x}", rt80=100, tw80=90) for i in range(5)]
    # 10 vs MIN_RESOLVED_TOKENS=40: 30 below the rail, not on it.
    rows.append(_row(rank.SEED.lower(), rt80=10, tw80=8, is_seed="true"))
    parsed = rank.load_features(_csv(tmp, rows))
    picked, meta = rank.select(parsed, _cal(), top=2, controls=0)
    assert rank.SEED.lower() in {r["wallet"] for r in picked}
    assert meta["n_railed_out"] == 0


def test_select_does_not_mutate_input_rows(tmp):
    rows = rank.load_features(_csv(tmp, [_row("0xaaa1"), _row("0xbbb2")]))
    before = [dict(r) for r in rows]
    picked, _ = rank.select(rows, _cal(), top=1, controls=0)
    assert rows == before
    for r in rows:
        assert "score" not in r
        assert "is_control" not in r
        assert "score_wins" not in r
    assert picked[0] is not rows[0]


def test_select_raises_on_missing_calibration_keys(tmp):
    parsed = rank.load_features(_csv(tmp, [_row("0xaaa1", rt80=80, tw80=40)]))
    base = _cal()
    for key in ("best_threshold", "best_scorer", "prior_a", "prior_b"):
        cal = dict(base)
        del cal[key]
        try:
            rank.select(parsed, cal, top=1, controls=0)
        except ValueError as e:
            assert key in str(e)
        else:
            raise AssertionError(f"missing {key} must raise, not default")
        cal = dict(base)
        cal[key] = None
        try:
            rank.select(parsed, cal, top=1, controls=0)
        except ValueError as e:
            assert key in str(e)
        else:
            raise AssertionError(f"None {key} must raise, not default")


def test_wr_at_honest_uses_every_position_as_the_denominator(tmp):
    # Honest mode: a position that never closed is a loss, not a
    # non-event. Denominator is n_token_pos (every wallet-token pair
    # with a priced buy), wins are still tw{t}. The default 130/100/85
    # fixture gives 85/100 resolved but 85/130 honest.
    parsed = rank.load_features(_csv(tmp, [_row("0xaaa1")]))
    assert rank.wr_at(parsed[0], 80) == (85.0, 100.0)
    assert rank.wr_at(parsed[0], 80, honest=True) == (85.0, 130.0)
    # Blank n_token_pos is a malformed export (SQL COALESCE'd), same as rt.
    bad = rank.load_features(_csv(tmp, [_row("0xaaa2", n_token_pos="")]))
    try:
        rank.wr_at(bad[0], 80, honest=True)
    except ValueError as e:
        assert "n_token_pos" in str(e)
    else:
        raise AssertionError("blank n_token_pos must raise in honest mode")
    # Wins above the honest denominator is the same contract violation.
    over = rank.load_features(_csv(tmp, [_row("0xaaa3", n_token_pos=50)]))
    try:
        rank.wr_at(over[0], 80, honest=True)
    except ValueError:
        pass
    else:
        raise AssertionError("tw80 > n_token_pos must raise")


def test_calibrate_honest_flag_threads_through_and_is_recorded(tmp):
    # 20 wallets; resolved WR is flat at 0.85 for all of them, honest WR
    # separates them by n_token_pos. Labels follow honest. In default mode
    # Dune is uninformative (all rates equal); in honest mode it correlates.
    rows, labels = [], {}
    for i in range(20):
        addr = f"0x{i:040x}"
        rows.append(_row(addr, rt80=100, tw80=85, n_token_pos=100 + 10 * i,
                         rt70=100, tw70=85, rt90=100, tw90=85,
                         rt95=100, tw95=85, rt100=100, tw100=85))
        labels[addr] = _label(0.95 - 0.03 * i)
    parsed = rank.load_features(_csv(tmp, rows))
    plain = rank.calibrate(parsed, labels)
    honest = rank.calibrate(parsed, labels, honest=True)
    assert plain["honest"] is False and honest["honest"] is True
    s_plain = plain["threshold_sweep"]["80"]["spearman"]
    s_honest = honest["threshold_sweep"]["80"]["spearman"]
    assert s_plain is None or abs(s_plain) < 1e-9, s_plain
    assert s_honest is not None and s_honest > 0.99, s_honest


def test_select_honest_rails_on_n_token_pos_and_scores_honestly(tmp):
    rows = [_row("0xaaa1", n_token_pos=130), _row("0xaaa2", n_token_pos=30, rt80=25, tw80=24)]
    parsed = rank.load_features(_csv(tmp, rows))
    cal = {"best_threshold": 80, "best_scorer": "raw", "prior_a": 1.0, "prior_b": 1.0}
    picked, meta = rank.select(parsed, cal, top=5, controls=0, honest=True, gates=None)
    assert [r["wallet"] for r in picked] == ["0xaaa1"]
    assert meta["n_railed_out"] == 1
    assert meta["honest"] is True
    assert abs(picked[0]["score"] - 85 / 130) < 1e-9
    assert picked[0]["score_n"] == 130.0


def test_select_shape_gates_drop_non_grinders_and_count_each_gate(tmp):
    g = dict(rank.DEFAULT_GATES)
    rows = [
        _row("0xaaa1"),                                           # passes
        _row("0xaaa2", n_txs=100, days_active=25),                # 4/day, too slow
        _row("0xaaa3", n_txs=5000, days_active=25),               # 200/day, too fast
        _row("0xaaa4", n_tokens=20, days_active=25),              # 0.8 tokens/day
        _row("0xaaa5", med_hold_s=30),                            # scalper
        _row("0xaaa6", med_hold_s=90000),                         # holder
        _row("0xaaa7", pct_le_60s=0.6),                           # sniper share
        _row("0xaaa8", unresolved_cost_share=0.5),                # bag holder
        _row("0xaaa9", mixed_quote_share=0.4),                    # untrustworthy WR
        _row("0xaab0", med_hold_s=""),                            # unknown -> fails
    ]
    parsed = rank.load_features(_csv(tmp, rows))
    cal = {"best_threshold": 80, "best_scorer": "raw", "prior_a": 1.0, "prior_b": 1.0}
    picked, meta = rank.select(parsed, cal, top=20, controls=0, gates=g)
    assert [r["wallet"] for r in picked] == ["0xaaa1"]
    assert meta["n_shape_out"] == 9
    by = meta["shape_out_by_gate"]
    assert by["per_day"] == 2
    assert by["tokens_per_day"] == 1
    assert by["med_hold_s"] == 3            # 30, 90000 and blank
    assert by["pct_le_60s"] == 1
    assert by["unresolved_cost_share"] == 1
    assert by["mixed_quote_share"] == 1
    # gates=None disables shaping entirely
    picked_all, meta_all = rank.select(parsed, cal, top=20, controls=0, gates=None)
    assert len(picked_all) == 10 and meta_all["n_shape_out"] == 0


def test_select_keeps_the_seed_when_it_fails_a_gate_and_says_so(tmp):
    rows = [_row("0xaaa1"), _row(rank.SEED, is_seed="true", unresolved_cost_share=0.9)]
    parsed = rank.load_features(_csv(tmp, rows))
    cal = {"best_threshold": 80, "best_scorer": "raw", "prior_a": 1.0, "prior_b": 1.0}
    picked, meta = rank.select(parsed, cal, top=1, controls=0, gates=dict(rank.DEFAULT_GATES))
    assert any(r.get("is_seed") for r in picked)
    assert meta["seed_failed_gates"] == ["unresolved_cost_share"]
    assert meta["n_shape_out"] == 0


def test_default_gates_admit_the_seed_and_known_good_four():
    # Seed is the standard. 0x80c9faf6 is the A-list wallet the operator
    # called "very good". Defaults that exclude either are wrong.
    # 0x3a1345 is no longer a required admit (seed-speed gates).
    seed = {"n_txs": 4684, "days_active": 49, "n_tokens": 382, "med_hold_s": 3272,
            "pct_le_60s": 0.0197, "pct_le_300s": 0.111, "unresolved_cost_share": 0.0348,
            "mixed_quote_share": 0.0162, "hours_since_last": 2, "n_token_pos_14": 80}
    four = {"n_txs": 1822, "days_active": 56, "n_tokens": 227, "med_hold_s": 5217,
            "pct_le_60s": 0.03, "pct_le_300s": 0.216, "unresolved_cost_share": 0.0807,
            "mixed_quote_share": 0.0106, "hours_since_last": 4, "n_token_pos_14": 40}
    assert rank.gate_failures(seed, rank.DEFAULT_GATES) == []
    assert rank.gate_failures(four, rank.DEFAULT_GATES) == []
    quiet = dict(seed, hours_since_last=200)
    assert "hours_since_last" in rank.gate_failures(quiet, rank.DEFAULT_GATES)
    fast = dict(seed, pct_le_300s=0.50)
    assert "pct_le_300s" in rank.gate_failures(fast, rank.DEFAULT_GATES)


def test_select_recent_scores_wr_last14_not_the_60d_rate(tmp):
    # 60d honest is 85/130; last14 is 0.42 (the A-list 5 lie). --recent
    # must rank on wr_last14 or dumps stay at the top.
    rows = [
        _row("0xaaa1", wr_last14=0.42, n_token_pos_14=80),
        _row("0xaaa2", wr_last14=0.81, n_token_pos_14=90, rt80=50, tw80=20),
    ]
    parsed = rank.load_features(_csv(tmp, rows))
    cal = {"best_threshold": 80, "best_scorer": "raw", "prior_a": 1.0, "prior_b": 1.0}
    picked, meta = rank.select(parsed, cal, top=2, controls=0, recent=True, gates=None)
    assert [r["wallet"] for r in picked] == ["0xaaa2", "0xaaa1"]
    assert abs(picked[0]["score"] - 0.81) < 1e-9
    assert meta["recent"] is True


def test_to_callers_emits_exactly_the_keys_score_py_reads(tmp):
    parsed = rank.load_features(_csv(tmp, [_row("0xaaa1")]))
    for r in parsed:
        r["score"] = 0.7
        r["is_control"] = False
    out = rank.to_callers(parsed)
    c = out["callers"][0]
    for key in ("addr", "days_active", "n", "native_share", "weth_share",
                "usdg_share", "other_share", "is_seed"):
        assert key in c, f"score.py reads {key}"
    assert c["addr"] == "0xaaa1"
    assert c["n"] == 900


def test_to_callers_carries_the_score_py_escape_hatch(tmp):
    parsed = rank.load_features(_csv(tmp, [_row("0xaaa1")]))
    for r in parsed:
        r["score"] = 0.7
        r["is_control"] = False
    out = rank.to_callers(parsed)
    cmd = out["recommended_score_cmd"]
    assert "--max-fund-l1 2" in cmd
    assert "--min-wr30 0.80" in cmd
    assert "score.py" in cmd
    top = None
    parts = cmd.split()
    for i, p in enumerate(parts):
        if p == "--top":
            top = int(parts[i + 1])
    assert top is not None
    assert top >= out["n_callers"]
    # A one-caller fixture makes `top >= n_callers` true even at score.py's
    # default of 60, which silently discards the whole control group. Pin the
    # floor itself, not the relation.
    assert top >= 9999, f"--top {top} lets score.py truncate the shortlist"
    # score.py defaults --min-days to 18 (lane A's floor) and drops lane-C
    # wallets below it without a word. Lane C admits days_active >= 10.
    assert "--min-days 10" in cmd, "lane C and the controls get dropped"


def test_ranked_cols_match_the_export_contract_and_include_bot_signals():
    cols = HEADER.split(",")
    assert len(cols) == 46
    assert cols[14] == "routed_share"
    assert cols[23] == "pct_le_300s"
    assert cols[42] == "same_second_share"
    assert cols[43] == "hours_since_last"
    assert cols[45] == "wr_last14"
    computed = {"is_control", "score", "score_wins", "score_n"}
    header_set = set(cols)
    for name in rank._RANKED_COLS:
        if name not in computed:
            assert name in header_set, name
    assert "same_second_share" in rank._RANKED_COLS
    assert "pct_le_300s" in rank._RANKED_COLS
    # The two new trust signals must be visible in the ranked CSV.
    assert "routed_share" in rank._RANKED_COLS
    assert "n_token_pos" in rank._RANKED_COLS


def test_write_ranked_csv_emits_the_bot_signal_columns(tmp):
    parsed = rank.load_features(_csv(tmp, [
        _row("0xaaa1", pct_le_300s=0.33, same_second_share=0.05),
    ]))
    picked, _ = rank.select(parsed, _cal(), top=1, controls=0)
    path = Path(tmp) / "v2_ranked.csv"
    rank.write_ranked_csv(picked, path)
    text = path.read_text()
    header = text.splitlines()[0].split(",")
    assert "same_second_share" in header
    assert "pct_le_300s" in header
    row = dict(zip(header, text.splitlines()[1].split(",")))
    assert float(row["pct_le_300s"]) == 0.33
    assert float(row["same_second_share"]) == 0.05


def test_report_survives_every_calibration_state_and_prints_the_label(tmp):
    unknown = rank.calibrate(rank.load_features(_csv(tmp, [_row("0xaaa1")])), {})
    assert unknown["calibration"] == "unknown"

    rows, labels = [], {}
    for i in range(2):
        addr = f"0xp{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=40 + 20 * i, rt=80)))
        labels[addr] = _label(0.2 + 0.6 * i)
    none_spear = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=1)
    assert none_spear["threshold_sweep"]["80"]["spearman"] is None
    assert none_spear["threshold_sweep"]["80"]["mean_abs_gap"] is not None

    rows, labels = [], {}
    for i in range(20):
        addr = f"0xw{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=20 + 3 * i, rt=100)))
        labels[addr] = _label(0.40 + 0.025 * i)
    numbered = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=4)
    assert numbered["threshold_sweep"]["80"]["spearman"] is not None

    rows, labels = [], {}
    for i in range(20):
        addr = f"0xn{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=20 + 3 * i, rt=100)))
        labels[addr] = _label(0.10 + 0.03 * i)
    no_hits = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=4)
    assert no_hits["scorer_sweep"]["raw"]["lift_vs_base"] is None

    rows, labels = [], {}
    for i in range(4):
        addr = f"0xt{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=2, rt=10)))
        labels[addr] = _label(0.2 + 0.2 * i)
    thin_own = rank.calibrate(rank.load_features(_csv(tmp, rows)), labels, k=2)
    assert thin_own["threshold_sweep"]["80"]["mean_abs_gap"] is None

    for cal in (unknown, none_spear, numbered, no_hits, thin_own):
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rank._report(cal, _empty_meta())
        text = buf.getvalue()
        first = text.splitlines()[0]
        assert first.startswith("calibration:")
        assert cal["calibration"] in first
        assert "n_intersection" in first
        assert "selection_spearman" in first
        if "best_threshold" in cal:
            win = cal["threshold_sweep"][str(cal["best_threshold"])]
            sel = win["selection_spearman"]
            own = win["spearman"]
            if sel is not None:
                assert f"{sel:.3f}" in text or f"{sel:.4f}" in text
            if own is not None:
                assert f"{own:.3f}" in text or f"{own:.4f}" in text


def _write_labels(tmp, labels):
    p = Path(tmp) / "labels.json"
    p.write_text(json.dumps(labels))
    return str(p)


def _run_main(argv):
    old = sys.argv
    sys.argv = argv
    buf = io.StringIO()
    try:
        with contextlib.redirect_stdout(buf):
            rank.main()
        return buf.getvalue()
    finally:
        sys.argv = old


def test_main_refuses_callers_when_calibration_is_weak(tmp):
    # 20 agreeing wallets: default k=300 caps at n_matched, lift is 1.0,
    # calibration is weak. Seed present so main does not exit earlier.
    rows, labels = [], []
    for i in range(20):
        addr = f"0xw{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=20 + 3 * i, rt=100)))
        labels.append({"addr": addr, "wr30": 0.40 + 0.025 * i,
                       "profit30_usd": 100, "n_sessions": 30})
    rows.append(_row(rank.SEED.lower(), rt80=100, tw80=10, is_seed="true"))
    feat = _csv(tmp, rows)
    lab = _write_labels(tmp, labels)
    callers = Path(tmp) / "v2_callers.json"
    cal_path = Path(tmp) / "v2_calibration.json"
    ranked = Path(tmp) / "v2_ranked.csv"
    try:
        _run_main([
            "rank.py", "--features", feat, "--labels", lab,
            "--out-callers", str(callers),
            "--out-calibration", str(cal_path),
            "--out-ranked", str(ranked),
            "--top", "5", "--controls", "2",
        ])
    except SystemExit as e:
        msg = str(e)
        assert "weak" in msg.lower()
        assert "--force" in msg
    else:
        raise AssertionError("weak calibration must refuse callers")
    assert not callers.exists()
    assert cal_path.exists()
    assert ranked.exists()
    cal = json.loads(cal_path.read_text())
    assert cal["calibration"] == "weak"


def test_main_force_writes_callers_with_forced_flag(tmp):
    rows, labels = [], []
    for i in range(20):
        addr = f"0xw{i:039x}"
        rows.append(_row(addr, **_flat_rate(rate_tw=20 + 3 * i, rt=100)))
        labels.append({"addr": addr, "wr30": 0.40 + 0.025 * i,
                       "profit30_usd": 100, "n_sessions": 30})
    rows.append(_row(rank.SEED.lower(), rt80=100, tw80=10, is_seed="true"))
    feat = _csv(tmp, rows)
    lab = _write_labels(tmp, labels)
    callers = Path(tmp) / "v2_callers.json"
    cal_path = Path(tmp) / "v2_calibration.json"
    ranked = Path(tmp) / "v2_ranked.csv"
    _run_main([
        "rank.py", "--features", feat, "--labels", lab,
        "--out-callers", str(callers),
        "--out-calibration", str(cal_path),
        "--out-ranked", str(ranked),
        "--top", "5", "--controls", "2",
        "--force",
    ])
    assert callers.exists()
    payload = json.loads(callers.read_text())
    assert payload["forced"] is True
    assert payload["calibration"] == "weak"
    assert "--max-fund-l1 2" in payload["recommended_score_cmd"]
    assert cal_path.exists()
    assert ranked.exists()


def test_main_does_not_force_an_unknown_calibration(tmp):
    # --force must not invent best_threshold. Unknown has no keys to
    # select on; defaulting them is the defect class this task fought.
    rows = [
        _row("0xaaa1"),
        _row(rank.SEED.lower(), rt80=100, tw80=10, is_seed="true"),
    ]
    feat = _csv(tmp, rows)
    lab = _write_labels(tmp, [])
    callers = Path(tmp) / "v2_callers.json"
    cal_path = Path(tmp) / "v2_calibration.json"
    ranked = Path(tmp) / "v2_ranked.csv"
    try:
        _run_main([
            "rank.py", "--features", feat, "--labels", lab,
            "--out-callers", str(callers),
            "--out-calibration", str(cal_path),
            "--out-ranked", str(ranked),
            "--force",
        ])
    except SystemExit as e:
        assert "unknown" in str(e).lower()
    else:
        raise AssertionError("unknown calibration must refuse even with --force")
    assert not callers.exists()
    assert cal_path.exists()
    assert json.loads(cal_path.read_text())["calibration"] == "unknown"
    assert ranked.exists()


def test_main_writes_callers_when_calibration_is_ok(tmp):
    # Default k=300. Need n_matched > 300 so lift can exceed 1.0.
    n = 400
    rows, labels = [], []
    for i in range(n):
        addr = f"0xw{i:039x}"
        tw = 10 + 85 * i / (n - 1)
        wr30 = 0.10 + 0.85 * i / (n - 1)
        rows.append(_row(addr, **_flat_rate(rate_tw=tw, rt=100)))
        labels.append({"addr": addr, "wr30": wr30,
                       "profit30_usd": 100, "n_sessions": 30})
    rows.append(_row(rank.SEED.lower(), rt80=100, tw80=10, is_seed="true"))
    feat = _csv(tmp, rows)
    lab = _write_labels(tmp, labels)
    callers = Path(tmp) / "v2_callers.json"
    cal_path = Path(tmp) / "v2_calibration.json"
    ranked = Path(tmp) / "v2_ranked.csv"
    _run_main([
        "rank.py", "--features", feat, "--labels", lab,
        "--out-callers", str(callers),
        "--out-calibration", str(cal_path),
        "--out-ranked", str(ranked),
        "--top", "10", "--controls", "5",
    ])
    assert json.loads(cal_path.read_text())["calibration"] == "ok"
    payload = json.loads(callers.read_text())
    assert payload.get("forced") is not True
    assert payload["n_callers"] >= 10
    assert "--max-fund-l1 2" in payload["recommended_score_cmd"]


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as d:
        test_load_features_coerces_numbers_and_blanks(d)
    with tempfile.TemporaryDirectory() as d:
        test_load_features_tolerates_an_unknown_column(d)
    with tempfile.TemporaryDirectory() as d:
        test_wr_at_reads_the_requested_threshold(d)
    test_wr_at_raises_on_missing_column_but_allows_zero()
    test_wr_at_rejects_wins_exceeding_resolved()
    with tempfile.TemporaryDirectory() as d:
        test_wr_at_rejects_blank_rt_from_csv(d)
    test_wr_at_rejects_blank_counts_as_malformed()
    with tempfile.TemporaryDirectory() as d:
        test_load_labels_dedupes_and_lowercases(d)
    with tempfile.TemporaryDirectory() as d:
        test_load_labels_skips_missing_wr30_and_counts_them(d)
    with tempfile.TemporaryDirectory() as d:
        test_load_labels_does_not_log_when_nothing_is_skipped(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_sweeps_every_threshold_and_scorer(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_reports_zero_spearman_when_dune_is_uninformative(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_backwards_ranking_is_weak(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_no_hits_is_weak(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_ignores_unmatched_wallets(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_unknown_when_nothing_matches(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_does_not_select_a_thin_coverage_threshold(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_thin_own_set_does_not_win_the_intersection(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_selects_a_thin_threshold_that_wins_on_the_intersection(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_small_intersection_is_weak(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_spearman_is_none_below_three_pairs(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_shrunk_and_lower_bound_beat_raw_on_small_samples(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_does_not_mutate_input_rows(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_winning_threshold_own_set_backwards_is_weak(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_whole_population_topk_lift_is_exactly_one(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_thin_threshold_loses_strictly_on_the_intersection(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_intersection_floor_is_eight(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_winning_threshold_own_set_below_bar_is_weak(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_anecdotal_positive_spearman_is_weak(d)
    with tempfile.TemporaryDirectory() as d:
        test_select_keeps_top_n_by_score_and_applies_the_sample_rail(d)
    with tempfile.TemporaryDirectory() as d:
        test_select_adds_reproducible_controls_outside_the_top(d)
    with tempfile.TemporaryDirectory() as d:
        test_select_tie_breaks_on_wallet_under_shuffled_input(d)
    with tempfile.TemporaryDirectory() as d:
        test_select_always_includes_the_seed_for_style_and_clone_math(d)
    with tempfile.TemporaryDirectory() as d:
        test_select_keeps_a_thin_seed_past_the_sample_rail(d)
    with tempfile.TemporaryDirectory() as d:
        test_select_does_not_mutate_input_rows(d)
    with tempfile.TemporaryDirectory() as d:
        test_select_raises_on_missing_calibration_keys(d)
    with tempfile.TemporaryDirectory() as d:
        test_wr_at_honest_uses_every_position_as_the_denominator(d)
    with tempfile.TemporaryDirectory() as d:
        test_calibrate_honest_flag_threads_through_and_is_recorded(d)
    with tempfile.TemporaryDirectory() as d:
        test_select_honest_rails_on_n_token_pos_and_scores_honestly(d)
    with tempfile.TemporaryDirectory() as d:
        test_select_shape_gates_drop_non_grinders_and_count_each_gate(d)
    with tempfile.TemporaryDirectory() as d:
        test_select_keeps_the_seed_when_it_fails_a_gate_and_says_so(d)
    test_default_gates_admit_the_seed_and_known_good_four()
    with tempfile.TemporaryDirectory() as d:
        test_select_recent_scores_wr_last14_not_the_60d_rate(d)
    with tempfile.TemporaryDirectory() as d:
        test_to_callers_emits_exactly_the_keys_score_py_reads(d)
    with tempfile.TemporaryDirectory() as d:
        test_to_callers_carries_the_score_py_escape_hatch(d)
    test_ranked_cols_match_the_export_contract_and_include_bot_signals()
    with tempfile.TemporaryDirectory() as d:
        test_write_ranked_csv_emits_the_bot_signal_columns(d)
    with tempfile.TemporaryDirectory() as d:
        test_report_survives_every_calibration_state_and_prints_the_label(d)
    with tempfile.TemporaryDirectory() as d:
        test_main_refuses_callers_when_calibration_is_weak(d)
    with tempfile.TemporaryDirectory() as d:
        test_main_force_writes_callers_with_forced_flag(d)
    with tempfile.TemporaryDirectory() as d:
        test_main_does_not_force_an_unknown_calibration(d)
    with tempfile.TemporaryDirectory() as d:
        test_main_writes_callers_when_calibration_is_ok(d)
    print("ok")
