#!/usr/bin/env python3
"""Guards on the BSC Gate 3 shortlist mixer.

Run: cd research/dune && python3 test_shortlist_bsc.py
"""
from shortlist_bsc import REF, ZERO_TAPE_REFS, mix, mix_routed


def _row(**kw):
    base = {
        "wallet": "0x" + "11" * 20,
        "is_ref": False,
        "n_txs": 800,
        "days_active": 40,
        "hours_since_last": 2,
        "n_to": 3,
        "n_tokens": 50,
        "med_buy_usd": 100,
        "med_hold_s": 1200,
        "pct_le_60s": 0.10,
        "pct_le_300s": 0.25,
        "session_pnl_usd": 5000,
        "n_resolved": 80,
        "n_token_pos_14": 20,
        "wr_session": 0.50,
        "wr_last14": 0.40,
        "routed_share": 0.3,
        "other_share": 0.3,
    }
    base.update(kw)
    return base


def test_always_includes_2a16_even_with_tiny_dune_pnl():
    rows = [
        _row(wallet=REF, is_ref=True, session_pnl_usd=245, n_txs=1776,
             med_buy_usd=117, med_hold_s=1039, pct_le_300s=0.31,
             n_token_pos_14=26),
        _row(wallet="0x" + "aa" * 20, session_pnl_usd=80000, n_token_pos_14=20,
             n_resolved=50, n_txs=900, pct_le_300s=0.20),
    ]
    out = mix(rows, n_dollar=1, n_shape=0, n_control=0)
    wallets = [r["wallet"] for r in out]
    assert REF in wallets
    assert next(r for r in out if r["wallet"] == REF)["lane"] == "ref"


def test_zero_tape_golds_are_not_on_the_gmgn_list():
    rows = [
        _row(wallet=REF, is_ref=True, session_pnl_usd=245),
        _row(wallet=ZERO_TAPE_REFS[0], is_ref=True, n_txs=0, session_pnl_usd=None,
             n_token_pos_14=0, n_resolved=0),
        _row(wallet="0x" + "aa" * 20, session_pnl_usd=80000, n_token_pos_14=20,
             n_resolved=50),
    ]
    out = mix(rows, n_dollar=5, n_shape=5, n_control=0)
    wallets = {r["wallet"] for r in out}
    for z in ZERO_TAPE_REFS:
        assert z not in wallets


def test_does_not_rank_by_win_rate():
    # 95% WR on $400 is the reject class. 60% WR on $80k is the dollar pick.
    tiny = _row(wallet="0x" + "bb" * 20, session_pnl_usd=400,
                wr_session=0.95, wr_last14=0.95, n_token_pos_14=20,
                n_resolved=50, n_txs=800)
    fat = _row(wallet="0x" + "cc" * 20, session_pnl_usd=80000,
               wr_session=0.60, wr_last14=0.40, n_token_pos_14=20,
               n_resolved=50, n_txs=800)
    ref = _row(wallet=REF, is_ref=True, session_pnl_usd=245)
    out = mix([tiny, fat, ref], n_dollar=1, n_shape=0, n_control=0)
    dollar = [r for r in out if r["lane"] == "dollar"]
    assert [r["wallet"] for r in dollar] == ["0x" + "cc" * 20]


def test_drops_cadence_monsters_and_thin_dollar_farms():
    monster = _row(wallet="0x" + "dd" * 20, session_pnl_usd=125000,
                   n_txs=10373, n_token_pos_14=13, n_resolved=80)
    lumpy = _row(wallet="0x" + "ee" * 20, session_pnl_usd=971000,
                 n_txs=418, n_token_pos_14=6, n_resolved=80, wr_last14=1.0)
    ok = _row(wallet="0x" + "ff" * 20, session_pnl_usd=40000,
              n_txs=900, n_token_pos_14=20, n_resolved=50)
    ref = _row(wallet=REF, is_ref=True, session_pnl_usd=245)
    out = mix([monster, lumpy, ok, ref], n_dollar=5, n_shape=0, n_control=0)
    wallets = {r["wallet"] for r in out if r["lane"] == "dollar"}
    assert "0x" + "dd" * 20 not in wallets
    assert "0x" + "ee" * 20 not in wallets
    assert "0x" + "ff" * 20 in wallets


