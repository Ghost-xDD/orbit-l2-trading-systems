#!/usr/bin/env python3
"""Static guards on dune_grinders_bsc.sql (Gate 2 universe sketch).

Run: cd research/dune && python3 test_sql_grinders_bsc.py

Cannot execute locally. Pins stop a find-and-replace of v2's chain
string, a WR sort, a tape-level clip, lane C vs 2a16, and RH gates
that would drop the Gate 1 calibration row (pct_le_300s 0.283).
"""
from pathlib import Path

from test_sql import (
    _cte,
    _cte_names,
    _cte_at,
    _executable,
    _final_order,
    _final_select_list,
    _final_where,
    _has_n_resolved_ratio,
    _output_alias,
    _quoted_literals,
    _split_top_level,
    _where_of,
)
from test_sql_bsc import GOLD, RH_QUOTES, RH_SKIP_FROM, BSC_QUOTES, NATIVE_ZERO, NATIVE_EEE

HERE = Path(__file__).resolve().parent
SQL_PATH = HERE / "dune_grinders_bsc.sql"

EXPORT_COLUMNS = [
    "wallet",
    "is_ref",
    "days_active",
    "n_txs",
    "n_fills",
    "n_tokens",
    "n_to",
    "swap_share",
    "routed_share",
    "med_buy_usd",
    "usdt_share",
    "wbnb_share",
    "usdc_share",
    "native_share",
    "other_share",
    "n_sessions",
    "n_resolved",
    "n_wins",
    "wr_session",
    "med_hold_s",
    "med_hold_win_s",
    "med_hold_loss_s",
    "pct_le_60s",
    "pct_le_300s",
    "mixed_quote_share",
    "session_pnl_usd",
    "n_token_pos",
    "rt80",
    "tw80",
    "unresolved_cost_share",
    "hours_since_last",
    "n_token_pos_14",
    "wr_last14",
]


def _load():
    raw = SQL_PATH.read_text()
    return raw, _executable(raw)


def test_file_exists():
    assert SQL_PATH.is_file(), "dune_grinders_bsc.sql is the Gate 2 extractor"


def test_literals_have_no_double_dash():
    raw, _ = _load()
    for lit in _quoted_literals(raw):
        assert "--" not in lit


def test_no_robinhood_constants():
    raw, _ = _load()
    low = raw.lower()
    assert "robinhood" not in low
    for addr in RH_QUOTES + RH_SKIP_FROM:
        assert addr not in low, f"RH constant {addr} leaked into the BSC extractor"


def test_tape_is_bnb_unfiltered_universe():
    _, code = _load()
    tape = _cte("tape", code)
    assert "blockchain = 'bnb'" in tape
    assert "blockchain = 'bsc'" not in tape
    assert "gold" not in tape.lower() and "refs" not in tape.lower(), (
        "tape is the universe; gold/refs restrict after the tape, not inside it"
    )
    assert "INTERVAL '60' DAY" in _cte("bounds", code) or "INTERVAL '60' day" in _cte(
        "bounds", code
    )


def test_quotes_are_probe_confirmed_only():
    raw, code = _load()
    quotes = _cte("quotes", code).lower()
    for addr in BSC_QUOTES.values():
        assert addr in quotes
    assert NATIVE_ZERO in quotes
    assert NATIVE_EEE not in quotes, (
        "Gate 1 measured n_native_eee = 0; native is 0x0 (BNB), not 0xeee"
    )
    # USD1 was not on the 2a16 tape. Do not invent it as a quote this pass.
    assert "0x8d0d000ee44948fc98c9b98a4fa4921476f08b0d" not in raw.lower()


def test_refs_are_exactly_the_gold_three():
    import re
    _, code = _load()
    body = _cte("refs", code)
    addrs = set(re.findall(r"0x[0-9a-f]{40}", body.lower()))
    assert addrs == set(GOLD), f"refs must be the gold three; got {sorted(addrs)}"


def test_no_lane_c_or_clone_of_2a16():
    raw, code = _load()
    names = {n.lower() for n in _cte_names(code)}
    for banned in ("lane_c", "anchors", "anchor_buys", "cotrade", "clone"):
        assert banned not in names, (
            f"{banned} is the token-first copytrader hunt; not this extractor"
        )
    low = code.lower()
    assert "same_second" not in low
    assert "clone_overlap" not in low
    assert "'lane_c'" not in low and "'lane_a'" not in low


