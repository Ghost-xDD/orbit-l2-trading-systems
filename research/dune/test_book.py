#!/usr/bin/env python3
"""Guards on the RH token-book extractor (wallet activity → baseline names).

Run: cd research/dune && python3 test_book.py
"""
from book import (
    QUOTES,
    SOURCES,
    count_trader_hits,
    is_quote,
    tokens_from_acts,
    union_books,
)


def _act(addr, symbol="FOO"):
    return {"token": {"address": addr, "symbol": symbol}}


def test_quotes_include_usdg_weth_native_sentinels():
    assert is_quote("0x5fc5360d0400a0fd4f2af552add042d716f1d168")
    assert is_quote("0x0bd7d308f8e1639fab988df18a8011f41eacad73")
    assert is_quote("0x0000000000000000000000000000000000000000")
    assert is_quote("0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee")
    assert not is_quote("0xa2d9bc3c7a78b964c71ac22a33a53329d452d000")


def test_tokens_from_acts_drops_quotes_keeps_first_seen():
    usdg = "0x5fc5360d0400a0fd4f2af552add042d716f1d168"
    foo = "0x1111111111111111111111111111111111111111"
    bar = "0x2222222222222222222222222222222222222222"
    got = tokens_from_acts(
        [
            _act(usdg, "USDG"),
            _act(foo, "FOO"),
            _act(foo.upper(), "FOO"),
            _act(bar, "BAR"),
            {"token": {}},
            _act("", "Z"),
        ]
    )
    assert [t["address"] for t in got] == [foo, bar]
    assert got[0]["symbol"] == "FOO"


def test_union_books_first_seen_across_wallets_and_counts_sources():
    a = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    b = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    foo = "0x1111111111111111111111111111111111111111"
    bar = "0x2222222222222222222222222222222222222222"
    rows = union_books(
        {
            a: [{"address": foo, "symbol": "FOO"}],
            b: [
                {"address": foo, "symbol": "FOO"},
                {"address": bar, "symbol": "BAR"},
            ],
        }
    )
    assert [r["address"] for r in rows] == [foo, bar]
    assert rows[0]["n_sources"] == 2
    assert set(rows[0]["sources"]) == {a, b}
    assert rows[1]["n_sources"] == 1
    assert rows[1]["sources"] == [b]


def test_count_trader_hits_skips_sources_and_requires_min():
    src = SOURCES[0]
    other = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    hits = count_trader_hits(
        [
            [src, other],
            [other],
            [src],
        ],
        skip={src},
        min_hits=2,
    )
    assert hits == {other: 2}


def test_sources_are_the_three_operator_wallets():
    assert SOURCES == [
        "0x547dd6e4b0296446837d15776e1d9318ba20824f",
        "0x2a16e2aaa49774d4446b1b5732872cf932396b00",
        "0xa2d9bc3c7a78b964c71ac22a33a53329d452d000",
    ]
    assert QUOTES


if __name__ == "__main__":
    test_quotes_include_usdg_weth_native_sentinels()
    test_tokens_from_acts_drops_quotes_keeps_first_seen()
    test_union_books_first_seen_across_wallets_and_counts_sources()
    test_count_trader_hits_skips_sources_and_requires_min()
    test_sources_are_the_three_operator_wallets()
    print("ok")
