"""TROBI bundle launch: seven exemptions, our wallet is not exempt, do not wait."""

import json
from pathlib import Path

from eth_utils import to_checksum_address

from pons import (
    LIVE_FEE_POLICY,
    LaunchSnapshot,
    decode_launch_and_buy,
    is_snipe_exempt,
    predict_launch,
)

FIXTURES = Path(__file__).parent / "fixtures"
OUR_WALLET = "0x1111111111111111111111111111111111111111"


def _trobi() -> dict:
    return json.loads((FIXTURES / "trobi" / "cohort.json").read_text())


def test_decode_seven_exemptions_and_create2():
    cohort = _trobi()
    call = decode_launch_and_buy(bytes.fromhex(cohort["launch_input"][2:]))
    assert call is not None
    assert len(call.snipe_tax_exemptions) == 7
    n1_buyers = [
        to_checksum_address(tx["from"])
        for tx in cohort["follow_curve_txs"]
        if tx["elapsed"] == 0 and tx["selector"] == "0x59a87bc1"
    ]
    assert len(n1_buyers) == 7
    for buyer in n1_buyers:
        assert buyer in call.snipe_tax_exemptions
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


def test_our_wallet_is_not_exempt_and_must_not_wait():
    cohort = _trobi()
    call = decode_launch_and_buy(bytes.fromhex(cohort["launch_input"][2:]))
    assert call is not None
    assert not is_snipe_exempt(
        OUR_WALLET,
        creator=cohort["from"],
        creator_fee_recipient=call.params.creator_fee_recipient,
        exemptions=call.snipe_tax_exemptions,
    )
    # Schedule is immediate from launch timestamp; exemptions are not a wait list.
    assert call.snipe_tax_exemptions


def test_trobi_shadow_schedules_immediately_then_folds_seven_n1_buys(tmp_path: Path):
    from tests.test_fire_predicate import arm_clock, follow_batch, launch_batch, make_fire

    cohort = _trobi()
    call = decode_launch_and_buy(bytes.fromhex(cohort["launch_input"][2:]))
    assert call is not None
    fire, fake, _owner = make_fire(tmp_path, armed={cohort["from"]})
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    assert len(fire.pending_launches) == 1
    pending = fire.pending_launches[0]
    assert pending.target == cohort["timestamp"] + 1.025
    n1 = [tx for tx in cohort["follow_curve_txs"] if tx["elapsed"] == 0]
    assert len(n1) == 7
    before = pending.model.real_quote_reserve
    for row in n1:
        fire.on_batch(follow_batch(cohort, row))
    assert fire.pending_launches[0].target == pending.target
    assert fire.pending_launches[0].model.real_quote_reserve > before
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert len(fire.intents) == 1
    intent = fire.intents[0]
    assert intent.predicted_snipe_bps == 618
    assert not is_snipe_exempt(
        OUR_WALLET,
        creator=cohort["from"],
        creator_fee_recipient=call.params.creator_fee_recipient,
        exemptions=call.snipe_tax_exemptions,
    )
