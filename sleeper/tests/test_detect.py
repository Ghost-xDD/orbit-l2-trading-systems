"""Arb spray classification + Across confirm. Injected fetch only."""

from __future__ import annotations

import json
from datetime import datetime, timezone
from pathlib import Path

from eth_abi import encode
from eth_utils import keccak, to_canonical_address, to_checksum_address

import pytest

from clock import Clock, FakeClock
from detect import (
    ACROSS_MIN_FILL_WEI,
    ADDR_TX_PAGE_CAP,
    ARM_BAND_MAX_WEI,
    ARM_BAND_MIN_WEI,
    BACKFILL_S,
    LEADER_REFRESH_S,
    LIFI_DIAMOND_ARB,
    ROBINHOOD_CHAIN_ID,
    SELECTOR_BUY,
    SPRAY_WINDOW_S,
    WATCH_TTL_S,
    ArbTx,
    BlockscoutClient,
    SprayDetector,
    WarmPathError,
    classify_native_out,
    cluster_spray,
    decode_across_v4_start,
    parse_blockscout_items,
)
from state import DisarmCandidate, Knobs, SetKnobs, SetLeader, StateOwner, UpsertCandidate

FIXTURES = Path(__file__).parent / "fixtures" / "detect"

LEADER = "0x00fd13758751bc179794e47a97d7237e3c64b6a9"
DEST_A = "0xae60166000000000000000000000000000000001"
DEST_B = "0xd8a1727a00000000000000000000000000000002"
MINION = "0x0700000000000000000000000000000000000007"
LEAD_283 = "0x0283000000000000000000000000000000000283"
LEAD_291 = "0x0291000000000000000000000000000000000291"
CURVE = "0xe33e9e479df8802cb0866d5d05258bec4cf62948"

BRIDGE_T = "(bytes32,string,string,address,address,address,uint256,uint256,bool,bool)"
ACROSS_T = "(bytes32,bytes32,bytes32,bytes32,uint256,uint128,bytes32,uint32,uint32,uint32,bytes)"
SELECTOR_ACROSS_V4 = keccak(text=f"startBridgeTokensViaAcrossV4({BRIDGE_T},{ACROSS_T})")[:4]


def wei(milli_eth: int) -> int:
    return milli_eth * 10**15


def _addr_b32(addr: str) -> bytes:
    return bytes(12) + to_canonical_address(addr)


def encode_across_v4(receiver: str, dest_chain: int = ROBINHOOD_CHAIN_ID) -> bytes:
    receiver_cs = to_checksum_address(receiver)
    bridge = (
        b"\x00" * 32,
        "across",
        "jumper.exchange",
        "0x" + "00" * 20,
        "0x" + "00" * 20,
        receiver_cs,
        wei(90),
        dest_chain,
        False,
        False,
    )
    across = (
        _addr_b32(receiver_cs),
        _addr_b32(receiver_cs),
        b"\x00" * 32,
        b"\x00" * 32,
        wei(90),
        10**18,
        b"\x00" * 32,
        0,
        0,
        0,
        b"",
    )
    return SELECTOR_ACROSS_V4 + encode([BRIDGE_T, ACROSS_T], [bridge, across])


def native(
    from_: str,
    to: str,
    value: int,
    ts: int,
    *,
    tx_hash: str | None = None,
    input: bytes = b"",
    to_is_contract: bool = False,
) -> ArbTx:
    digest = tx_hash or ("0x" + to.replace("0x", "")[:8].ljust(64, "a"))
    return ArbTx(
        tx_hash=digest,
        from_=from_,
        to=to,
        value=value,
        input=input,
        timestamp=ts,
        to_is_contract=to_is_contract,
    )


def make_detector(
    tmp_path: Path,
    txs_by_addr: dict[str, list[ArbTx]],
    filled: dict[str, bool | int] | None = None,
    wall: float = 1_700_000_000.0,
) -> tuple[SprayDetector, FakeClock, StateOwner]:
    owner = StateOwner(path=tmp_path / "state.json")
    fake = FakeClock(wall=wall, monotonic=0.0)
    filled_map = {k.lower(): v for k, v in (filled or {}).items()}
    keyed = {k.lower(): v for k, v in txs_by_addr.items()}

    def fetch(addr: str, _since: int) -> list[ArbTx]:
        return list(keyed.get(addr.lower(), []))

    def across(addr: str) -> bool | int:
        return filled_map.get(addr.lower(), False)

    det = SprayDetector(
        state=owner,
        clock=Clock(wall=fake.wall, monotonic=fake.monotonic),
        fetch_leader_txs=fetch,
        across_filled=across,
    )
    return det, fake, owner


def cand(owner: StateOwner, addr: str) -> dict:
    return owner.snapshot().candidates[addr.lower()]


def test_band_constants_match_spec():
    assert ARM_BAND_MIN_WEI == wei(65)
    assert ARM_BAND_MAX_WEI == wei(120)
    assert SPRAY_WINDOW_S == 30
    assert WATCH_TTL_S == 6 * 3600
    assert BACKFILL_S == 6 * 3600
    assert LEADER_REFRESH_S == 60.0
    assert ROBINHOOD_CHAIN_ID == 4663
    assert LIFI_DIAMOND_ARB.lower() == "0x1231deb6f5749ef6ce6943a275a1d3e7486f4eae"
    assert SELECTOR_BUY == bytes.fromhex("59a87bc1")


