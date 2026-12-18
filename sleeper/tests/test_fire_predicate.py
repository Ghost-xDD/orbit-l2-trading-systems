"""Shadow fire predicate: armed launchAndBuy schedules; ordinary buys do not."""

from __future__ import annotations

import inspect
import json
from pathlib import Path

from dataclasses import replace

from eth_utils import keccak, to_checksum_address

from clock import Clock, FakeClock
from feed import FeedBatch, FeedTx
from fire import ShadowFire
from pons import (
    LIVE_FEE_POLICY,
    SELECTOR_BUY,
    SnipeTerms,
    decode_launch_and_buy,
    encode_launch_and_buy,
)
from state import (
    SKIPPED_GRADUATION,
    SKIPPED_HAIRCUT,
    SKIPPED_NO_FUNDS,
    SKIPPED_PAUSED,
    SKIPPED_SNIPE_TAX,
    Knobs,
    SetKnobs,
    SetMaster,
    StateOwner,
)

FIXTURES = Path(__file__).parent / "fixtures"
OUR_WALLET = "0x1111111111111111111111111111111111111111"
FEED_ENVELOPE = FIXTURES / "feed" / "envelope_signed_tx.json"


def _cohort(name: str) -> dict:
    return json.loads((FIXTURES / name / "cohort.json").read_text())


def _hex_input(value: str) -> bytes:
    text = value[2:] if value.startswith("0x") else value
    return bytes.fromhex(text)


def feed_tx_from_cohort_launch(cohort: dict) -> FeedTx:
    return FeedTx(
        tx_hash=cohort["launch_tx"],
        from_=to_checksum_address(cohort["from"]),
        to=to_checksum_address(cohort["to"]),
        input=_hex_input(cohort["launch_input"]),
        value=int(cohort["launch_value"]),
    )


def feed_tx_from_follow(row: dict) -> FeedTx:
    return FeedTx(
        tx_hash=row["tx"],
        from_=to_checksum_address(row["from"]),
        to=to_checksum_address(row["to"]),
        input=_hex_input(row["input"]),
        value=int(row["value"]),
    )


def launch_batch(cohort: dict, *, catchup: bool = False, never_send: bool = False) -> FeedBatch:
    return FeedBatch(
        sequence=int(cohort["block"]),
        block_number=int(cohort["block"]),
        timestamp=int(cohort["timestamp"]),
        txs=(feed_tx_from_cohort_launch(cohort),),
        catchup=catchup,
        never_send=never_send,
    )


def follow_batch(cohort: dict, row: dict) -> FeedBatch:
    return FeedBatch(
        sequence=int(row["block"]),
        block_number=int(row["block"]),
        timestamp=int(row["timestamp"]),
        txs=(feed_tx_from_follow(row),),
    )


def make_fire(
    tmp_path: Path,
    *,
    armed: set[str] | None = None,
    master: str = "armed",
    balance_wei: int = 10**18,
    fake: FakeClock | None = None,
    get_block=None,
    snipe_terms: SnipeTerms | None = None,
    sleeper_eoa: str = OUR_WALLET,
    clock_offset_ms: float = 0.0,
    live: bool = False,
    private_key: str | None = None,
    broadcast=None,
) -> tuple[ShadowFire, FakeClock, StateOwner]:
    owner = StateOwner(path=tmp_path / "state.json")
    if master == "armed":
        owner.submit(SetMaster("armed"))
        owner.drain()
    fake = fake or FakeClock(wall=0.0, monotonic=0.0)
    clock = Clock(wall=fake.wall, monotonic=fake.monotonic)
    fire = ShadowFire(
        state=owner,
        clock=clock,
        fee_policy=LIVE_FEE_POLICY,
        snipe_terms=snipe_terms or SnipeTerms(start_bps=9900, seconds=3),
        sleeper_eoa=sleeper_eoa,
        armed={to_checksum_address(a) for a in (armed or set())},
        balance_wei=balance_wei,
        get_block=get_block,
        clock_offset_ms=clock_offset_ms,
        live=live,
        private_key=private_key,
        broadcast=broadcast,
    )
    return fire, fake, owner


