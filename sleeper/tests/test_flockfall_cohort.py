"""FlockFall open launch: empty list, same-second 99% fails +1s minOut, T+1 is 618 bps."""

import json
from dataclasses import replace
from pathlib import Path

from eth_utils import to_checksum_address

from pons import (
    BPS,
    LIVE_FEE_POLICY,
    LaunchSnapshot,
    NotEthPair,
    SnipeTerms,
    cap_snipe_bps,
    decode_launch_and_buy,
    encode_launch_and_buy,
    min_tokens_out,
    predict_launch,
    snipe_tax_bps,
)
from tests.test_curve_quotes import _model_after_launch

FIXTURES = Path(__file__).parent / "fixtures"
OUR_WALLET = "0x1111111111111111111111111111111111111111"


def _flockfall() -> dict:
    return json.loads((FIXTURES / "flockfall" / "cohort.json").read_text())


def test_empty_exemption_list_and_create2():
    cohort = _flockfall()
    call = decode_launch_and_buy(bytes.fromhex(cohort["launch_input"][2:]))
    assert call is not None
    assert call.snipe_tax_exemptions == ()
    predicted = predict_launch(
        bytes.fromhex(cohort["launch_input"][2:]),
        cohort["from"],
        fee_policy=LIVE_FEE_POLICY,
    )
    assert predicted == LaunchSnapshot(
        token=to_checksum_address(cohort["token"]),
        curve=to_checksum_address(cohort["curve"]),
        pair_token="0x0000000000000000000000000000000000000000",
    )


def test_t_plus_1_is_618_bps_eligible():
    terms = SnipeTerms(start_bps=9900, seconds=3)
    raw = snipe_tax_bps(elapsed=1, start_bps=terms.start_bps, seconds=terms.seconds)
    assert raw == 618
    assert cap_snipe_bps(raw, fee_bps=100, creator_tax_bps=0) == 618
    cohort = _flockfall()
    model, call, snipe_terms = _model_after_launch(cohort)
    first = next(tx for tx in cohort["follow_curve_txs"] if tx["elapsed"] == 1)
    got = first["curve_buys"][0]
    quoted = model.quote_buy(
        quote_in=got["quoteIn"],
        recipient=OUR_WALLET,
        elapsed=1,
        terms=snipe_terms,
        creator=cohort["from"],
        creator_fee_recipient=call.params.creator_fee_recipient,
        exemptions=call.snipe_tax_exemptions,
    )
    assert quoted.snipe * BPS // got["quoteIn"] == 618
    assert quoted.curve_buy_fee * BPS // got["quoteIn"] == 718


def test_same_second_capped_snipe_fails_plus_one_min_out():
    cohort = _flockfall()
    model, call, terms = _model_after_launch(cohort)
    size = 2 * 10**16
    plus_one = model.quote_buy(
        quote_in=size,
        recipient=OUR_WALLET,
        elapsed=1,
        terms=terms,
        creator=cohort["from"],
        creator_fee_recipient=call.params.creator_fee_recipient,
        exemptions=call.snipe_tax_exemptions,
    )
    assert plus_one.snipe * BPS // size == 618
    floor = min_tokens_out(plus_one.tokens_out, slippage_pct=20)
    same_second = model.quote_buy(
        quote_in=size,
        recipient=OUR_WALLET,
        elapsed=0,
        terms=terms,
        creator=cohort["from"],
        creator_fee_recipient=call.params.creator_fee_recipient,
        exemptions=call.snipe_tax_exemptions,
    )
    assert cap_snipe_bps(9900, fee_bps=100, creator_tax_bps=0) == 9800
    assert same_second.snipe * BPS // size == 9800
    assert same_second.tokens_out < floor


def test_flockfall_shadow_t_plus_1_min_out_rejects_same_second_output(tmp_path: Path):
    from tests.test_fire_predicate import OUR_WALLET as sleeper
    from tests.test_fire_predicate import arm_clock, launch_batch, make_fire

    cohort = _flockfall()
    call = decode_launch_and_buy(bytes.fromhex(cohort["launch_input"][2:]))
    assert call is not None
    fire, fake, _owner = make_fire(tmp_path, armed={cohort["from"]})
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    assert fire.pending_launches
    pending = fire.pending_launches[0]
    assert pending.target == cohort["timestamp"] + 1.025
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert len(fire.intents) == 1
    intent = fire.intents[0]
    assert intent.predicted_snipe_bps == 618
    terms = SnipeTerms(start_bps=9900, seconds=3)
    same_second = pending.model.quote_buy(
        quote_in=intent.value,
        recipient=sleeper,
        elapsed=0,
        terms=terms,
        creator=cohort["from"],
        creator_fee_recipient=call.params.creator_fee_recipient,
        exemptions=call.snipe_tax_exemptions,
    )
    assert same_second.tokens_out < intent.min_tokens_out


def test_non_eth_pair_token_is_not_a_fire_snapshot():
    cohort = _flockfall()
    call = decode_launch_and_buy(bytes.fromhex(cohort["launch_input"][2:]))
    assert call is not None
    pair = "0x1111111111111111111111111111111111111111"
    mutated = encode_launch_and_buy(replace(call, pair_token=pair))
    predicted = predict_launch(mutated, cohort["from"], fee_policy=LIVE_FEE_POLICY)
    assert predicted == NotEthPair(pair_token=pair)