def test_shape_and_dollar_do_not_duplicate_and_cap_holds():
    rows = [_row(wallet=REF, is_ref=True, session_pnl_usd=245)]
    for i in range(20):
        rows.append(_row(
            wallet=f"0x{i:040x}",
            session_pnl_usd=30000 + i * 1000,
            n_txs=800, n_token_pos_14=20, n_resolved=50,
            med_buy_usd=90, med_hold_s=1500, pct_le_60s=0.10,
            hours_since_last=1,
        ))
    out = mix(rows, n_dollar=5, n_shape=8, n_control=0)
    assert len(out) <= 1 + 5 + 8
    wallets = [r["wallet"] for r in out]
    assert len(wallets) == len(set(wallets))
    assert sum(1 for r in out if r["lane"] == "dollar") <= 5
    assert sum(1 for r in out if r["lane"] == "shape") <= 8


def test_list_is_at_most_40():
    rows = [_row(wallet=REF, is_ref=True, session_pnl_usd=245)]
    for i in range(200):
        rows.append(_row(
            wallet=f"0x{i:040x}",
            session_pnl_usd=25000 + i,
            n_txs=500 + (i % 50),
            n_token_pos_14=18,
            n_resolved=45,
            med_buy_usd=80,
            med_hold_s=1400,
        ))
    out = mix(rows, n_dollar=15, n_shape=20, n_control=4)
    assert len(out) <= 40


def test_routed_mix_ignores_dune_pnl_and_wr():
    ref = _row(wallet=REF, is_ref=True, routed_share=0.76, session_pnl_usd=245,
               med_buy_usd=117, med_hold_s=1039, n_to=5, other_share=0.57)
    honey = _row(wallet="0x" + "aa" * 20, session_pnl_usd=100000,
                 wr_session=0.99, routed_share=0.0, n_to=1, other_share=0.0,
                 med_hold_s=6900, pct_le_300s=0.0, med_buy_usd=330)
    like = _row(wallet="0x" + "bb" * 20, session_pnl_usd=200,
                wr_session=0.40, wr_last14=0.35, routed_share=0.74,
                n_to=4, other_share=0.55, med_buy_usd=110, med_hold_s=1100,
                n_txs=900, n_token_pos_14=20, pct_le_60s=0.10)
    out = mix_routed([ref, honey, like], n=5, exclude=set())
    wallets = [r["wallet"] for r in out if r["lane"] != "ref"]
    assert "0x" + "aa" * 20 not in wallets
    assert "0x" + "bb" * 20 in wallets
    assert REF in [r["wallet"] for r in out]


def test_routed_mix_excludes_already_judged():
    ref = _row(wallet=REF, is_ref=True, routed_share=0.76, med_buy_usd=117,
               med_hold_s=1039, n_to=5, other_share=0.57)
    seen = _row(wallet="0x" + "cc" * 20, routed_share=0.75, n_to=4,
                other_share=0.55, med_buy_usd=110, med_hold_s=1100,
                n_txs=900, n_token_pos_14=20)
    fresh = _row(wallet="0x" + "dd" * 20, routed_share=0.73, n_to=5,
                 other_share=0.50, med_buy_usd=120, med_hold_s=1000,
                 n_txs=800, n_token_pos_14=18)
    out = mix_routed([ref, seen, fresh], n=5, exclude={"0x" + "cc" * 20})
    wallets = {r["wallet"] for r in out}
    assert "0x" + "cc" * 20 not in wallets
    assert "0x" + "dd" * 20 in wallets


def test_routed_mix_orders_by_shape_distance_not_pnl():
    ref = _row(wallet=REF, is_ref=True, routed_share=0.76, med_buy_usd=117,
               med_hold_s=1039, n_to=5, other_share=0.57)
    closer = _row(wallet="0x" + "11" * 20, session_pnl_usd=100,
                  routed_share=0.76, n_to=5, other_share=0.57,
                  med_buy_usd=117, med_hold_s=1040, n_txs=800,
                  n_token_pos_14=20, pct_le_60s=0.09)
    farther = _row(wallet="0x" + "22" * 20, session_pnl_usd=90000,
                   routed_share=0.50, n_to=8, other_share=0.30,
                   med_buy_usd=180, med_hold_s=3000, n_txs=800,
                   n_token_pos_14=20, pct_le_60s=0.15)
    out = mix_routed([ref, farther, closer], n=2, exclude=set())
    routed = [r for r in out if r["lane"] == "routed"]
    assert routed[0]["wallet"] == "0x" + "11" * 20


if __name__ == "__main__":
    tests = [v for k, v in globals().items() if k.startswith("test_") and callable(v)]
    failed = 0
    for fn in tests:
        try:
            fn()
        except Exception as e:
            failed += 1
            print(f"FAIL {fn.__name__}: {e}")
        else:
            print(f"ok   {fn.__name__}")
    if failed:
        raise SystemExit(f"{failed}/{len(tests)} failed")
    print(f"{len(tests)} ok")
