"""Bonding-curve buy/sell quotes in contract integer order."""

import json
from pathlib import Path

from pons import (
    BPS,
    CURVE_FEE_BPS,
    CurveModel,
    GRADUATION_THRESHOLD,
    PHANTOM_QUOTE,
    SUPPLY,
    SnipeTerms,
    decode_launch_and_buy,
    min_tokens_out,
)

FIXTURES = Path(__file__).parent / "fixtures"


def _cohort(name: str) -> dict:
    return json.loads((FIXTURES / name / "cohort.json").read_text())


def _terms(cohort: dict) -> SnipeTerms:
    live = cohort["factory_snipe_terms_now"]
    return SnipeTerms(start_bps=live["start_bps"], seconds=live["seconds"])


def _model_after_launch(cohort: dict) -> tuple[CurveModel, object, SnipeTerms]:
    call = decode_launch_and_buy(bytes.fromhex(cohort["launch_input"][2:]))
    assert call is not None
    model = CurveModel.from_pins(creator_tax_bps=call.params.creator_tax_bps)
    terms = _terms(cohort)
    quoted = model.apply_buy(
        quote_in=call.quote_in,
        recipient=call.recipient,
        elapsed=0,
        terms=terms,
        creator=cohort["from"],
        creator_fee_recipient=call.params.creator_fee_recipient,
        exemptions=call.snipe_tax_exemptions,
    )
    got = cohort["launch_curve_buys"][0]
    assert quoted.tokens_out == got["tokensOut"]
    return model, call, terms


def test_floor_k_div_is_one_wei_high_ceil_k_matches_flockfall_creator():
    """Floor k-div is 1 wei high vs FlockFall creator; ceil k-form matches."""
    cohort = _cohort("flockfall")
    call = decode_launch_and_buy(bytes.fromhex(cohort["launch_input"][2:]))
    assert call is not None
    model = CurveModel.from_pins(creator_tax_bps=call.params.creator_tax_bps)
    terms = _terms(cohort)
    got = cohort["launch_curve_buys"][0]
    quoted = model.quote_buy(
        quote_in=call.quote_in,
        recipient=call.recipient,
        elapsed=0,
        terms=terms,
        creator=cohort["from"],
        creator_fee_recipient=call.params.creator_fee_recipient,
        exemptions=call.snipe_tax_exemptions,
    )
    new_x = model.quote_reserve + quoted.net_in
    k = model.k
    floor_k = model.token_reserve - k // new_x
    ceil_k = model.token_reserve - (k + new_x - 1) // new_x
    assert floor_k == got["tokensOut"] + 1
    assert ceil_k == got["tokensOut"]
    assert quoted.tokens_out == ceil_k
    model.apply_buy(
        quote_in=call.quote_in,
        recipient=call.recipient,
        elapsed=0,
        terms=terms,
        creator=cohort["from"],
        creator_fee_recipient=call.params.creator_fee_recipient,
        exemptions=call.snipe_tax_exemptions,
    )
    assert model.k == model.token_reserve * model.quote_reserve
    assert model.k != PHANTOM_QUOTE * SUPPLY


def test_flockfall_creator_launch_buy_matches_receipt():
    _model_after_launch(_cohort("flockfall"))


def test_fold_flockfall_follow_buys_match_receipts():
    cohort = _cohort("flockfall")
    model, call, terms = _model_after_launch(cohort)
    for tx in cohort["follow_curve_txs"]:
        for got in tx["curve_buys"]:
            quoted = model.apply_buy(
                quote_in=got["quoteIn"],
                recipient=got["recipient"],
                elapsed=tx["elapsed"],
                terms=terms,
                creator=cohort["from"],
                creator_fee_recipient=call.params.creator_fee_recipient,
                exemptions=call.snipe_tax_exemptions,
            )
            assert quoted.tokens_out == got["tokensOut"], tx["tx"]
            assert quoted.curve_buy_fee == got["fee"], tx["tx"]
            snipe_got = sum(item["amount"] for item in tx["snipe_charged"])
            if len(tx["curve_buys"]) == 1:
                assert quoted.snipe == snipe_got, tx["tx"]


def test_fold_trobi_follow_buys_match_receipts():
    cohort = _cohort("trobi")
    model, call, terms = _model_after_launch(cohort)
    n1 = [tx for tx in cohort["follow_curve_txs"] if tx["elapsed"] == 0]
    assert len(n1) == 7
    for tx in n1:
        got = tx["curve_buys"][0]
        quoted = model.apply_buy(
            quote_in=got["quoteIn"],
            recipient=got["recipient"],
            elapsed=0,
            terms=terms,
            creator=cohort["from"],
            creator_fee_recipient=call.params.creator_fee_recipient,
            exemptions=call.snipe_tax_exemptions,
        )
        assert quoted.tokens_out == got["tokensOut"], tx["tx"]
        assert quoted.snipe == 0, tx["tx"]
        assert quoted.curve_buy_fee * BPS // got["quoteIn"] == CURVE_FEE_BPS


def test_sell_takes_fees_off_output_without_snipe():
    model = CurveModel.from_pins()
    model.apply_buy(
        quote_in=10**17,
        recipient="0x1111111111111111111111111111111111111111",
        elapsed=3,
        terms=SnipeTerms(start_bps=9900, seconds=3),
        creator="0x2222222222222222222222222222222222222222",
        creator_fee_recipient="0x2222222222222222222222222222222222222222",
        exemptions=(),
    )
    tokens = model.token_reserve // 100
    new_y = model.token_reserve + tokens
    sold = model.quote_sell(tokens)
    assert sold.fee == sold.gross_out * CURVE_FEE_BPS // BPS
    assert sold.tax == 0
    assert sold.quote_out == sold.gross_out - sold.fee
    assert sold.quote_out < 10**17
    assert sold.gross_out == model.quote_reserve - (model.k + new_y - 1) // new_y


def test_buy_clamp_reprices_gross_at_graduation_edge():
    model = CurveModel.from_pins()
    huge = GRADUATION_THRESHOLD * 10
    quoted = model.quote_buy(
        quote_in=huge,
        recipient="0x1111111111111111111111111111111111111111",
        elapsed=3,
        terms=SnipeTerms(start_bps=9900, seconds=3),
        creator="0x2222222222222222222222222222222222222222",
        creator_fee_recipient="0x2222222222222222222222222222222222222222",
        exemptions=(),
    )
    assert quoted.net_in == GRADUATION_THRESHOLD
    assert quoted.refund > 0
    assert quoted.spent + quoted.refund == huge
    assert quoted.net_in == quoted.spent - quoted.fee - quoted.tax - quoted.snipe


def test_graduation_clamp_net_in_matches_spent_minus_fees_with_snipe():
    model = CurveModel.from_pins()
    huge = GRADUATION_THRESHOLD * 10
    quoted = model.quote_buy(
        quote_in=huge,
        recipient="0x1111111111111111111111111111111111111111",
        elapsed=1,
        terms=SnipeTerms(start_bps=9900, seconds=3),
        creator="0x2222222222222222222222222222222222222222",
        creator_fee_recipient="0x2222222222222222222222222222222222222222",
        exemptions=(),
    )
    assert quoted.refund > 0
    assert quoted.net_in == quoted.spent - quoted.fee - quoted.tax - quoted.snipe
    assert quoted.net_in <= GRADUATION_THRESHOLD + 1


def test_rate_based_min_out_uses_slippage_pct():
    assert min_tokens_out(1000, slippage_pct=20) == 800
    assert min_tokens_out(5, slippage_pct=20) == 4