def test_band_accepts_0_07_sleepers_and_rejects_below_floor_leads_lifi():
    ts = 1_700_000_000
    assert classify_native_out(native(LEADER, DEST_A, wei(65), ts)) == "watching_across"
    assert classify_native_out(native(LEADER, MINION, wei(70), ts)) == "watching_across"
    assert classify_native_out(native(LEADER, DEST_A, wei(90), ts)) == "watching_across"
    assert classify_native_out(native(LEADER, DEST_A, wei(120), ts)) == "watching_across"
    assert classify_native_out(native(LEADER, DEST_B, wei(64), ts)) is None
    assert classify_native_out(native(LEADER, LEAD_283, wei(283), ts)) is None
    assert classify_native_out(native(LEADER, LEAD_291, wei(291), ts)) is None
    assert (
        classify_native_out(
            native(
                LEADER,
                LIFI_DIAMOND_ARB,
                wei(100),
                ts,
                to_is_contract=True,
                input=b"\xa1\xf1\xce\x43",
            )
        )
        is None
    )
    assert (
        classify_native_out(
            native(LEADER, LIFI_DIAMOND_ARB, wei(90), ts, to_is_contract=True)
        )
        is None
    )


def test_spray_window_clusters_default_30s():
    t0 = 1_000
    txs = [
        native(LEADER, DEST_A, wei(90), t0),
        native(LEADER, DEST_B, wei(110), t0 + 10),
        native(LEADER, MINION, wei(90), t0 + 50),
    ]
    groups = cluster_spray(txs, window_s=SPRAY_WINDOW_S)
    assert len(groups) == 2
    assert [tx.to.lower() for tx in groups[0]] == [DEST_A, DEST_B]
    assert [tx.to.lower() for tx in groups[1]] == [MINION.lower()]


def test_in_band_eoa_upserts_armed(tmp_path: Path):
    ts = 1_700_000_000
    dest_calls: list[str] = []
    fill_calls: list[str] = []
    owner = StateOwner(path=tmp_path / "state.json")
    fake = FakeClock(wall=float(ts), monotonic=0.0)
    fund = native(LEADER, DEST_A, wei(90), ts)

    det = SprayDetector(
        state=owner,
        clock=Clock(wall=fake.wall, monotonic=fake.monotonic),
        fetch_leader_txs=lambda _l, _s: [fund],
        fetch_addr_txs=lambda addr, _s: (dest_calls.append(addr), [])[1],
        across_filled=lambda addr: (fill_calls.append(addr), False)[1],
    )
    det.set_leader(LEADER)
    row = cand(owner, DEST_A)
    assert row["lifecycle"] == "armed"
    assert row["armed"] is True
    assert row["leader"].lower() == LEADER.lower()
    assert row["arm_eth"] == 0.09
    assert row["funding_tx"].startswith("0x")
    assert row.get("across_ts") in (None, "")
    assert dest_calls == []
    assert fill_calls == []


def test_lifi_across_v4_self_4663_filled_arms(tmp_path: Path):
    ts = 1_700_000_000
    bridge_input = encode_across_v4(DEST_A, dest_chain=4663)
    decoded = decode_across_v4_start(bridge_input)
    assert decoded is not None
    assert decoded.destination_chain_id == 4663
    assert decoded.receiver.lower() == DEST_A
    det, _fake, owner = make_detector(
        tmp_path,
        {
            LEADER: [native(LEADER, DEST_A, wei(90), ts)],
            DEST_A: [
                native(
                    DEST_A,
                    LIFI_DIAMOND_ARB,
                    wei(90),
                    ts + 60,
                    input=bridge_input,
                    to_is_contract=True,
                    tx_hash="0x" + "b1" * 32,
                )
            ],
        },
        filled={DEST_A: ts + 90},
    )
    det.set_leader(LEADER)
    row = cand(owner, DEST_A)
    assert row["lifecycle"] == "armed"
    assert row["armed"] is True
    assert row.get("across_ts") in (None, "")
    assert row.get("bridge_tx") in (None, "")


def test_lifi_wrong_chain_or_receiver_still_arms(tmp_path: Path):
    ts = 1_700_000_000
    arb_bridge = encode_across_v4(DEST_A, dest_chain=42161)
    other_recv = encode_across_v4(DEST_A, dest_chain=4663)
    det, _fake, owner = make_detector(
        tmp_path,
        {
            LEADER: [
                native(LEADER, DEST_A, wei(90), ts),
                native(LEADER, DEST_B, wei(100), ts + 1),
            ],
            DEST_A: [
                native(
                    DEST_A,
                    LIFI_DIAMOND_ARB,
                    wei(90),
                    ts + 10,
                    input=arb_bridge,
                    to_is_contract=True,
                )
            ],
            DEST_B: [
                native(
                    DEST_B,
                    LIFI_DIAMOND_ARB,
                    wei(100),
                    ts + 10,
                    input=other_recv,
                    to_is_contract=True,
                )
            ],
        },
        filled={DEST_A: True, DEST_B: True},
    )
    det.set_leader(LEADER)
    assert cand(owner, DEST_A)["lifecycle"] == "armed"
    assert cand(owner, DEST_A)["armed"] is True
    assert cand(owner, DEST_B)["lifecycle"] == "armed"
    assert cand(owner, DEST_B)["armed"] is True