def test_no_usd_clip_on_the_tape():
    _, code = _load()
    for name in _cte_names(code):
        if name.lower() == "qrate":
            continue
        where = _where_of(_cte(name, code)).lower()
        assert "amount_usd" not in where, (
            f"{name} WHERE must not mention amount_usd (finding 8)"
        )
        assert "between 10 and 150" not in where
    assert "med_buy_usd BETWEEN 10 AND 150" not in code, (
        "do not reuse the RH clip band; 2a16 BSC median is $117 and is not the law"
    )
    assert "med_buy_usd BETWEEN 20 AND 600" in code, (
        "wide BSC wallet-level band centered around the Gate 1 median, not $10-150"
    )


def test_amount_usd_only_in_allowed_ctes():
    _, code = _load()
    allowed = frozenset({"tape", "legs0", "qrate", "wal"})
    for m in __import__("re").finditer(r"\bamount_usd\b", code, __import__("re").I):
        home = _cte_at(code, m.start())
        assert home is not None
        assert home.lower() in allowed, f"amount_usd in {home}"


def test_no_win_rate_sort_or_gate():
    _, code = _load()
    order = _final_order(code).lower()
    where = _final_where(code).lower()
    for banned in ("wr_", "tw80", "n_wins"):
        assert banned not in order, f"ORDER BY mentions {banned}"
        assert banned not in where, f"final WHERE mentions {banned}"
    assert not _has_n_resolved_ratio(order)
    assert not _has_n_resolved_ratio(where)
    assert "days_active" in order and "n_txs" in order
    assert "session_pnl" not in order, (
        "LIMIT by cadence; dollars are ranked in Python (finding: $ farms)"
    )


def test_pct_le_300s_is_emitted_not_gated():
    raw, code = _load()
    aliases = [
        _output_alias(p)
        for p in _split_top_level(_final_select_list(code))
        if p.strip()
    ]
    assert "pct_le_300s" in aliases
    assert "pct_le_300s" not in _final_where(code).lower(), (
        "Gate 1: 2a16 pct_le_300s is 0.283; a 0.25 WHERE drops the calibration row"
    )


def test_gold_bypass_and_zero_row_force_include():
    _, code = _load()
    assert "LEFT JOIN" in code
    eligible = _cte("eligible", code)
    final_where = _final_where(code)
    assert "refs" in eligible.lower() or any(a[:10] in eligible.lower() for a in GOLD)
    assert "refs" in final_where.lower() or "is_ref" in final_where.lower() or any(
        a[:10] in final_where.lower() for a in GOLD
    )


def test_hold_and_recency_rails_are_re_pinned():
    _, code = _load()
    where = _final_where(code)
    assert "600" in where and "7200" in where, (
        "starting hold rail is 10 min–2 h (med_hold_s); 2a16 is 984 s"
    )
    assert "168" in where, "hours_since_last <= 168"
    assert "pct_le_60s" in where


def test_proportional_basis_and_routed_split():
    _, code = _load()
    compact = __import__("re").sub(r"\s+", " ", code)
    expr = "quote_out > quote_in * LEAST(1.0, qty_sold / qty_bought)"
    assert compact.count(expr) == 3, (
        f"expected proportional basis on judged + tok_j + tok14_j; found "
        f"{compact.count(expr)}"
    )
    assert "is_routed" in code
    priced = _cte("priced", code)
    assert "NOT" in priced.upper() and "is_routed" in priced.lower()


def test_final_select_contract():
    _, code = _load()
    aliases = [
        _output_alias(p)
        for p in _split_top_level(_final_select_list(code))
        if p.strip()
    ]
    assert aliases == EXPORT_COLUMNS, (
        f"export contract mismatch.\nwant {EXPORT_COLUMNS}\n got {aliases}"
    )


def test_header_records_gate1_pins():
    raw, _ = _load()
    low = raw.lower()
    assert "gate 2" in low or "universe" in low
    assert "not" in low and "extractor" in low or "do not overwrite" in low
    assert "117" in raw, "header must record 2a16 BSC med_buy so the band is justified"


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
