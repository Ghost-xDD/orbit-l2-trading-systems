"""Pure snipe-tax decay, cap, exemption, and factory getter encoding."""

import json
from pathlib import Path

from pons import (
    cap_snipe_bps,
    encode_snipe_tax_seconds,
    encode_snipe_tax_start_bps,
    is_snipe_exempt,
    snipe_tax_bps,
)

FIXTURES = Path(__file__).parent / "fixtures"


def _live_terms() -> tuple[int, int]:
    proto = json.loads((FIXTURES / "protocol.json").read_text())
    live = proto["snipe_tax"]["live_factory"]
    return live["start_bps"], live["seconds"]


def test_live_factory_decay_matches_observed_table():
    start, seconds = _live_terms()
    assert (start, seconds) == (9900, 3)
    assert snipe_tax_bps(elapsed=0, start_bps=start, seconds=seconds) == 9900
    assert snipe_tax_bps(elapsed=1, start_bps=start, seconds=seconds) == 618
    assert snipe_tax_bps(elapsed=2, start_bps=start, seconds=seconds) == 19
    assert snipe_tax_bps(elapsed=3, start_bps=start, seconds=seconds) == 0
    assert snipe_tax_bps(elapsed=4, start_bps=start, seconds=seconds) == 0


def test_cap_keeps_buyer_netting_at_least_one_percent():
    raw = snipe_tax_bps(elapsed=0, start_bps=9900, seconds=3)
    assert raw == 9900
    assert cap_snipe_bps(raw, fee_bps=100, creator_tax_bps=0) == 9800
    assert cap_snipe_bps(618, fee_bps=100, creator_tax_bps=0) == 618
    assert cap_snipe_bps(0, fee_bps=100, creator_tax_bps=0) == 0
    assert cap_snipe_bps(9900, fee_bps=100, creator_tax_bps=200) == 9600


def test_factory_getters_encode_selectors_only():
    assert encode_snipe_tax_start_bps() == bytes.fromhex("50e25ac2")
    assert encode_snipe_tax_seconds() == bytes.fromhex("6783774b")


def test_exemption_is_keyed_to_token_recipient_not_sender():
    creator = "0x1111111111111111111111111111111111111111"
    fee_recv = "0x2222222222222222222222222222222222222222"
    listed = "0x3333333333333333333333333333333333333333"
    outsider = "0x4444444444444444444444444444444444444444"
    exemptions = [listed]
    assert is_snipe_exempt(creator, creator=creator, creator_fee_recipient=fee_recv, exemptions=exemptions)
    assert is_snipe_exempt(fee_recv, creator=creator, creator_fee_recipient=fee_recv, exemptions=exemptions)
    assert is_snipe_exempt(listed, creator=creator, creator_fee_recipient=fee_recv, exemptions=exemptions)
    assert not is_snipe_exempt(outsider, creator=creator, creator_fee_recipient=fee_recv, exemptions=exemptions)
    # msg.sender being the creator does not exempt a third-party recipient.
    assert not is_snipe_exempt(
        outsider,
        creator=creator,
        creator_fee_recipient=fee_recv,
        exemptions=exemptions,
    )