def test_backfill_already_filled_arms_without_lifi_tx(tmp_path: Path):
    ts = 1_700_000_000
    det, _fake, owner = make_detector(
        tmp_path,
        {LEADER: [native(LEADER, DEST_A, wei(90), ts)]},
        filled={DEST_A: ts + 3_600},
    )
    det.set_leader(LEADER)
    row = cand(owner, DEST_A)
    assert row["lifecycle"] == "armed"
    assert row["armed"] is True
    assert row.get("bridge_tx") in (None, "")


def test_poll_since_uses_knobs_backfill_hours(tmp_path: Path):
    ts = 1_700_000_000
    owner = StateOwner(path=tmp_path / "state.json")
    owner.submit(SetKnobs(Knobs(backfill_hours=2)))
    owner.drain()
    seen: list[int] = []

    def fetch(_addr: str, since: int) -> list:
        seen.append(since)
        return [native(LEADER, DEST_A, wei(90), ts)]

    det = SprayDetector(
        state=owner,
        clock=Clock(wall=lambda: float(ts), monotonic=lambda: 0.0),
        fetch_leader_txs=fetch,
        across_filled=lambda _a: False,
        fetch_addr_txs=lambda _a, _s: [],
    )
    owner.submit(SetLeader(LEADER))
    owner.drain()
    det.poll()
    assert seen == [ts - 2 * 3600]


def test_backfill_hours_change_bypasses_leader_cache(tmp_path: Path):
    ts = 1_700_000_000
    owner = StateOwner(path=tmp_path / "state.json")
    owner.submit(SetLeader(LEADER))
    owner.submit(SetKnobs(Knobs(backfill_hours=6)))
    owner.drain()
    fund = native(LEADER, DEST_A, wei(90), ts)
    leader_calls: list[int] = []
    fake = FakeClock(wall=float(ts), monotonic=1_000.0)

    def fetch(_addr: str, since: int):
        leader_calls.append(since)
        return [fund]

    det = SprayDetector(
        state=owner,
        clock=Clock(wall=fake.wall, monotonic=fake.monotonic),
        fetch_leader_txs=fetch,
        fetch_addr_txs=lambda _a, _s: [],
        across_filled=lambda _a: False,
    )
    det.poll()
    assert len(leader_calls) == 1
    fake.advance(15.0)
    det.poll()
    assert len(leader_calls) == 1
    owner.submit(SetKnobs(Knobs(backfill_hours=2)))
    owner.drain()
    det.poll()
    assert len(leader_calls) == 2
    assert leader_calls[-1] == (ts + 15) - 2 * 3600


def test_shortening_backfill_does_not_disarm_armed(tmp_path: Path):
    ts = 1_700_000_000
    det, _fake, owner = make_detector(
        tmp_path,
        {LEADER: [native(LEADER, DEST_A, wei(90), ts)]},
        filled={DEST_A: ts + 1},
        wall=float(ts),
    )
    det.set_leader(LEADER)
    assert cand(owner, DEST_A)["lifecycle"] == "armed"
    owner.submit(SetKnobs(Knobs(backfill_hours=1)))
    owner.drain()
    det.poll()
    assert cand(owner, DEST_A)["lifecycle"] == "armed"
    assert cand(owner, DEST_A)["armed"] is True


def test_watching_across_expires_after_6h_ttl(tmp_path: Path):
    ts = 1_700_000_000
    det, fake, owner = make_detector(
        tmp_path,
        {LEADER: [native(LEADER, DEST_A, wei(90), ts)]},
        wall=float(ts),
    )
    det.set_leader(LEADER)
    assert cand(owner, DEST_A)["lifecycle"] == "armed"
    fake._wall = ts + WATCH_TTL_S
    det.poll()
    row = cand(owner, DEST_A)
    assert row["lifecycle"] == "armed"
    assert row["armed"] is True


def test_leader_change_drops_previous_swarm(tmp_path: Path):
    ts = 1_700_000_000
    new_leader = "0x1111111111111111111111111111111111111111"
    det, _fake, owner = make_detector(
        tmp_path,
        {
            LEADER: [native(LEADER, DEST_A, wei(90), ts)],
            new_leader: [native(new_leader, DEST_B, wei(110), ts + 5)],
        },
        filled={DEST_A: ts + 10},
    )
    det.set_leader(LEADER)
    assert cand(owner, DEST_A)["armed"] is True
    det.set_leader(new_leader)
    assert DEST_A.lower() not in owner.snapshot().candidates
    assert cand(owner, DEST_B)["lifecycle"] == "armed"
    assert cand(owner, DEST_B)["armed"] is True
    assert owner.snapshot().leader.lower() == new_leader


