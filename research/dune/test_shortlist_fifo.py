#!/usr/bin/env python3
"""Guards on the FIFO shortlist mixer.

Run: cd research/dune && python3 test_shortlist_fifo.py
"""
from shortlist_fifo import SEED, envelope_ok, mix


def _row(**kw):
    base = {
        "wallet": "0x" + "11" * 20,
        "is_seed": False,
        "n_txs": 800,
        "days_active": 40,
        "hours_since_last": 2,
        "n_to": 200,
        "n_tokens": 80,
        "n_first_sell_sessions": 50,
        "med_buy_usd": 400,
        "med_first_clip_usd": 450,
        "med_dt_first_sell": 400,
        "pct_first_sell_le_5s": 0.05,
        "pct_first_sell_le_300s": 0.40,
        "wr_session": 0.95,
        "session_pnl_usd": 400,
    }
    base.update(kw)
    return base


def test_always_includes_seed_even_outside_envelope():
    rows = [
        _row(wallet=SEED, is_seed=True, med_dt_first_sell=10_000,
             pct_first_sell_le_5s=0.5, n_txs=10),
        _row(wallet="0x" + "aa" * 20, med_dt_first_sell=400, n_txs=900,
             days_active=50, n_tokens=90),
    ]
    out = mix(rows, n=5)
    wallets = [r["wallet"] for r in out]
    assert SEED in wallets
    assert next(r for r in out if r["wallet"] == SEED)["lane"] == "seed"


def test_does_not_rank_by_win_rate_or_pnl():
    tiny = _row(wallet="0x" + "bb" * 20, wr_session=0.95, session_pnl_usd=400,
                n_txs=500, days_active=20, n_tokens=20, med_dt_first_sell=400)
    fat = _row(wallet="0x" + "cc" * 20, wr_session=0.40, session_pnl_usd=80_000,
               n_txs=2000, days_active=50, n_tokens=120, med_dt_first_sell=400)
    seed = _row(wallet=SEED, is_seed=True)
    out = mix([tiny, fat, seed], n=1)
    env = [r for r in out if r["lane"] == "envelope"]
    assert [r["wallet"] for r in env] == ["0x" + "cc" * 20]


def test_packed_and_multi_hour_median_are_outside_envelope():
    packed = _row(wallet="0x" + "dd" * 20, pct_first_sell_le_5s=0.80,
                  med_dt_first_sell=2)
    bag = _row(wallet="0x" + "ee" * 20, med_dt_first_sell=10_000,
               pct_first_sell_le_5s=0.01)
    ok = _row(wallet="0x" + "ff" * 20, med_dt_first_sell=400,
              pct_first_sell_le_5s=0.05)
    assert envelope_ok(packed) is False
    assert envelope_ok(bag) is False
    assert envelope_ok(ok) is True


def test_dune_seed_packed_share_is_inside_envelope():
    # 1c66 Dune pct_first_sell_le_5s is 0.111. A 0.10 Dune gate would
    # drop the class. Replay packed reject stays on the GMGN tape.
    like_seed = _row(pct_first_sell_le_5s=0.1116, med_dt_first_sell=256)
    assert envelope_ok(like_seed) is True


def test_does_not_import_rank_gates():
    import shortlist_fifo
    src = open(shortlist_fifo.__file__).read()
    assert "import rank" not in src
    assert "DEFAULT_GATES" not in src
    assert "wr30" not in src


if __name__ == "__main__":
    test_always_includes_seed_even_outside_envelope()
    test_does_not_rank_by_win_rate_or_pnl()
    test_packed_and_multi_hour_median_are_outside_envelope()
    test_dune_seed_packed_share_is_inside_envelope()
    test_does_not_import_rank_gates()
    print("ok")
