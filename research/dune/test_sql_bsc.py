#!/usr/bin/env python3
"""Static guards on the BSC Gate 0 / Gate 1 probes.

Run: cd research/dune && python3 test_sql_bsc.py

These queries cannot be executed locally. The pins stop us copying
dune_grinders_v2.sql and only changing the chain string — the RH
failure mode the handoff forbids.
"""
from pathlib import Path

from test_sql import (
    _cte,
    _cte_names,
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

HERE = Path(__file__).resolve().parent
GATE0 = HERE / "dune_bsc_gate0.sql"
PROBE = HERE / "dune_bsc_ref_probe.sql"

GOLD = [
    "0xe90c0a6c84125e82b1f8f5f3167953e73338f964",
    "0x2a16e2aaa49774d4446b1b5732872cf932396b00",
    "0x547dd6e4b0296446837d15776e1d9318ba20824f",
]

# Robinhood-only constants. A find-and-replace of the chain string
# would leave these in. They must not appear in either BSC probe.
RH_QUOTES = [
    "0x5fc5360d0400a0fd4f2af552add042d716f1d168",  # USDG
    "0x0bd7d308f8e1639fab988df18a8011f41eacad73",  # RH WETH
]
RH_SKIP_FROM = [
    "0x8366a39cc670b4001a1121b8f6a443a643e40951",
    "0xe492912f37c2a4eca45d42dc67548f4c6cd7ce2b",
    "0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc",
]

BSC_QUOTES = {
    "wbnb": "0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c",
    "usdt": "0x55d398326f99059ff775485246999027b3197955",
    "usdc": "0x8ac76a51cc950d9822d68b83fe1ad97b32cd580d",
}
NATIVE_ZERO = "0x0000000000000000000000000000000000000000"
NATIVE_EEE = "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"

WALLET_COLUMNS = [
    "section",
    "wallet",
    "n_txs",
    "n_fills",
    "days_active",
    "hours_since_last",
    "n_to",
    "n_tokens",
    "med_buy_usd",
    "med_hold_s",
    "n_hold_sessions",
    "pct_le_60s",
    "pct_le_300s",
    "n_native_zero",
    "n_native_eee",
]


def _load(path: Path) -> tuple[str, str]:
    raw = path.read_text()
    return raw, _executable(raw)


def test_gate0_file_exists():
    assert GATE0.is_file(), "dune_bsc_gate0.sql is the Gate 0 chain-name check"


def test_probe_file_exists():
    assert PROBE.is_file(), "dune_bsc_ref_probe.sql is the Gate 1 gold-three probe"


def test_gate0_compares_bnb_and_bsc():
    raw, code = _load(GATE0)
    assert "dex.trades" in code
    assert "blockchain = 'bnb'" in code or "blockchain IN ('bnb'" in code
    assert "'bsc'" in code, (
        "Gate 0 must also query blockchain = 'bsc' so an empty result "
        "is a measured miss, not a guess"
    )
    assert "LIMIT 1" in code or "GROUP BY" in code
    assert "INTERVAL '7' DAY" in code or "INTERVAL '7' day" in code.lower()


def test_neither_file_carries_robinhood_constants():
    for path in (GATE0, PROBE):
        raw = path.read_text().lower()
        assert "robinhood" not in raw, f"{path.name} must not mention robinhood"
        for addr in RH_QUOTES + RH_SKIP_FROM:
            assert addr not in raw, (
                f"{path.name} still has RH constant {addr}; "
                "do not copy v2 and change the chain string"
            )


def test_probe_is_gold_three_only():
    raw, code = _load(PROBE)
    gold_cte = _cte("gold", code)
    for addr in GOLD:
        assert addr in gold_cte, f"gold CTE must list {addr}"
    # No other 40-hex address in the gold CTE.
    import re
    addrs = re.findall(r"0x[0-9a-f]{40}", gold_cte.lower())
    assert set(addrs) == set(GOLD), (
        f"gold CTE must be exactly the three gold wallets; got {sorted(set(addrs))}"
    )
    tape = _cte("tape", code)
    assert "gold" in tape.lower(), "tape must restrict to the gold CTE"
    assert "LIMIT 5000" not in code, "probe has no universe; LIMIT 5000 is the RH dump"


def test_probe_uses_bnb_not_bsc_as_the_tape_chain():
    _, code = _load(PROBE)
    tape = _cte("tape", code)
    assert "blockchain = 'bnb'" in tape, (
        "tape must filter blockchain = 'bnb' (Spellbook name). "
        "blockchain = 'bsc' returning empty is a wrong query, not no grinders."
    )
    assert "blockchain = 'bsc'" not in tape


def test_probe_window_is_60_days():
    _, code = _load(PROBE)
    bounds = _cte("bounds", code)
    assert "INTERVAL '60' DAY" in bounds or "INTERVAL '60' day" in bounds


def test_probe_tape_has_no_usd_clip():
    _, code = _load(PROBE)
    for name in _cte_names(code):
        where = _where_of(_cte(name, code)).lower()
        assert "amount_usd" not in where, (
            f"{name} WHERE must not mention amount_usd (finding 8). "
            "Clip is a wallet-level median buy after the tape."
        )
        assert "between 10 and 150" not in where


def test_probe_does_not_sort_or_gate_on_win_rate():
    _, code = _load(PROBE)
    order = _final_order(code).lower()
    where = _final_where(code).lower()
    for banned in ("wr_", "n_wins", "winrate", "win_rate"):
        assert banned not in order, f"ORDER BY must not mention {banned}"
        assert banned not in where, f"final WHERE must not mention {banned}"
    assert not _has_n_resolved_ratio(order)
    assert not _has_n_resolved_ratio(where)


def test_probe_emits_wallet_contract_columns():
    _, code = _load(PROBE)
    items = [p for p in _split_top_level(_final_select_list(code)) if p.strip()]
    aliases = [_output_alias(item) for item in items]
    for col in WALLET_COLUMNS:
        assert col in aliases, f"final SELECT must emit {col}"
    for extra in ("token", "symbol", "n_as_sold", "n_as_bought", "tx_to", "n_router_txs"):
        assert extra in aliases, f"probe must emit {extra} for quote/router rows"


def test_probe_force_includes_zero_row_golds():
    raw, code = _load(PROBE)
    assert "LEFT JOIN" in code, (
        "zero BSC rows for a gold wallet must still emit a wallet row"
    )
    assert "'wallet'" in code and "'quote'" in code and "'router'" in code


def test_probe_candidate_quotes_are_bsc_plus_both_natives():
    raw, _ = _load(PROBE)
    low = raw.lower()
    for name, addr in BSC_QUOTES.items():
        assert addr in low, f"candidate quotes must include {name} {addr}"
    assert NATIVE_ZERO in low, (
        "measure native as 0x0…0; assuming 0xeee… was the RH miss"
    )
    assert NATIVE_EEE in low, (
        "measure 0xeee… too so a miss is visible, not assumed"
    )


def test_probe_header_says_not_the_extractor():
    raw, _ = _load(PROBE)
    assert "not the extractor" in raw.lower() or "gate 1" in raw.lower()
    assert "no universe" in raw.lower()


def test_gate0_literals_have_no_double_dash():
    raw, _ = _load(GATE0)
    for lit in _quoted_literals(raw):
        assert "--" not in lit


def test_probe_literals_have_no_double_dash():
    raw, _ = _load(PROBE)
    for lit in _quoted_literals(raw):
        assert "--" not in lit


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