def test_curve_buy_on_dest_does_not_block_spray_arm(tmp_path: Path):
    ts = 1_700_000_000
    buy = SELECTOR_BUY + b"\x00" * 96
    det, _fake, owner = make_detector(
        tmp_path,
        {
            LEADER: [native(LEADER, DEST_A, wei(90), ts)],
            DEST_A: [
                native(
                    DEST_A,
                    CURVE,
                    wei(20),
                    ts + 20,
                    input=buy,
                    to_is_contract=True,
                    tx_hash="0x" + "59" * 32,
                )
            ],
        },
    )
    det.set_leader(LEADER)
    row = cand(owner, DEST_A)
    assert row["lifecycle"] == "armed"
    assert row["armed"] is True


def test_armed_row_stays_armed_when_later_poll_loses_fill_past_ttl(tmp_path: Path):
    ts = 1_700_000_000
    dest_txs = [
        native(
            DEST_A,
            LIFI_DIAMOND_ARB,
            wei(90),
            ts + 60,
            input=encode_across_v4(DEST_A, dest_chain=4663),
            to_is_contract=True,
            tx_hash="0x" + "b1" * 32,
        )
    ]
    filled: dict[str, bool | int] = {DEST_A.lower(): ts + 90}
    txs_by_addr = {
        LEADER: [native(LEADER, DEST_A, wei(90), ts)],
        DEST_A: dest_txs,
    }
    owner = StateOwner(path=tmp_path / "state.json")
    fake = FakeClock(wall=float(ts), monotonic=0.0)

    def fetch(addr: str, _since: int) -> list[ArbTx]:
        return list(txs_by_addr.get(addr) or txs_by_addr.get(addr.lower(), []))

    def across(addr: str) -> bool | int:
        return filled.get(addr.lower(), False)

    det = SprayDetector(
        state=owner,
        clock=Clock(wall=fake.wall, monotonic=fake.monotonic),
        fetch_leader_txs=fetch,
        across_filled=across,
    )
    det.set_leader(LEADER)
    assert cand(owner, DEST_A)["lifecycle"] == "armed"
    assert cand(owner, DEST_A)["armed"] is True

    filled[DEST_A.lower()] = False
    dest_txs[:] = [
        native(
            DEST_A,
            LIFI_DIAMOND_ARB,
            wei(90),
            ts + 60,
            input=encode_across_v4(DEST_A, dest_chain=42161),
            to_is_contract=True,
            tx_hash="0x" + "c1" * 32,
        )
    ]
    fake._wall = ts + WATCH_TTL_S
    det.poll()
    row = cand(owner, DEST_A)
    assert row["lifecycle"] == "armed"
    assert row["armed"] is True


def test_attempted_row_stays_attempted_when_later_poll_loses_fill_past_ttl(
    tmp_path: Path,
):
    ts = 1_700_000_000
    filled: dict[str, bool | int] = {DEST_A.lower(): ts + 90}
    txs_by_addr = {
        LEADER: [native(LEADER, DEST_A, wei(90), ts)],
        DEST_A: [
            native(
                DEST_A,
                LIFI_DIAMOND_ARB,
                wei(90),
                ts + 60,
                input=encode_across_v4(DEST_A, dest_chain=4663),
                to_is_contract=True,
                tx_hash="0x" + "b1" * 32,
            )
        ],
    }
    owner = StateOwner(path=tmp_path / "state.json")
    fake = FakeClock(wall=float(ts), monotonic=0.0)

    def fetch(addr: str, _since: int) -> list[ArbTx]:
        return list(txs_by_addr.get(addr) or txs_by_addr.get(addr.lower(), []))

    def across(addr: str) -> bool | int:
        return filled.get(addr.lower(), False)

    det = SprayDetector(
        state=owner,
        clock=Clock(wall=fake.wall, monotonic=fake.monotonic),
        fetch_leader_txs=fetch,
        across_filled=across,
    )
    det.set_leader(LEADER)
    owner.submit(
        UpsertCandidate(
            addr=DEST_A,
            leader=LEADER,
            lifecycle="attempted",
            armed=True,
        )
    )
    owner.drain()
    assert cand(owner, DEST_A)["lifecycle"] == "attempted"

    filled[DEST_A.lower()] = False
    fake._wall = ts + WATCH_TTL_S
    det.poll()
    row = cand(owner, DEST_A)
    assert row["lifecycle"] == "attempted"
    assert row["armed"] is True


def test_leader_a_to_b_to_a_rearms_from_fresh_scan(tmp_path: Path):
    ts = 1_700_000_000
    leader_b = "0x1111111111111111111111111111111111111111"
    det, _fake, owner = make_detector(
        tmp_path,
        {
            LEADER: [native(LEADER, DEST_A, wei(90), ts)],
            leader_b: [native(leader_b, DEST_B, wei(110), ts + 5)],
        },
        filled={DEST_A: ts + 10},
    )
    det.set_leader(LEADER)
    assert cand(owner, DEST_A)["armed"] is True
    det.set_leader(leader_b)
    assert DEST_A.lower() not in owner.snapshot().candidates
    assert DEST_B.lower() in owner.snapshot().candidates
    det.set_leader(LEADER)
    row = cand(owner, DEST_A)
    assert row["lifecycle"] == "armed"
    assert row["armed"] is True
    assert DEST_B.lower() not in owner.snapshot().candidates