def arm_clock(fake: FakeClock, timestamp: int) -> None:
    fake._wall = float(timestamp)
    fake._monotonic = 0.0


def test_fee_policy_is_required_and_has_no_term_default():
    param = inspect.signature(ShadowFire.__init__).parameters["fee_policy"]
    assert param.default is inspect.Parameter.empty


def test_armed_launch_and_buy_creates_pending_launch(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, _owner = make_fire(tmp_path, armed={cohort["from"]})
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    pending = fire.pending_launches
    assert len(pending) == 1
    launch = pending[0]
    assert launch.leader_tx_hash == cohort["launch_tx"]
    assert launch.target == cohort["timestamp"] + 1.025
    assert launch.deadline == cohort["timestamp"] + 1.250
    assert launch.token.lower() == cohort["token"].lower()
    assert launch.curve.lower() == cohort["curve"].lower()
    assert fire.intents == []


def test_denied_live_claim_rolls_back_the_reserved_nonce(tmp_path: Path):
    """A live launch denied by claim_attempt must not leak the nonce it reserved.

    `_try_shadow` reserves before it claims, so a `skipped:position_open` denial
    used to leave `nonce.next` one ahead of the chain. The next live send then
    signed a nonce the chain would never reach and sat unmined behind the gap.
    """
    cohort = _cohort("flockfall")
    sends: list[bytes] = []
    fire, fake, owner = make_fire(
        tmp_path,
        armed={cohort["from"]},
        live=True,
        private_key="0x" + "11" * 32,
        broadcast=sends.append,
    )
    owner.claim_attempt("0x" + "bb" * 32, raw_tx=b"\x01", nonce=owner.reserve())
    before = owner.peek_next()

    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()

    assert sends == []
    assert owner.snapshot().tape[-1].reason == "skipped:position_open"
    assert owner.peek_next() == before


def test_unarmed_launch_and_buy_does_not_schedule(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, _owner = make_fire(tmp_path, armed=set())
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    assert fire.pending_launches == []
    assert fire.intents == []


def test_ordinary_curve_buy_from_armed_sleeper_is_not_a_launch(tmp_path: Path):
    cohort = _cohort("flockfall")
    row = cohort["follow_curve_txs"][0]
    fire, fake, _owner = make_fire(tmp_path, armed={row["from"], cohort["from"]})
    arm_clock(fake, row["timestamp"])
    fire.on_batch(follow_batch(cohort, row))
    assert fire.pending_launches == []
    assert fire.intents == []


def test_catchup_never_send_updates_model_but_does_not_shadow(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, owner = make_fire(tmp_path, armed={cohort["from"]})
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort, catchup=True, never_send=True))
    assert fire.pending_launches
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert fire.intents == []
    assert cohort["launch_tx"] in owner.snapshot().attempted
    assert owner.snapshot().pending_entry is None
    claim = owner.claim_attempt(cohort["launch_tx"])
    assert claim.send_permitted is False
    assert claim.already_attempted is True


def test_late_catchup_never_send_records_attempted_without_shadow(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, owner = make_fire(tmp_path, armed={cohort["from"]})
    arm_clock(fake, cohort["timestamp"] + 1.250)
    fire.on_batch(launch_batch(cohort, catchup=True, never_send=True))
    fire.tick()
    assert fire.intents == []
    assert cohort["launch_tx"] in owner.snapshot().attempted
    assert owner.snapshot().pending_entry is None
    claim = owner.claim_attempt(cohort["launch_tx"])
    assert claim.send_permitted is False
    assert claim.already_attempted is True


def test_ingest_persists_watermark_restart_overlap_is_catchup(tmp_path: Path):
    fire, _fake, owner = make_fire(tmp_path, armed=set())
    live = fire.ingest(FEED_ENVELOPE.read_text())
    assert live and not live[0].catchup
    assert owner.snapshot().feed_watermark == 48_462_964
    fire2, _fake2, _owner2 = make_fire(tmp_path, armed=set())
    assert fire2.cursor.watermark == 48_462_964
    again = fire2.ingest(FEED_ENVELOPE.read_text())
    assert again and again[0].catchup is True
    assert again[0].never_send is True


def test_ingest_goes_through_feed_cursor_not_parse_alone(tmp_path: Path):
    fire, _fake, _owner = make_fire(tmp_path, armed=set())
    frame = FEED_ENVELOPE.read_text()
    fire.ingest(frame)
    assert fire.cursor.watermark == 48_462_964
    fire.ingest(frame)
    assert fire.cursor.watermark == 48_462_964
    assert fire.pending_launches == []
    assert fire.intents == []


def test_non_eth_pair_token_does_not_schedule(tmp_path: Path):
    cohort = _cohort("flockfall")
    call = decode_launch_and_buy(_hex_input(cohort["launch_input"]))
    assert call is not None
    pair = "0x1111111111111111111111111111111111111111"
    mutated = encode_launch_and_buy(replace(call, pair_token=pair))
    tx = FeedTx(
        tx_hash=cohort["launch_tx"],
        from_=to_checksum_address(cohort["from"]),
        to=to_checksum_address(cohort["to"]),
        input=mutated,
        value=int(cohort["launch_value"]),
    )
    batch = FeedBatch(
        sequence=int(cohort["block"]),
        block_number=int(cohort["block"]),
        timestamp=int(cohort["timestamp"]),
        txs=(tx,),
    )
    fire, fake, _owner = make_fire(tmp_path, armed={cohort["from"]})
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(batch)
    assert fire.pending_launches == []


def test_paused_tapes_skipped_paused_and_keeps_scanning(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, owner = make_fire(tmp_path, armed={cohort["from"]}, master="paused")
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    assert fire.pending_launches
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert fire.intents == []
    tape = owner.snapshot().tape
    assert tape[-1].reason == SKIPPED_PAUSED
    assert tape[-1].leader_tx_hash == cohort["launch_tx"]
    fire.on_batch(follow_batch(cohort, cohort["follow_curve_txs"][0]))
    assert fire.pending_launches


def test_paused_tapes_skipped_paused_once_then_unpause_shadows(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, owner = make_fire(tmp_path, armed={cohort["from"]}, master="paused")
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    fire.tick()
    assert [row.reason for row in owner.snapshot().tape] == [SKIPPED_PAUSED]
    assert fire.intents == []
    assert fire.pending_launches

    owner.submit(SetMaster("armed"))
    owner.drain()
    fire.tick()
    assert len(fire.intents) == 1
    assert fire.intents[0].leader_tx_hash == cohort["launch_tx"]
    assert fire.pending_launches == []


def test_high_snipe_terms_tapes_skipped_snipe_tax_without_intent(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, owner = make_fire(
        tmp_path,
        armed={cohort["from"]},
        snipe_terms=SnipeTerms(start_bps=9900, seconds=14),
    )
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert fire.intents == []
    assert fire.pending_launches == []
    tape = owner.snapshot().tape
    assert [row.reason for row in tape] == [SKIPPED_SNIPE_TAX]
    assert tape[-1].leader_tx_hash == cohort["launch_tx"]


def test_haircut_over_cap_tapes_skipped_haircut_without_intent(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, owner = make_fire(tmp_path, armed={cohort["from"]})
    owner.submit(SetKnobs(Knobs(max_snipe_tax_bps=700, max_total_haircut_bps=650)))
    owner.drain()
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert fire.intents == []
    assert fire.pending_launches == []
    assert [row.reason for row in owner.snapshot().tape] == [SKIPPED_HAIRCUT]


def test_near_graduation_tapes_skipped_graduation_without_intent(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, owner = make_fire(tmp_path, armed={cohort["from"]})
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    pending = fire.pending_launches[0]
    pending.model.real_quote_reserve = pending.model.graduation_threshold - 10**15
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert fire.intents == []
    assert fire.pending_launches == []
    assert [row.reason for row in owner.snapshot().tape] == [SKIPPED_GRADUATION]


def test_no_funds_tapes_skipped_no_funds(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, owner = make_fire(
        tmp_path, armed={cohort["from"]}, balance_wei=0
    )
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert fire.intents == []
    assert owner.snapshot().tape[-1].reason == SKIPPED_NO_FUNDS


def test_shadow_intent_is_unsigned_curve_buy_without_claiming_raw(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, owner = make_fire(tmp_path, armed={cohort["from"]})
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert len(fire.intents) == 1
    intent = fire.intents[0]
    assert intent.to.lower() == cohort["curve"].lower()
    assert intent.value == 20_000_000_000_000_000
    assert intent.data[:4] == SELECTOR_BUY
    assert intent.predicted_snipe_bps == 618
    assert intent.predicted_out > 0
    assert intent.min_tokens_out == intent.predicted_out * 80 // 100
    assert intent.detect_source == "feed"
    snap = owner.snapshot()
    assert cohort["launch_tx"] in snap.attempted
    assert snap.pending_entry is not None
    assert snap.pending_entry.raw_tx is None
    assert snap.pending_entry.nonce is None
    assert fire.intents[0].data[4:]


def test_live_fire_broadcasts_signed_raw_once(tmp_path: Path):
    cohort = _cohort("flockfall")
    sent: list[bytes] = []

    def broadcast(raw: bytes) -> None:
        sent.append(raw)

    fire, fake, owner = make_fire(tmp_path, armed={cohort["from"]})
    fire.live = True
    fire.private_key = "0x" + "11" * 32
    fire.broadcast = broadcast
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert len(fire.intents) == 1
    assert len(sent) == 1
    assert sent[0]
    snap = owner.snapshot()
    assert snap.pending_entry is not None
    assert snap.pending_entry.raw_tx == sent[0]
    assert snap.pending_entry.nonce is not None


def test_live_broadcast_error_does_not_kill_tick(tmp_path: Path):
    """A sequencer 'nonce too low' must not take down sleeper.service.

    Live 2026-08-29 15:38 the exception escaped `_try_shadow` and systemd
    restarted the desk with a ghost pending_entry on disk.
    """

    def boom(_raw: bytes) -> None:
        raise RuntimeError("nonce too low: tx: 25 state: 26")

    cohort = _cohort("flockfall")
    fire, fake, owner = make_fire(tmp_path, armed={cohort["from"]})
    fire.live = True
    fire.private_key = "0x" + "11" * 32
    fire.broadcast = boom
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert owner.snapshot().pending_entry is not None
    assert owner.peek_next() == 1


def test_live_entry_persists_plan_with_hash_and_predicted_deadline(tmp_path: Path):
    cohort = _cohort("flockfall")
    sends: list[bytes] = []
    fire, fake, owner = make_fire(
        tmp_path,
        armed={cohort["from"]},
        live=True,
        private_key="0x" + "11" * 32,
        broadcast=sends.append,
    )
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()

    assert len(sends) == 1
    plan = owner.snapshot().pending_entry.plan
    assert plan is not None
    assert plan.entry_tx_hash == "0x" + keccak(sends[0]).hex()
    assert plan.launch_ts == cohort["timestamp"]
    assert plan.hold_deadline_unix == float(cohort["timestamp"]) + 1.0 + 4
    assert plan.curve.lower() == cohort["curve"].lower()
    assert plan.token.lower() == cohort["token"].lower()
    assert plan.tick_spacing == 200


def test_shadow_entry_persists_plan_without_a_hash(tmp_path: Path):
    cohort = _cohort("flockfall")
    fire, fake, owner = make_fire(tmp_path, armed={cohort["from"]})
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()

    plan = owner.snapshot().pending_entry.plan
    assert plan is not None
    assert plan.entry_tx_hash is None
    assert plan.hold_deadline_unix == float(cohort["timestamp"]) + 1.0 + 4
