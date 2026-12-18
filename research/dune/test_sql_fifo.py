#!/usr/bin/env python3
"""Static guards on dune_fifo_fingerprint.sql.

Run: cd research/dune && python3 test_sql_fifo.py

Cannot execute Dune locally. These pins stop the v1 clip-band, a WR
gate, a missing seed, and a recency WHERE from landing on the probe.
"""
import re
from pathlib import Path

from test_sql import (
    _cte,
    _cte_names,
    _executable,
    _final_order,
    _final_select_list,
    _output_alias,
    _quoted_literals,
    _split_top_level,
    _where_of,
    _has_n_resolved_ratio,
    _assert_rejects,
)

HERE = Path(__file__).resolve().parent
SQL_PATH = HERE / "dune_fifo_fingerprint.sql"
SEED = "0x1c66ae54d5e4ee86980c90edbc55ddb29161b4ea"

EXPORT_COLUMNS = [
    "wallet",
    "n_txs",
    "n_fills",
    "days_active",
    "hours_since_last",
    "n_tokens",
    "n_to",
    "n_buy_legs",
    "n_sell_legs",
    "sell_buy_ratio",
    "med_buy_usd",
    "med_first_clip_usd",
    "n_first_sell_sessions",
    "med_dt_first_sell",
    "pct_first_sell_le_5s",
    "pct_first_sell_le_300s",
    "med_dt_first_add",
    "pct_spray_before_first_sell",
    "pct_add_le_3s",
    "swap_share",
    "routed_share",
    "top1_to",
    "top1_n",
    "top1_share",
    "top2_to",
    "top2_n",
    "top3_to",
    "top3_n",
]


def _load():
    raw = SQL_PATH.read_text()
    return raw, _executable(raw)


def test_file_exists():
    assert SQL_PATH.is_file(), "dune_fifo_fingerprint.sql is the 1c66 probe"


def test_literals_have_no_double_dash():
    raw, _ = _load()
    for lit in _quoted_literals(raw):
        assert "--" not in lit, lit


def test_seed_only_and_present():
    raw, code = _load()
    seed_cte = _cte("seed", code)
    assert SEED in seed_cte
    assert "0x2a16e2aaa49774d4446b1b5732872cf932396b00" not in seed_cte
    tape = _cte("tape", code)
    assert "JOIN seed" in tape or "join seed" in tape.lower()
    assert "blockchain = 'robinhood'" in code
    assert "INTERVAL '60' DAY" in code


def test_native_quote_is_zero_not_eee():
    _, code = _load()
    quotes = _cte("quotes", code)
    assert "0x0000000000000000000000000000000000000000" in quotes
    assert "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee" not in quotes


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
        assert "amount_usd" not in where, f"{name} WHERE mentions amount_usd"
        assert "quote_usd" not in where, f"{name} WHERE mentions quote_usd"


def test_no_wr_gate_or_sort():
    # Fingerprint has no final WHERE (one seed row, LEFT JOIN). Pin the
    # whole executable text plus ORDER BY so a WR column cannot sneak in
    # as a sort.
    _, code = _load()
    order = _final_order(code).lower()
    compact = re.sub(r"\s+", " ", code).lower()
    assert "wr30" not in compact
    assert "wr_session" not in compact
    for banned in ("wr_", "wr30", "n_wins"):
        assert banned not in order, banned
    assert not _has_n_resolved_ratio(order)


def test_recency_and_clip_are_columns_not_where():
    # No final WHERE on this probe (seed LEFT JOIN). Ban recency/clip
    # predicates from every CTE WHERE instead.
    _, code = _load()
    for name in _cte_names(code):
        where = _where_of(_cte(name, code)).lower()
        assert "hours_since_last" not in where, name
        assert "med_buy_usd" not in where, name
        assert "med_first_clip_usd" not in where, name
    sel = _final_select_list(code)
    assert "hours_since_last" in sel
    assert "med_first_clip_usd" in sel
    assert "pct_first_sell_le_5s" in sel


def test_final_select_emits_the_contracted_columns():
    _, code = _load()
    items = [p for p in _split_top_level(_final_select_list(code)) if p.strip()]
    aliases = [_output_alias(item) for item in items]
    assert aliases == EXPORT_COLUMNS, aliases


def test_left_join_from_seed_so_a_miss_is_a_zero_row():
    _, code = _load()
    # FROM seed ... LEFT JOIN wal keeps a row even if the tape is empty.
    compact = " ".join(_final_select_list(code).split())
    assert "wallet" in compact
    tail = code[code.lower().rfind("from seed") :]
    assert "LEFT JOIN" in tail or "left join" in tail.lower()
    assert "n_txs" in _final_select_list(code)


def test_no_launch_snipe_gate():
    _, code = _load()
    assert "pct_entry_lt_5m" not in code.lower()


def test_guards_reject_demonstrated_bypasses():
    _, code = _load()
    raw, _ = _load()
    tape_anchor = "AND t.tx_from NOT IN (SELECT addr FROM skip_from)"
    mut = code.replace(
        tape_anchor,
        tape_anchor + "\n      AND t.amount_usd BETWEEN 10 AND 150",
        1,
    )
    assert mut != code, "tape skip_from anchor must match once"

    def clip():
        # Re-run against mutated executable text by writing through _cte_names
        names = _cte_names(mut)
        for name in names:
            if name.lower() == "qrate":
                continue
            where = _where_of(_cte(name, mut)).lower()
            assert "amount_usd" not in where, f"{name} WHERE mentions amount_usd"

    _assert_rejects(clip, "amount_usd BETWEEN on tape must fail")

    headerless = raw.replace("`amount_usd BETWEEN 10 AND 150`", "")
    def header():
        assert "`amount_usd BETWEEN 10 AND 150`" in headerless
    _assert_rejects(header, "deleting the quoted v1 predicate must fail")


if __name__ == "__main__":
    test_file_exists()
    test_literals_have_no_double_dash()
    test_seed_only_and_present()
    test_native_quote_is_zero_not_eee()
    test_header_explains_unfiltered_tape()
    test_no_usd_clip_band_in_executable_sql()
    test_no_wr_gate_or_sort()
    test_recency_and_clip_are_columns_not_where()
    test_final_select_emits_the_contracted_columns()
    test_left_join_from_seed_so_a_miss_is_a_zero_row()
    test_no_launch_snipe_gate()
    test_guards_reject_demonstrated_bypasses()
    print("ok")