def test_same_leader_paste_keeps_armed_swarm(tmp_path: Path):
    ts = 1_700_000_000
    det, _fake, owner = make_detector(
        tmp_path,
        {LEADER: [native(LEADER, DEST_A, wei(90), ts)]},
        filled={DEST_A: ts + 10},
    )
    det.set_leader(LEADER)
    assert cand(owner, DEST_A)["armed"] is True
    det.set_leader(LEADER)
    assert cand(owner, DEST_A)["armed"] is True
    assert cand(owner, DEST_A)["lifecycle"] == "armed"


def test_same_leader_paste_drops_leftover_other_leader_rows(tmp_path: Path):
    ts = 1_700_000_000
    stale = "0x1111111111111111111111111111111111111111"
    det, _fake, owner = make_detector(
        tmp_path,
        {LEADER: [native(LEADER, DEST_A, wei(90), ts)]},
        filled={DEST_A: ts + 10},
    )
    det.set_leader(LEADER)
    assert cand(owner, DEST_A)["armed"] is True
    owner.submit(
        UpsertCandidate(
            addr=DEST_B,
            leader=stale,
            lifecycle="armed",
            armed=True,
        )
    )
    owner.drain()
    owner.submit(DisarmCandidate(DEST_B))
    owner.drain()
    assert cand(owner, DEST_B)["lifecycle"] == "disarmed"
    det.set_leader(LEADER)
    assert cand(owner, DEST_A)["armed"] is True
    assert DEST_B.lower() not in owner.snapshot().candidates


def test_poll_drops_candidates_not_matching_current_leader(tmp_path: Path):
    ts = 1_700_000_000
    stale = "0x1111111111111111111111111111111111111111"
    det, _fake, owner = make_detector(
        tmp_path,
        {LEADER: [native(LEADER, DEST_A, wei(90), ts)]},
        filled={DEST_A: ts + 10},
    )
    det.set_leader(LEADER)
    owner.submit(
        UpsertCandidate(
            addr=DEST_B,
            leader=stale,
            lifecycle="disarmed",
            armed=False,
        )
    )
    owner.drain()
    det.poll()
    assert cand(owner, DEST_A)["armed"] is True
    assert DEST_B.lower() not in owner.snapshot().candidates


def test_leader_change_without_scan_drops_old_swarm(tmp_path: Path):
    ts = 1_700_000_000
    new_leader = "0x1111111111111111111111111111111111111111"
    det, _fake, owner = make_detector(
        tmp_path,
        {LEADER: [native(LEADER, DEST_A, wei(90), ts)]},
        filled={DEST_A: ts + 10},
    )
    det.set_leader(LEADER)
    assert cand(owner, DEST_A)["armed"] is True
    det.set_leader(new_leader, scan=False)
    assert DEST_A.lower() not in owner.snapshot().candidates
    assert owner.snapshot().candidates == {}
    assert owner.snapshot().leader.lower() == new_leader


def test_disarmed_row_is_not_rearmed_on_poll(tmp_path: Path):
    ts = 1_700_000_000
    det, _fake, owner = make_detector(
        tmp_path,
        {LEADER: [native(LEADER, DEST_A, wei(90), ts)]},
        filled={DEST_A: ts + 1},
    )
    det.set_leader(LEADER)
    assert cand(owner, DEST_A)["armed"] is True
    owner.submit(DisarmCandidate(DEST_A))
    owner.drain()
    det.poll()
    row = cand(owner, DEST_A)
    assert row["lifecycle"] == "disarmed"
    assert row["armed"] is False


def test_set_leader_without_scan_records_leader_and_does_not_fetch(tmp_path: Path):
    calls: list[str] = []

    def fetch(addr: str, _since: int) -> list:
        calls.append(addr)
        return []

    owner = StateOwner(path=tmp_path / "state.json")
    det = SprayDetector(
        state=owner,
        clock=Clock(),
        fetch_leader_txs=fetch,
        across_filled=lambda _addr: False,
    )
    det.set_leader(LEADER, scan=False)
    assert owner.snapshot().leader.lower() == LEADER.lower()
    assert calls == []


def test_blockscout_fetch_leader_txs_uses_arb_v2_json_without_network(tmp_path: Path):
    page = json.loads((FIXTURES / "leader_from_page.json").read_text())
    urls: list[str] = []

    def get_json(url: str):
        urls.append(url)
        return page

    client = BlockscoutClient(
        arb_base="https://arb.example/api/v2",
        rh_base="https://rh.example/api/v2",
        get_json=get_json,
    )
    txs = client.fetch_leader_txs(LEADER, 0)
    assert urls and "arb.example" in urls[0]
    assert "/addresses/" in urls[0]
    assert "filter=from" in urls[0]
    assert LEADER.lower() in urls[0].lower()
    assert txs[0].value == wei(90)
    assert classify_native_out(txs[0]) == "watching_across"


