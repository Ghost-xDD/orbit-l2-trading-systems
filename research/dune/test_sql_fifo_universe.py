#!/usr/bin/env python3
"""Static guards on dune_fifo_universe.sql.

Run: cd research/dune && python3 test_sql_fifo_universe.py
"""
from pathlib import Path

from test_sql import (
    _cte,
    _cte_names,
    _executable,
    _final_order,
    _final_select_list,
    _final_where,
    _output_alias,
    _quoted_literals,
    _split_top_level,
    _where_of,
    _has_n_resolved_ratio,
)

HERE = Path(__file__).resolve().parent
SQL_PATH = HERE / "dune_fifo_universe.sql"
SEED = "0x1c66ae54d5e4ee86980c90edbc55ddb29161b4ea"
HUNTER_SEED = "0x2a16e2aaa49774d4446b1b5732872cf932396b00"

UNIVERSE_COLUMNS = [
    "wallet",
    "is_seed",
    "days_active",
    "n_txs",
    "n_fills",
    "n_tokens",
    "n_to",
    "swap_share",
    "routed_share",
    "med_buy_usd",
    "hours_since_last",
    "n_first_sell_sessions",
    "med_first_clip_usd",
    "med_dt_first_sell",
    "pct_first_sell_le_5s",
    "pct_first_sell_le_300s",
    "med_dt_first_add",
    "pct_spray_before_first_sell",
    "pct_add_le_3s",
    "top1_to",
    "top1_share",
]


def _load():
    raw = SQL_PATH.read_text()
    return raw, _executable(raw)


def test_file_exists():
    assert SQL_PATH.is_file(), "dune_fifo_universe.sql is the FIFO census"


def test_literals_have_no_double_dash():
    raw, _ = _load()
    for lit in _quoted_literals(raw):
        assert "--" not in lit


def test_header_explains_unfiltered_tape():
    raw, code = _load()
    quoted = "`amount_usd BETWEEN 10 AND 150`"
    assert quoted in raw
    assert quoted not in code


def test_no_usd_clip_band_in_executable_sql():
    _, code = _load()
    for name in _cte_names(code):
        if name.lower() == "qrate":
            continue
        where = _where_of(_cte(name, code)).lower()
        assert "amount_usd" not in where, name
        assert "quote_usd" not in where, name


def test_no_wr_gate_or_sort():
    _, code = _load()
    order = _final_order(code).lower()
    where = _final_where(code).lower()
    for banned in ("wr_", "wr30", "n_wins"):
        assert banned not in order
        assert banned not in where
    assert not _has_n_resolved_ratio(order)
    assert not _has_n_resolved_ratio(where)


def test_clip_recency_n_to_are_columns_not_where():
    _, code = _load()
    where = _final_where(code).lower()
    eligible = _cte("eligible", code).lower()
    assert "med_buy_usd between" not in where
    assert "med_buy_usd between" not in eligible
    assert "hours_since_last" not in where
    assert "w.n_to <" not in eligible
    assert "n_to <" not in where
    sel = _final_select_list(code)
    assert "hours_since_last" in sel
    assert "med_buy_usd" in sel
    assert "n_to" in sel
    assert "pct_first_sell_le_5s" in sel


def test_seed_bypass_and_not_the_2a16_hunter():
    _, code = _load()
    eligible = _cte("eligible", code)
    assert f"w.wallet = {SEED}" in eligible
    assert HUNTER_SEED not in eligible
    assert "'lane_c'" not in code
    assert "anchors" not in _cte_names(code)
    where = _final_where(code)
    assert f"s.wallet = {SEED}" in where or f"wallet = {SEED}" in where


def test_no_launch_snipe_gate():
    _, code = _load()
    assert "pct_entry_lt_5m" not in code.lower()


def test_bot_caps_without_n_to():
    _, code = _load()
    eligible = _cte("eligible", code)
    assert "w.days_active >= 18" in eligible
    assert "w.n_txs >= 160" in eligible
    assert "w.n_txs < 16000" in eligible
    assert "0x000000" in eligible
    assert "blockchain = 'robinhood'" in code
    assert "INTERVAL '60' DAY" in code


def test_final_select_emits_the_contracted_columns():
    _, code = _load()
    items = [p for p in _split_top_level(_final_select_list(code)) if p.strip()]
    aliases = [_output_alias(item) for item in items]
    assert aliases == UNIVERSE_COLUMNS, aliases


def test_order_is_cadence_not_pnl():
    _, code = _load()
    order = _final_order(code).lower()
    assert "session_pnl" not in order
    assert "is_seed" in order
    assert "days_active" in order
    assert "n_txs" in order


if __name__ == "__main__":
    test_file_exists()
    test_literals_have_no_double_dash()
    test_header_explains_unfiltered_tape()
    test_no_usd_clip_band_in_executable_sql()
    test_no_wr_gate_or_sort()
    test_clip_recency_n_to_are_columns_not_where()
    test_seed_bypass_and_not_the_2a16_hunter()
    test_no_launch_snipe_gate()
    test_bot_caps_without_n_to()
    test_final_select_emits_the_contracted_columns()
    test_order_is_cadence_not_pnl()
    print("ok")
