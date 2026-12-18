"""CREATE2 token/curve prediction from launchAndBuy calldata."""

from dataclasses import replace
from pathlib import Path

import inspect
import json

import pytest
from eth_utils import to_checksum_address

from pons import (
    LIVE_FEE_POLICY,
    PINNED_FEE_POLICY,
    LaunchSnapshot,
    NotEthPair,
    decode_launch_and_buy,
    encode_launch_and_buy,
    is_poison_address,
    predict_launch,
)

FIXTURES = Path(__file__).parent / "fixtures"


def _hex_bytes(path: Path) -> bytes:
    text = path.read_text().strip()
    if text.startswith("0x"):
        text = text[2:]
    return bytes.fromhex(text)


def _cohort(name: str) -> dict:
    return json.loads((FIXTURES / name / "cohort.json").read_text())


def test_omitting_fee_policy_cannot_return_a_create2_address():
    data = _hex_bytes(FIXTURES / "term" / "term.launchandbuy.hex")
    tx_from = "0x16F791becC3091037b337504bA5cE62C06EB5dfB"
    term_token = "0x8a3DB67eF14e58d2A7c1c2f609f14c8C184705bB"
    trobi = _cohort("trobi")
    live_token = to_checksum_address(trobi["token"])
    assert inspect.signature(predict_launch).parameters["fee_policy"].default is inspect.Parameter.empty
    with pytest.raises(TypeError):
        predict_launch(data, tx_from)
    silent = predict_launch(data, tx_from, fee_policy=None)
    assert silent is None
    assert silent != LaunchSnapshot(
        token=term_token,
        curve="0x564E6853531D5b007C1c60aeC7784B4F4c251D64",
        pair_token="0x0000000000000000000000000000000000000000",
    )
    trobi_silent = predict_launch(
        bytes.fromhex(trobi["launch_input"][2:]),
        trobi["from"],
        fee_policy=None,
    )
    assert trobi_silent is None or (
        isinstance(trobi_silent, LaunchSnapshot) and trobi_silent.token != live_token
    )
    assert not isinstance(trobi_silent, LaunchSnapshot)


def test_pinned_policy_does_not_match_live_trobi_token():
    cohort = _cohort("trobi")
    predicted = predict_launch(
        bytes.fromhex(cohort["launch_input"][2:]),
        cohort["from"],
        fee_policy=PINNED_FEE_POLICY,
    )
    assert isinstance(predicted, LaunchSnapshot)
    assert predicted.token != to_checksum_address(cohort["token"])


def test_term_launch_and_buy_create2_matches_onchain_token_and_curve():
    data = _hex_bytes(FIXTURES / "term" / "term.launchandbuy.hex")
    tx_from = "0x16F791becC3091037b337504bA5cE62C06EB5dfB"
    predicted = predict_launch(data, tx_from, fee_policy=PINNED_FEE_POLICY)
    assert predicted == LaunchSnapshot(
        token="0x8a3DB67eF14e58d2A7c1c2f609f14c8C184705bB",
        curve="0x564E6853531D5b007C1c60aeC7784B4F4c251D64",
        pair_token="0x0000000000000000000000000000000000000000",
    )


def test_term_wrong_from_does_not_match_onchain():
    data = _hex_bytes(FIXTURES / "term" / "term.launchandbuy.hex")
    helper = "0xe33e9e479df8802cb0866d5d05258bec4cf62948"
    predicted = predict_launch(data, helper, fee_policy=PINNED_FEE_POLICY)
    assert isinstance(predicted, LaunchSnapshot)
    assert predicted.token != "0x8a3DB67eF14e58d2A7c1c2f609f14c8C184705bB"


def test_trobi_and_flockfall_create2_match_cohort_fields():
    for name in ("trobi", "flockfall"):
        cohort = _cohort(name)
        data = bytes.fromhex(cohort["launch_input"][2:])
        predicted = predict_launch(data, cohort["from"], fee_policy=LIVE_FEE_POLICY)
        assert predicted == LaunchSnapshot(
            token=to_checksum_address(cohort["token"]),
            curve=to_checksum_address(cohort["curve"]),
            pair_token="0x0000000000000000000000000000000000000000",
        ), name


def test_abi_word0_is_offset_not_a_token():
    data = _hex_bytes(FIXTURES / "term" / "term.launchandbuy.hex")
    word0 = int.from_bytes(data[4:36], "big")
    assert word0 == 0xE0
    fake = "0x" + data[16:36].hex()
    assert is_poison_address(fake)
    assert is_poison_address("0x0000000000000000000000000000000000000060")
    assert is_poison_address("0x00000000000000000000000000000000000000e0")
    assert not is_poison_address("0x8a3DB67eF14e58d2A7c1c2f609f14c8C184705bB")


def test_non_eth_pair_token_is_not_a_fire_snapshot():
    data = _hex_bytes(FIXTURES / "term" / "term.launchandbuy.hex")
    call = decode_launch_and_buy(data)
    assert call is not None
    pair = "0x1111111111111111111111111111111111111111"
    mutated = encode_launch_and_buy(replace(call, pair_token=pair))
    predicted = predict_launch(
        mutated, "0x16F791becC3091037b337504bA5cE62C06EB5dfB", fee_policy=PINNED_FEE_POLICY
    )
    assert predicted == NotEthPair(pair_token=pair)


def test_unknown_config_id_fail_closes():
    data = _hex_bytes(FIXTURES / "term" / "term.launchandbuy.hex")
    call = decode_launch_and_buy(data)
    assert call is not None
    mutated = encode_launch_and_buy(replace(call, launch_config_id=7))
    assert (
        predict_launch(
            mutated, "0x16F791becC3091037b337504bA5cE62C06EB5dfB", fee_policy=PINNED_FEE_POLICY
        )
        is None
    )


def test_expected_economics_mismatch_fail_closes():
    data = _hex_bytes(FIXTURES / "term" / "term.launchandbuy.hex")
    call = decode_launch_and_buy(data)
    assert call is not None
    params = replace(call.params, expected_economics=bytes([0x11] * 32))
    mutated = encode_launch_and_buy(replace(call, params=params))
    assert (
        predict_launch(
            mutated, "0x16F791becC3091037b337504bA5cE62C06EB5dfB", fee_policy=PINNED_FEE_POLICY
        )
        is None
    )


def test_empty_name_or_symbol_fail_closes():
    data = _hex_bytes(FIXTURES / "term" / "term.launchandbuy.hex")
    call = decode_launch_and_buy(data)
    assert call is not None
    tx_from = "0x16F791becC3091037b337504bA5cE62C06EB5dfB"
    for field in ("name", "symbol"):
        params = replace(call.params, **{field: ""})
        mutated = encode_launch_and_buy(replace(call, params=params))
        assert predict_launch(mutated, tx_from, fee_policy=PINNED_FEE_POLICY) is None, field