def test_across_filled_uses_rh_blockscout_incoming_native():
    urls: list[str] = []

    def get_json(url: str):
        urls.append(url)
        return {
            "items": [
                {
                    "hash": "0x" + "ab" * 32,
                    "timestamp": 1_700_000_090,
                    "from": {"hash": "0x" + "11" * 20, "is_contract": True},
                    "to": {"hash": DEST_A, "is_contract": False},
                    "value": "90000000000000000",
                    "raw_input": "0x",
                }
            ]
        }

    client = BlockscoutClient(
        arb_base="https://arb.example/api/v2",
        rh_base="https://rh.example/api/v2",
        get_json=get_json,
    )
    filled = client.across_filled(DEST_A)
    assert urls and "rh.example" in urls[0]
    assert DEST_A.lower() in urls[0].lower()
    assert filled == 1_700_000_090
    assert "filter=to" in urls[0]


def test_leader_fetch_follows_next_page_params():
    page1 = {
        "items": [
            {
                "hash": "0x" + "11" * 32,
                "timestamp": 1_700_000_100,
                "from": {"hash": LEADER, "is_contract": False},
                "to": {"hash": DEST_A, "is_contract": False},
                "value": "90000000000000000",
                "raw_input": "0x",
            }
        ],
        "next_page_params": {"block_number": 99, "index": 1, "items_count": 50},
    }
    page2 = {
        "items": [
            {
                "hash": "0x" + "22" * 32,
                "timestamp": 1_700_000_090,
                "from": {"hash": LEADER, "is_contract": False},
                "to": {"hash": DEST_B, "is_contract": False},
                "value": "110000000000000000",
                "raw_input": "0x",
            }
        ],
        "next_page_params": None,
    }
    urls: list[str] = []

    def get_json(url: str):
        urls.append(url)
        return page2 if "block_number=99" in url else page1

    client = BlockscoutClient(
        arb_base="https://arb.example/api/v2",
        rh_base="https://rh.example/api/v2",
        get_json=get_json,
    )
    txs = client.fetch_leader_txs(LEADER, 0)
    assert len(urls) == 2
    assert "filter=from" in urls[0]
    assert "block_number=99" in urls[1]
    assert [tx.to.lower() for tx in txs] == [DEST_A.lower(), DEST_B.lower()]


def test_leader_fetch_stops_paging_once_a_page_is_older_than_since():
    page_new = {
        "items": [
            {
                "hash": "0x" + "11" * 32,
                "timestamp": 1_700_000_200,
                "from": {"hash": LEADER, "is_contract": False},
                "to": {"hash": DEST_A, "is_contract": False},
                "value": "90000000000000000",
                "raw_input": "0x",
            }
        ],
        "next_page_params": {"block_number": 50, "index": 0, "items_count": 50},
    }
    page_old = {
        "items": [
            {
                "hash": "0x" + "22" * 32,
                "timestamp": 1_000,
                "from": {"hash": LEADER, "is_contract": False},
                "to": {"hash": DEST_B, "is_contract": False},
                "value": "90000000000000000",
                "raw_input": "0x",
            }
        ],
        "next_page_params": {"block_number": 1, "index": 0, "items_count": 50},
    }
    urls: list[str] = []

    def get_json(url: str):
        urls.append(url)
        return page_old if "block_number=50" in url else page_new

    client = BlockscoutClient(
        arb_base="https://arb.example/api/v2",
        rh_base="https://rh.example/api/v2",
        get_json=get_json,
    )
    txs = client.fetch_leader_txs(LEADER, since=1_700_000_000)
    assert [tx.to.lower() for tx in txs] == [DEST_A.lower()]
    assert len(urls) == 2
    assert all("block_number=1" not in url for url in urls)


def test_leader_fetch_stops_at_page_cap():
    urls: list[str] = []

    def get_json(url: str):
        urls.append(url)
        return {
            "items": [],
            "next_page_params": {"block_number": len(urls), "index": 0, "items_count": 50},
        }

    client = BlockscoutClient(
        arb_base="https://arb.example/api/v2",
        rh_base="https://rh.example/api/v2",
        get_json=get_json,
    )
    assert client.fetch_leader_txs(LEADER, 0) == []
    assert len(urls) == ADDR_TX_PAGE_CAP


def test_across_filled_false_when_no_incoming_native():
    client = BlockscoutClient(
        arb_base="https://arb.example/api/v2",
        rh_base="https://rh.example/api/v2",
        get_json=lambda _url: {"items": []},
    )
    assert client.across_filled(DEST_A) is False


def test_ingest_never_fetches_dest_or_fill_even_with_cached_bridge(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    fake = FakeClock(wall=1_700_000_000.0, monotonic=1_000.0)
    owner.submit(SetLeader(LEADER))
    owner.submit(
        UpsertCandidate(
            addr=DEST_A,
            leader=LEADER,
            arm_eth=0.09,
            lifecycle="watching_across",
            armed=False,
            bridge_tx="0x" + "cd" * 32,
            watching_since=1_700_000_000.0,
        )
    )
    owner.drain()

    fund = ArbTx(
        tx_hash="0x" + "11" * 32,
        from_=LEADER,
        to=DEST_A,
        value=wei(90),
        timestamp=1_700_000_000,
    )
    dest_calls: list[str] = []
    fill_calls: list[str] = []

    def fetch_addr(addr: str, since: int):
        dest_calls.append(addr)
        return []

    det = SprayDetector(
        state=owner,
        clock=Clock(wall=fake.wall, monotonic=fake.monotonic),
        fetch_leader_txs=lambda _l, _s: [fund],
        fetch_addr_txs=fetch_addr,
        across_filled=lambda addr: (fill_calls.append(addr), False)[1],
    )
    det.poll()
    assert dest_calls == []
    assert fill_calls == []
    assert cand(owner, DEST_A)["lifecycle"] == "armed"
    assert cand(owner, DEST_A)["bridge_tx"] == "0x" + "cd" * 32


def test_stale_dest_is_not_polled_for_lifi(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    fake = FakeClock(wall=1_700_000_000.0, monotonic=1_000.0)
    owner.submit(SetLeader(LEADER))
    owner.drain()
    fund = ArbTx(
        tx_hash="0x" + "11" * 32,
        from_=LEADER,
        to=DEST_A,
        value=wei(90),
        timestamp=1_700_000_000 - 7200,
    )
    calls: list[str] = []
    det = SprayDetector(
        state=owner,
        clock=Clock(wall=fake.wall, monotonic=fake.monotonic),
        fetch_leader_txs=lambda _l, _s: [fund],
        fetch_addr_txs=lambda addr, _s: (calls.append(addr), [])[1],
        across_filled=lambda _a: False,
    )
    det.poll()
    assert cand(owner, DEST_A)["lifecycle"] == "armed"
    assert calls == []
    fake.advance(60.0)
    det.poll()
    assert calls == []


def test_leader_pages_skip_until_60s_dest_poll_stays_every_scan(tmp_path: Path):
    """After the first leader walk, 15s detect ticks must not re-page the funder."""
    owner = StateOwner(path=tmp_path / "state.json")
    fake = FakeClock(wall=1_700_000_000.0, monotonic=1_000.0)
    owner.submit(SetLeader(LEADER))
    owner.drain()
    fund = ArbTx(
        tx_hash="0x" + "11" * 32,
        from_=LEADER,
        to=DEST_A,
        value=wei(90),
        timestamp=1_700_000_000,
    )
    leader_calls: list[str] = []
    dest_calls: list[str] = []

    det = SprayDetector(
        state=owner,
        clock=Clock(wall=fake.wall, monotonic=fake.monotonic),
        fetch_leader_txs=lambda addr, _s: (leader_calls.append(addr), [fund])[1],
        fetch_addr_txs=lambda addr, _s: (dest_calls.append(addr), [])[1],
        across_filled=lambda _a: False,
    )

    det.poll()
    assert leader_calls == [LEADER]
    assert dest_calls == []

    fake.advance(15.0)
    det.poll()
    assert leader_calls == [LEADER], "second 15s tick must reuse the leader cache"
    assert dest_calls == []

    fake.advance(LEADER_REFRESH_S - 15.0)
    det.poll()
    assert leader_calls == [LEADER, LEADER]


def test_leftover_watching_across_promotes_without_fill(tmp_path: Path):
    ts = 1_700_000_000
    owner = StateOwner(path=tmp_path / "state.json")
    fake = FakeClock(wall=float(ts), monotonic=0.0)
    owner.submit(SetLeader(LEADER))
    owner.submit(
        UpsertCandidate(
            addr=DEST_A,
            leader=LEADER,
            arm_eth=0.09,
            lifecycle="watching_across",
            armed=False,
            watching_since=float(ts),
        )
    )
    owner.drain()
    fill_calls: list[str] = []
    det = SprayDetector(
        state=owner,
        clock=Clock(wall=fake.wall, monotonic=fake.monotonic),
        fetch_leader_txs=lambda _l, _s: [native(LEADER, DEST_A, wei(90), ts)],
        fetch_addr_txs=lambda _a, _s: [],
        across_filled=lambda addr: (fill_calls.append(addr), False)[1],
    )
    det.poll()
    assert cand(owner, DEST_A)["lifecycle"] == "armed"
    assert cand(owner, DEST_A)["armed"] is True
    assert fill_calls == []


def test_watching_across_not_in_scan_expires_after_ttl(tmp_path: Path):
    ts = 1_700_000_000
    owner = StateOwner(path=tmp_path / "state.json")
    fake = FakeClock(wall=float(ts), monotonic=0.0)
    owner.submit(SetLeader(LEADER))
    owner.submit(
        UpsertCandidate(
            addr=DEST_A,
            leader=LEADER,
            arm_eth=0.09,
            lifecycle="watching_across",
            armed=False,
            watching_since=float(ts),
        )
    )
    owner.drain()
    det = SprayDetector(
        state=owner,
        clock=Clock(wall=fake.wall, monotonic=fake.monotonic),
        fetch_leader_txs=lambda _l, _s: [],
        fetch_addr_txs=lambda _a, _s: [],
        across_filled=lambda _a: False,
    )
    det.poll()
    assert cand(owner, DEST_A)["lifecycle"] == "watching_across"
    fake._wall = ts + WATCH_TTL_S
    det.poll()
    row = cand(owner, DEST_A)
    assert row["lifecycle"] == "expired"
    assert row["armed"] is False


def test_new_leader_paste_fetches_immediately(tmp_path: Path):
    ts = 1_700_000_000
    new_leader = "0x1111111111111111111111111111111111111111"
    leader_calls: list[str] = []
    txs = {
        LEADER.lower(): [native(LEADER, DEST_A, wei(90), ts)],
        new_leader.lower(): [native(new_leader, DEST_B, wei(110), ts)],
    }

    def fetch(addr: str, _since: int) -> list[ArbTx]:
        leader_calls.append(addr)
        return list(txs.get(addr.lower(), []))

    owner = StateOwner(path=tmp_path / "state.json")
    fake = FakeClock(wall=float(ts), monotonic=0.0)
    det = SprayDetector(
        state=owner,
        clock=Clock(wall=fake.wall, monotonic=fake.monotonic),
        fetch_leader_txs=fetch,
        fetch_addr_txs=lambda _a, _s: [],
        across_filled=lambda _a: False,
    )
    det.set_leader(LEADER)
    assert [a.lower() for a in leader_calls] == [LEADER.lower()]
    det.set_leader(new_leader)
    assert [a.lower() for a in leader_calls] == [LEADER.lower(), new_leader.lower()]


def _client(get_json, rh_balance=None) -> BlockscoutClient:
    return BlockscoutClient(
        arb_base="https://arb.example/api/v2",
        rh_base="https://rh.example/api/v2",
        get_json=get_json,
        rh_balance=rh_balance,
    )


def test_balance_below_floor_skips_the_explorer_entirely():
    calls: list[str] = []

    def get_json(url: str):
        calls.append(url)
        return {"items": []}

    client = _client(get_json, rh_balance=lambda _a: ACROSS_MIN_FILL_WEI - 1)
    assert client.across_filled(DEST_A) is False
    assert calls == []


def test_funded_balance_arms_even_when_explorer_is_unreachable():
    def get_json(_url: str):
        raise WarmPathError("warm fetch failed: HTTPStatusError")

    client = _client(get_json, rh_balance=lambda _a: ACROSS_MIN_FILL_WEI)
    assert client.across_filled(DEST_A) is True


def test_funded_balance_prefers_explorer_timestamp_when_available():
    page = {
        "items": [
            {
                "hash": "0x" + "ab" * 32,
                "timestamp": 1_700_000_090,
                "from": {"hash": LEADER},
                "to": {"hash": DEST_A},
                "value": "90000000000000000",
                "raw_input": "0x",
            }
        ]
    }
    client = _client(lambda _url: page, rh_balance=lambda _a: ACROSS_MIN_FILL_WEI)
    assert client.across_filled(DEST_A) == 1_700_000_090


def test_cloudflare_challenge_is_an_error_not_an_unfunded_wallet():
    """The 403 that made `across_filled` always False must surface as an error."""

    def get_json(_url: str):
        raise WarmPathError("warm fetch failed: HTTPStatusError")

    client = _client(get_json)
    with pytest.raises(WarmPathError):
        client.across_filled(DEST_A)
    with pytest.raises(WarmPathError):
        client.fetch_leader_txs(LEADER, 0)


def test_leader_fetch_failure_leaves_candidates_untouched_and_flags_degraded(
    tmp_path: Path,
):
    owner = StateOwner(path=tmp_path / "state.json")
    fake = FakeClock(wall=1_700_000_000.0)
    owner.submit(
        UpsertCandidate(
            addr=DEST_A,
            leader=LEADER,
            arm_eth=0.09,
            lifecycle="armed",
            armed=True,
            watching_since=1_700_000_000.0,
        )
    )
    owner.drain()

    def boom(_leader: str, _since: int):
        raise WarmPathError("warm fetch failed: ConnectError")

    det = SprayDetector(
        state=owner,
        clock=Clock(wall=fake.wall, monotonic=fake.monotonic),
        fetch_leader_txs=boom,
        across_filled=lambda _a: False,
    )
    owner.submit(SetLeader(LEADER))
    owner.drain()
    det.poll()
    assert det.last_warm_error is not None
    assert cand(owner, DEST_A)["armed"] is True
    assert cand(owner, DEST_A)["lifecycle"] == "armed"


def test_parse_blockscout_leader_page_keeps_band_eoa_only():
    page = json.loads((FIXTURES / "leader_from_page.json").read_text())
    txs = parse_blockscout_items(page["items"])
    classified = [classify_native_out(tx) for tx in txs]
    assert classified == ["watching_across", "watching_across", None, None]
    assert txs[0].value == wei(90)
    assert txs[0].to.lower() == DEST_A
    assert txs[0].timestamp == int(
        datetime(2026, 8, 28, 16, 10, 0, tzinfo=timezone.utc).timestamp()
    )
