"""Entry fill reconcile, ERC-20 approval, exit modes. Live send stays off."""

from __future__ import annotations

from pathlib import Path

from eth_abi import decode
from eth_utils import keccak, to_checksum_address
from fastapi.testclient import TestClient

from clock import FakeClock
from feed import FeedBatch, FeedTx
from pons import FACTORY, MEME_HOOK, SELECTOR_SELL, ZERO_ADDRESS, CurveModel
from state import (
    ExitRule,
    Knobs,
    SetKnobs,
    SetMaster,
    StateOwner,
)
from web import DumpCommand, Settings, create_app

TOKEN = "0x1234567890123456789012345678901234567890"
CURVE = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
PAIR = "0x1111111111111111111111111111111111111111"
SWAPPER = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
SLEEPER = "0x1111111111111111111111111111111111111111"
RECIPIENT = "0xcccccccccccccccccccccccccccccccccccccccc"
LEADER_HASH = "0x" + "aa" * 32
ENTRY_HASH = "0x" + "ee" * 32
OTHER_HASH = "0x" + "11" * 32
SELECTOR_APPROVE = bytes.fromhex("095ea7b3")
SELECTOR_TRANSFER = bytes.fromhex("a9059cbb")
SELECTOR_CREATE_POOL = bytes.fromhex("2f53ef2f")
MAX_UINT256 = 2**256 - 1
DUMMY_KEY = "0x" + "11" * 32
FILL_TS = 1_700_000_000.0
TOKEN_AMOUNT = 10**18


def _engine(tmp_path: Path, **kwargs):
    from exit import ExitEngine

    owner = kwargs.pop("state", None) or StateOwner(path=tmp_path / "state.json")
    fake = kwargs.pop("clock", None) or FakeClock(wall=FILL_TS, monotonic=FILL_TS)
    dump_log = kwargs.pop("dump_log", None)
    if dump_log is None:
        dump_log = []
    engine = ExitEngine(
        state=owner,
        clock=fake,
        sleeper_eoa=SLEEPER,
        dump_log=dump_log,
        swapper_v4=kwargs.pop("swapper_v4", SWAPPER),
        token_balance=kwargs.pop("token_balance", TOKEN_AMOUNT),
        model=kwargs.pop("model", CurveModel.from_pins()),
        **kwargs,
    )
    return engine, owner, fake


def _set_exit(owner: StateOwner, mode: str, hold_secs: int = 4) -> None:
    knobs = Knobs()
    knobs.exit = ExitRule(mode=mode, hold_secs=hold_secs)
    owner.submit(SetKnobs(knobs))
    owner.drain()


def _claim(owner: StateOwner, leader: str = LEADER_HASH) -> None:
    owner.claim_attempt(leader, raw_tx=b"\x01\x02")


def _claim_with_plan(owner: StateOwner, deadline: float | None, leader: str = LEADER_HASH):
    from state import EntryPlan

    plan = EntryPlan(
        entry_tx_hash=ENTRY_HASH,
        launch_ts=int(FILL_TS),
        hold_deadline_unix=deadline,
        token=TOKEN,
        curve=CURVE,
        pair_token=ZERO_ADDRESS,
        pool_fee=0,
        tick_spacing=200,
        recipient=RECIPIENT,
    )
    owner.claim_attempt(leader, raw_tx=b"\x01\x02", nonce=5, plan=plan)


def _receipt(**kwargs):
    from exit import FillReceipt

    values = dict(
        tx_hash=ENTRY_HASH,
        status=1,
        leader_tx_hash=LEADER_HASH,
        token=TOKEN,
        curve=CURVE,
        pair_token=ZERO_ADDRESS,
        token_amount=TOKEN_AMOUNT,
        recipient=RECIPIENT,
        entry_nonce=5,
        pool_fee=0,
        tick_spacing=200,
    )
    values.update(kwargs)
    return FillReceipt(**values)


def _fill(engine, owner: StateOwner | None = None, **kwargs):
    if owner is not None:
        leader = kwargs.get("leader_tx_hash", LEADER_HASH)
        hold_secs = int(owner.snapshot().knobs.exit.hold_secs)
        deadline = float(engine.clock.wall()) + hold_secs
        _claim_with_plan(owner, deadline, leader=leader)
    return engine.on_fill(_receipt(**kwargs))


def _sell_intents(engine):
    return [item for item in engine.intents if item.kind in ("curve_sell", "v4_sell")]


def _approve_intents(engine):
    return [item for item in engine.intents if item.kind == "approve"]


def test_failed_receipt_does_not_open_position(tmp_path: Path):
    engine, owner, _fake = _engine(tmp_path)
    _claim(owner)
    engine.on_fill(_receipt(status=0))
    assert owner.snapshot().open_position is None
    assert engine.intents == []


def test_fill_opens_position_and_hold_starts_from_confirmation_not_send(
    tmp_path: Path,
):
    fake = FakeClock(wall=FILL_TS + 2.0, monotonic=FILL_TS + 2.0)
    engine, owner, fake = _engine(tmp_path, clock=fake)
    _set_exit(owner, "hold_secs", hold_secs=4)
    _fill(engine, owner)
    pos = owner.snapshot().open_position
    assert pos is not None
    assert pos.exit.mode == "hold_secs"
    assert pos.exit.hold_secs == 4
    assert pos.exit.entry_tx_hash == ENTRY_HASH
    assert pos.exit.hold_deadline_unix == FILL_TS + 2.0 + 4.0
    assert pos.token.lower() == TOKEN.lower()
    assert pos.curve.lower() == CURVE.lower()


def test_hold_secs_default_4_and_replay_3(tmp_path: Path):
    engine, owner, fake = _engine(tmp_path, private_key=DUMMY_KEY)
    _fill(engine, owner)
    deadline = owner.snapshot().open_position.exit.hold_deadline_unix
    assert deadline == FILL_TS + 4.0
    presigned = list(_sell_intents(engine))
    raw = engine._presigned.raw
    fake._wall = FILL_TS + 3.99
    engine.tick()
    assert _sell_intents(engine) == presigned
    fake._wall = FILL_TS + 4.0
    engine.tick()
    sells = _sell_intents(engine)
    assert len(sells) == len(presigned)
    assert engine.dry_sends[-1] == raw
    assert owner.snapshot().open_position.exit.exit_tx_hash
    assert sells[-1].kind == "curve_sell"
    assert sells[-1].data[:4] == SELECTOR_SELL

    engine3, owner3, fake3 = _engine(tmp_path / "hold3", private_key=DUMMY_KEY)
    _set_exit(owner3, "hold_secs", hold_secs=3)
    _fill(engine3, owner3)
    assert owner3.snapshot().open_position.exit.hold_deadline_unix == FILL_TS + 3.0
    presigned3 = list(_sell_intents(engine3))
    raw3 = engine3._presigned.raw
    fake3._wall = FILL_TS + 2.99
    engine3.tick()
    assert _sell_intents(engine3) == presigned3
    fake3._wall = FILL_TS + 3.0
    engine3.tick()
    assert len(_sell_intents(engine3)) == len(presigned3)
    assert engine3.dry_sends[-1] == raw3
    assert owner3.snapshot().open_position.exit.exit_tx_hash
    assert _sell_intents(engine3)[-1].data[:4] == SELECTOR_SELL


def test_approval_is_next_nonce_after_entry_approve_curve_max(tmp_path: Path):
    engine, owner, _fake = _engine(tmp_path)
    owner.seed_nonce(6)
    _fill(engine, owner, entry_nonce=5)
    approves = _approve_intents(engine)
    assert len(approves) == 1
    intent = approves[0]
    assert intent.kind == "approve"
    assert intent.nonce == 6
    sells = _sell_intents(engine)
    assert len(sells) == 1
    assert sells[0].nonce == 7
    assert owner.peek_next() == 8
    assert intent.to.lower() == TOKEN.lower()
    assert intent.value == 0
    assert intent.data[:4] == SELECTOR_APPROVE
    spender, amount = decode(["address", "uint256"], intent.data[4:])
    assert to_checksum_address(spender).lower() == CURVE.lower()
    assert int(amount) == MAX_UINT256


def test_curve_sell_calldata_is_selector_d04c6983(tmp_path: Path):
    engine, owner, fake = _engine(tmp_path)
    _fill(engine, owner)
    fake._wall = FILL_TS + 4.0
    engine.tick()
    sell = _sell_intents(engine)[0]
    assert sell.to.lower() == CURVE.lower()
    assert sell.data[:4] == bytes.fromhex("d04c6983")
    token_amount, min_out, recipient = decode(
        ["uint256", "uint256", "address"], sell.data[4:]
    )
    assert int(token_amount) == TOKEN_AMOUNT
    assert int(min_out) >= 0
    assert to_checksum_address(recipient).lower() == SLEEPER.lower()


def test_pause_does_not_block_hold_exit_or_dump(tmp_path: Path):
    engine, owner, fake = _engine(tmp_path, dump_log=[], private_key=DUMMY_KEY)
    _fill(engine, owner)
    presigned = list(_sell_intents(engine))
    raw = engine._presigned.raw
    owner.submit(SetMaster("paused"))
    owner.drain()
    assert owner.snapshot().effective_master == "paused"
    fake._wall = FILL_TS + 4.0
    engine.tick()
    assert len(_sell_intents(engine)) == len(presigned)
    assert engine.dry_sends[-1] == raw
    assert owner.snapshot().open_position.exit.exit_tx_hash

    engine2, owner2, _fake2 = _engine(
        tmp_path / "dump", dump_log=[], private_key=DUMMY_KEY
    )
    _set_exit(owner2, "manual")
    _fill(engine2, owner2)
    presigned2 = list(_sell_intents(engine2))
    raw2 = engine2._presigned.raw
    owner2.submit(SetMaster("paused"))
    owner2.drain()
    engine2.dump_log.append(DumpCommand())
    engine2.tick()
    sells2 = _sell_intents(engine2)
    assert len(sells2) == len(presigned2)
    assert engine2.dry_sends[-1] == raw2
    assert owner2.snapshot().open_position.exit.exit_tx_hash
    assert sells2[-1].kind == "curve_sell"


def test_manual_only_dumps(tmp_path: Path):
    engine, owner, fake = _engine(tmp_path, dump_log=[], private_key=DUMMY_KEY)
    _set_exit(owner, "manual")
    _fill(engine, owner)
    presigned = list(_sell_intents(engine))
    raw = engine._presigned.raw
    fake._wall = FILL_TS + 30.0
    engine.tick()
    assert _sell_intents(engine) == presigned
    engine.dump_log.append(DumpCommand())
    engine.tick()
    assert len(_sell_intents(engine)) == len(presigned)
    assert engine.dry_sends[-1] == raw
    assert owner.snapshot().open_position.exit.exit_tx_hash


def test_copy_deployer_sell_on_recipient_curve_sell_or_transfer(tmp_path: Path):
    engine, owner, fake = _engine(tmp_path, private_key=DUMMY_KEY)
    _set_exit(owner, "copy_deployer_sell")
    _fill(engine, owner)
    presigned = list(_sell_intents(engine))
    raw = engine._presigned.raw
    fake._wall = FILL_TS + 30.0
    engine.tick()
    assert _sell_intents(engine) == presigned

    engine.on_batch(
        FeedBatch(
            sequence=1,
            block_number=1,
            timestamp=int(FILL_TS) + 1,
            txs=(
                FeedTx(
                    tx_hash=OTHER_HASH,
                    from_=RECIPIENT,
                    to=CURVE,
                    input=SELECTOR_SELL + b"\x00" * 96,
                    value=0,
                ),
            ),
        )
    )
    engine.tick()
    sells = _sell_intents(engine)
    assert len(sells) == len(presigned)
    assert engine.dry_sends[-1] == raw
    assert owner.snapshot().open_position.exit.exit_tx_hash
    assert sells[-1].kind == "curve_sell"

    engine_t, owner_t, _fake_t = _engine(tmp_path / "xfer", private_key=DUMMY_KEY)
    _set_exit(owner_t, "copy_deployer_sell")
    _fill(engine_t, owner_t)
    presigned_t = list(_sell_intents(engine_t))
    raw_t = engine_t._presigned.raw
    engine_t.on_batch(
        FeedBatch(
            sequence=2,
            block_number=2,
            timestamp=int(FILL_TS) + 1,
            txs=(
                FeedTx(
                    tx_hash="0x" + "22" * 32,
                    from_=RECIPIENT,
                    to=TOKEN,
                    input=SELECTOR_TRANSFER + b"\x00" * 64,
                    value=0,
                ),
            ),
        )
    )
    engine_t.tick()
    assert len(_sell_intents(engine_t)) == len(presigned_t)
    assert engine_t.dry_sends[-1] == raw_t
    assert owner_t.snapshot().open_position.exit.exit_tx_hash


def test_modes_do_not_combine_snapshot_at_entry(tmp_path: Path):
    engine, owner, fake = _engine(tmp_path, dump_log=[], private_key=DUMMY_KEY)
    _set_exit(owner, "hold_secs", hold_secs=4)
    _fill(engine, owner)
    presigned = list(_sell_intents(engine))
    raw = engine._presigned.raw
    _set_exit(owner, "manual", hold_secs=4)
    fake._wall = FILL_TS + 4.0
    engine.tick()
    assert owner.snapshot().open_position.exit.mode == "hold_secs"
    assert len(_sell_intents(engine)) == len(presigned)
    assert engine.dry_sends[-1] == raw
    assert owner.snapshot().open_position.exit.exit_tx_hash


def test_dump_uses_v4_when_ready_graduated_or_create_pool(tmp_path: Path):
    for status in ("readyToGraduate", "graduated"):
        engine, owner, _fake = _engine(
            tmp_path / status, dump_log=[], curve_status=status, private_key=DUMMY_KEY
        )
        _set_exit(owner, "manual")
        _fill(engine, owner)
        presigned = list(_sell_intents(engine))
        raw = engine._presigned.raw
        engine.dump_log.append(DumpCommand())
        engine.tick()
        sells = _sell_intents(engine)
        assert len(sells) == len(presigned)
        assert engine.dry_sends[-1] == raw
        assert owner.snapshot().open_position.exit.exit_tx_hash
        assert sells[-1].kind == "v4_sell"
        assert sells[-1].to.lower() == SWAPPER.lower()
        execute_sel = keccak(
            text="execute((bool,address,address,uint24,int24,address,address)[],uint256,uint256)"
        )[:4]
        assert sells[-1].data[:4] == execute_sel

    engine, owner, _fake = _engine(
        tmp_path / "create", dump_log=[], private_key=DUMMY_KEY
    )
    _set_exit(owner, "manual")
    _fill(engine, owner)
    presigned = list(_sell_intents(engine))
    presigned_nonce = presigned[0].nonce
    padded = bytes(12) + bytes.fromhex(TOKEN[2:])
    engine.on_batch(
        FeedBatch(
            sequence=9,
            block_number=9,
            timestamp=int(FILL_TS),
            txs=(
                FeedTx(
                    tx_hash="0x" + "33" * 32,
                    from_=RECIPIENT,
                    to=FACTORY,
                    input=SELECTOR_CREATE_POOL + padded,
                    value=0,
                ),
            ),
        )
    )
    engine.dump_log.append(DumpCommand())
    engine.tick()
    sells = _sell_intents(engine)
    approve = _approve_intents(engine)[-1]
    spender, _amount = decode(["address", "uint256"], approve.data[4:])
    assert sells[-1].kind == "v4_sell"
    assert to_checksum_address(spender).lower() == SWAPPER.lower()
    assert approve.nonce == presigned_nonce
    assert sells[-1].nonce == presigned_nonce + 1
    assert engine.dry_sends[-2] == approve.raw
    assert engine.dry_sends[-1] == sells[-1].raw
    assert owner.snapshot().open_position.exit.exit_tx_hash


def test_dump_curve_before_graduation(tmp_path: Path):
    engine, owner, _fake = _engine(tmp_path, dump_log=[], private_key=DUMMY_KEY)
    _set_exit(owner, "manual")
    _fill(engine, owner)
    presigned = list(_sell_intents(engine))
    raw = engine._presigned.raw
    engine.dump_log.append(DumpCommand())
    engine.tick()
    sells = _sell_intents(engine)
    assert len(sells) == len(presigned)
    assert engine.dry_sends[-1] == raw
    assert owner.snapshot().open_position.exit.exit_tx_hash
    assert sells[-1].kind == "curve_sell"
    assert sells[-1].to.lower() == CURVE.lower()


def test_dashboard_dump_honored_while_paused(tmp_path: Path):
    engine, owner, _fake = _engine(tmp_path, dump_log=[], private_key=DUMMY_KEY)
    _set_exit(owner, "manual")
    _fill(engine, owner)
    presigned = list(_sell_intents(engine))
    raw = engine._presigned.raw
    owner.submit(SetMaster("paused"))
    owner.drain()
    app = create_app(
        state=owner,
        settings=Settings(control_token="tok"),
        dump_log=engine.dump_log,
        exiter=engine,
    )
    client = TestClient(app, base_url="http://127.0.0.1:8788")
    response = client.post(
        "/api/dump", json={}, headers={"X-Sleeper-Token": "tok"}
    )
    assert response.status_code == 200
    # Honored on the spot, then consumed: the command must not stay latched.
    assert engine.dump_log == []
    assert len(_sell_intents(engine)) == len(presigned)
    assert engine.dry_sends[-1] == raw
    assert owner.snapshot().open_position.exit.exit_tx_hash


def test_boot_resumes_snapshotted_exit_and_never_rebuy(tmp_path: Path):
    path = tmp_path / "state.json"
    engine, owner, _fake = _engine(tmp_path)
    _fill(engine, owner)
    pos = owner.snapshot().open_position
    assert pos.exit.hold_deadline_unix == FILL_TS + 4.0

    reloaded = StateOwner(path=path)
    boot, _, fake2 = _engine(tmp_path, state=reloaded)
    resumed = reloaded.snapshot().open_position
    assert resumed is not None
    assert resumed.exit.entry_tx_hash == ENTRY_HASH
    assert resumed.exit.mode == "hold_secs"
    claim = reloaded.claim_attempt(LEADER_HASH, raw_tx=b"\xff")
    assert claim.send_permitted is False
    assert claim.already_attempted is True
    assert claim.raw_tx == b"\x01\x02"
    fake2._wall = FILL_TS + 4.0
    boot.tick()
    assert _sell_intents(boot)


def test_ambiguous_send_rebroadcasts_identical_raw_never_new_nonce(tmp_path: Path):
    engine, owner, fake = _engine(tmp_path, private_key=DUMMY_KEY)
    owner.seed_nonce(10)
    _fill(engine, owner, entry_nonce=9)
    fake._wall = FILL_TS + 4.0
    engine.tick()
    sell = _sell_intents(engine)[0]
    assert sell.raw
    stored = sell.tx_hash
    next_before = owner.peek_next()
    again = engine.rebroadcast(stored)
    assert again == sell.raw
    assert owner.peek_next() == next_before
    assert engine.dry_sends[-1] == sell.raw


def test_live_send_fail_closed_without_broadcast(tmp_path: Path):
    engine, owner, _fake = _engine(tmp_path)
    assert engine.live is False
    _fill(engine, owner)
    engine.dump_log.append(DumpCommand())
    engine.tick()
    raw = engine.intents[-1].data
    engine.send_raw(raw)
    assert engine.dry_sends[-1] == raw

    live, _owner2, _fake2 = _engine(tmp_path / "live", live=True)
    try:
        live.send_raw(b"\x01")
        raised = False
    except Exception:
        raised = True
    assert raised
    assert live.dry_sends == []
    src = Path(__file__).resolve().parents[1] / "exit.py"
    text = src.read_text(encoding="utf-8")
    assert "SLEEPER_PRIVATE_KEY" not in text
    assert "eth_sendRawTransaction" not in text
    for needle in (
        "sequencer.mainnet.chain.robinhood.com",
        "alchemy.com",
        "feed.mainnet.chain.robinhood.com",
    ):
        assert needle not in text


def test_pool_key_eth_pair_sorts_zero_as_currency0():
    from pons import PoolKey, predicted_pool_key, sort_currencies
    from pons import LaunchSnapshot

    c0, c1 = sort_currencies(TOKEN, ZERO_ADDRESS)
    assert c0.lower() == ZERO_ADDRESS.lower()
    assert c1.lower() == TOKEN.lower()
    snap = LaunchSnapshot(
        token=TOKEN,
        curve=CURVE,
        pair_token=ZERO_ADDRESS,
        pool_fee=0,
        tick_spacing=60,
    )
    key = predicted_pool_key(snap, MEME_HOOK)
    assert isinstance(key, PoolKey)
    assert key.currency0.lower() == ZERO_ADDRESS.lower()
    assert key.currency1.lower() == TOKEN.lower()
    assert key.fee == 0
    assert key.tick_spacing == 60
    assert key.hooks.lower() == MEME_HOOK.lower()


def test_pool_key_non_zero_pair_still_sorts():
    from pons import LaunchSnapshot, predicted_pool_key, sort_currencies

    c0, c1 = sort_currencies(TOKEN, PAIR)
    assert c0.lower() == PAIR.lower()
    assert c1.lower() == TOKEN.lower()
    snap = LaunchSnapshot(
        token=TOKEN, curve=CURVE, pair_token=PAIR, pool_fee=0, tick_spacing=60
    )
    key = predicted_pool_key(snap, MEME_HOOK)
    assert key.currency0.lower() == PAIR.lower()
    assert key.currency1.lower() == TOKEN.lower()


def test_v4_sell_hop_is_token_to_native():
    from exit import sell_hop
    from pons import LaunchSnapshot, predicted_pool_key

    key = predicted_pool_key(
        LaunchSnapshot(
            token=TOKEN,
            curve=CURVE,
            pair_token=ZERO_ADDRESS,
            pool_fee=0,
            tick_spacing=200,
        ),
        MEME_HOOK,
    )
    hop = sell_hop(key)
    assert hop["is_v4"] is True
    assert hop["token_in"].lower() == TOKEN.lower()
    assert hop["token_out"].lower() == ZERO_ADDRESS.lower()
    assert hop["hooks"].lower() == MEME_HOOK.lower()
    assert hop["tick_spacing"] == 200


def test_send_raw_live_kwarg_defaults_false(tmp_path: Path):
    import inspect

    from exit import ExitEngine

    assert inspect.signature(ExitEngine.send_raw).parameters["live"].default is False


def test_exit_fee_matches_fire_max_fee():
    import fire as fire_mod
    from exit import EXIT_MAX_FEE_WEI, EXIT_MAX_PRIORITY_WEI

    assert EXIT_MAX_FEE_WEI == fire_mod.MAX_FEE_WEI
    assert EXIT_MAX_PRIORITY_WEI == fire_mod.MAX_PRIORITY_WEI


def test_signed_tx_fields_match_the_entry_and_the_intent_kind(tmp_path: Path):
    from exit import (
        EXIT_MAX_FEE_WEI,
        EXIT_MAX_PRIORITY_WEI,
        GAS_APPROVE,
        GAS_CURVE_SELL,
        GAS_V4_SELL,
        UnsignedIntent,
    )

    engine, _owner, _ = _engine(tmp_path)
    sell = engine._tx_dict(
        UnsignedIntent(to=CURVE, value=0, data=b"", nonce=7, kind="curve_sell")
    )
    assert sell["maxFeePerGas"] == EXIT_MAX_FEE_WEI
    assert sell["maxPriorityFeePerGas"] == EXIT_MAX_PRIORITY_WEI
    assert sell["gas"] == GAS_CURVE_SELL
    assert sell["nonce"] == 7
    assert sell["type"] == 2

    approve = engine._tx_dict(
        UnsignedIntent(to=TOKEN, value=0, data=b"", nonce=6, kind="approve")
    )
    assert approve["gas"] == GAS_APPROVE
    assert GAS_APPROVE < GAS_CURVE_SELL < GAS_V4_SELL


def test_exit_nonces_come_from_state_reserve(tmp_path: Path):
    engine, owner, _fake = _engine(tmp_path, private_key=DUMMY_KEY)
    owner.seed_nonce(6)
    _fill(engine, owner, entry_nonce=5)
    approve = [item for item in engine.intents if item.kind == "approve"][0]
    assert approve.nonce == 6
    sell = _sell_intents(engine)[0]
    assert sell.nonce == 7
    assert owner.peek_next() == 8


def test_reset_for_next_clears_per_position_scratch(tmp_path: Path):
    engine, owner, fake = _engine(tmp_path, private_key=DUMMY_KEY)
    owner.seed_nonce(6)
    _fill(engine, owner)
    fake._wall = FILL_TS + 4.0
    engine.tick()
    assert engine.intents

    engine.reset_for_next()

    assert engine.intents == []
    assert engine._exit_built is False
    assert engine._presigned is None


def test_deadline_comes_from_the_plan_not_the_local_clock(tmp_path: Path):
    engine, owner, _ = _engine(tmp_path, private_key=DUMMY_KEY)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 3.0)
    engine.on_fill(_receipt())
    pos = owner.snapshot().open_position
    assert pos.exit.hold_deadline_unix == FILL_TS + 3.0


def test_approve_is_broadcast_at_fill_not_at_deadline(tmp_path: Path):
    engine, owner, _ = _engine(tmp_path, private_key=DUMMY_KEY)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())

    approve = [item for item in engine.intents if item.kind == "approve"][0]
    assert approve.raw is not None
    assert engine.dry_sends == [approve.raw]


def test_sell_is_presigned_at_fill(tmp_path: Path):
    engine, owner, _ = _engine(tmp_path, private_key=DUMMY_KEY)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())

    assert engine._presigned is not None
    assert engine._presigned.kind == "curve_sell"
    assert engine._presigned.raw is not None
    assert len(engine.dry_sends) == 1


def test_fill_with_expired_deadline_writes_manual_mode_and_does_not_presign(tmp_path: Path):
    engine, owner, fake = _engine(tmp_path, private_key=DUMMY_KEY)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS - 60.0)
    engine.on_fill(_receipt())

    pos = owner.snapshot().open_position
    assert pos.exit.mode == "manual"
    assert engine._presigned is None
    fake._wall = FILL_TS + 600.0
    engine.tick()
    assert _sell_intents(engine) == []


def test_deadline_sends_the_presigned_sell_exactly_once(tmp_path: Path):
    engine, owner, fake = _engine(tmp_path, private_key=DUMMY_KEY)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())
    presigned = engine._presigned
    assert presigned is not None

    fake._wall = FILL_TS + 4.0
    engine.tick()
    engine.tick()
    engine.tick()

    assert engine.dry_sends[-1] == presigned.raw
    assert engine.dry_sends.count(presigned.raw) == 1
    assert owner.snapshot().open_position.exit.exit_tx_hash == presigned.tx_hash


def test_honor_dump_broadcasts(tmp_path: Path):
    dump_log: list = []
    engine, owner, _ = _engine(tmp_path, private_key=DUMMY_KEY, dump_log=dump_log)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())
    before = len(engine.dry_sends)

    dump_log.append(DumpCommand())
    engine.tick()

    assert len(engine.dry_sends) == before + 1
    assert _sell_intents(engine)


def test_dump_does_not_latch_into_the_next_position(tmp_path: Path):
    """A dump applies to one position. Latched, it sold every later fill in 0s."""
    dump_log: list = []
    engine, owner, fake = _engine(tmp_path, private_key=DUMMY_KEY, dump_log=dump_log)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())

    dump_log.append(DumpCommand())
    engine.tick()
    first = owner.snapshot().open_position.exit.exit_tx_hash
    assert first

    owner.close_position(first)
    engine.reset_for_next()
    second = "0x" + "dd" * 32
    _claim_with_plan(owner, FILL_TS + 104.0, leader=second)
    engine.on_fill(_receipt(leader_tx_hash=second))
    sells_at_fill = len(_sell_intents(engine))

    # One tick well before the new deadline must not sell.
    fake._wall = FILL_TS + 100.0
    engine.tick()
    assert len(_sell_intents(engine)) == sells_at_fill
    assert owner.snapshot().open_position.exit.exit_tx_hash is None

    fake._wall = FILL_TS + 104.0
    engine.tick()
    assert owner.snapshot().open_position.exit.exit_tx_hash
    assert dump_log == []


def test_dump_before_the_fill_still_dumps_that_fill(tmp_path: Path):
    """Dump pressed with the buy in flight must survive until the fill lands."""
    dump_log: list = []
    engine, owner, _fake = _engine(tmp_path, private_key=DUMMY_KEY, dump_log=dump_log)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)

    engine.honor_dump()
    assert dump_log == []
    dump_log.append(DumpCommand())
    engine.honor_dump()
    assert dump_log == [DumpCommand()]

    engine.on_fill(_receipt())
    engine.tick()

    assert owner.snapshot().open_position.exit.exit_tx_hash
    assert dump_log == []


def test_dump_with_nothing_to_sell_is_discarded(tmp_path: Path):
    dump_log: list = []
    engine, owner, _fake = _engine(tmp_path, private_key=DUMMY_KEY, dump_log=dump_log)

    dump_log.append(DumpCommand())
    engine.tick()

    assert dump_log == []
    assert owner.snapshot().open_position is None
    assert _sell_intents(engine) == []


def test_no_receipt_amount_at_deadline_sells_balance_of(tmp_path: Path):
    engine, owner, fake = _engine(
        tmp_path, private_key=DUMMY_KEY, token_balance=lambda: 777
    )
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt(token_amount=0))

    fake._wall = FILL_TS + 4.0
    engine.tick()

    sell = _sell_intents(engine)[0]
    amount, _min_out, _to = decode(
        ["uint256", "uint256", "address"], sell.data[4:]
    )
    assert amount == 777


def test_zero_balance_at_deadline_closes_without_sending(tmp_path: Path):
    engine, owner, fake = _engine(tmp_path, private_key=DUMMY_KEY, token_balance=0)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt(token_amount=0))
    before = len(engine.dry_sends)

    fake._wall = FILL_TS + 4.0
    engine.tick()

    assert len(engine.dry_sends) == before
    assert _sell_intents(engine) == []
    assert owner.snapshot().open_position is None
    assert owner.snapshot().tape[-1].reason == "exit_no_balance"


def test_live_zero_closes_even_when_the_fill_snapshot_still_holds_tokens(
    tmp_path: Path,
):
    """Chain balance is the source of truth at fire, not the fill snapshot.

    Live 2026-08-29 the sell mined and the wallet held 0, but state still
    stored the fill amount. `_token_amount` trusted the snapshot, so the
    zero-balance valve never fired and the desk stayed blocked.
    """
    engine, owner, fake = _engine(tmp_path, private_key=DUMMY_KEY, token_balance=0)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())
    assert owner.snapshot().open_position.token_amount == TOKEN_AMOUNT
    before = len(engine.dry_sends)

    fake._wall = FILL_TS + 4.0
    engine.tick()

    assert len(engine.dry_sends) == before
    assert owner.snapshot().open_position is None
    assert owner.snapshot().tape[-1].reason == "exit_no_balance"


def test_zero_live_balance_with_an_exit_hash_leaves_the_position_for_reconcile(
    tmp_path: Path,
):
    """The hash is already on chain; stealing the close would mis-tape a sale."""
    engine, owner, fake = _engine(tmp_path, private_key=DUMMY_KEY, token_balance=0)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())
    owner.set_exit_tx_hash("0x" + "ab" * 32)
    fake._wall = FILL_TS + 4.0
    engine.tick()
    pos = owner.snapshot().open_position
    assert pos is not None
    assert pos.exit.exit_tx_hash == "0x" + "ab" * 32
    assert "exit_no_balance" not in [row.reason for row in owner.snapshot().tape]


def test_balance_of_transport_failure_does_not_look_like_a_zero_balance(
    tmp_path: Path,
):
    """A down RPC must not skip a real sell."""

    def boom() -> int:
        raise RuntimeError("eth_call failed")

    engine, owner, fake = _engine(
        tmp_path, private_key=DUMMY_KEY, token_balance=boom
    )
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())

    fake._wall = FILL_TS + 4.0
    engine.tick()

    assert owner.snapshot().open_position is not None
    assert _sell_intents(engine)
    assert "exit_no_balance" not in [row.reason for row in owner.snapshot().tape]


def test_v4_without_swapper_falls_back_to_curve_and_alerts(tmp_path: Path):
    alerts: list[str] = []
    engine, owner, fake = _engine(
        tmp_path,
        private_key=DUMMY_KEY,
        swapper_v4=None,
        curve_status="graduated",
        alert=alerts.append,
    )
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())

    fake._wall = FILL_TS + 4.0
    engine.tick()

    sell = _sell_intents(engine)[0]
    assert sell.kind == "curve_sell"
    assert engine.dry_sends[-1] == sell.raw
    assert alerts
    assert owner.snapshot().tape[-1].reason == "exit_v4_fallback_curve"


def test_graduation_inside_the_hold_resigns_for_v4(tmp_path: Path):
    engine, owner, fake = _engine(tmp_path, private_key=DUMMY_KEY)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())
    assert engine._presigned.kind == "curve_sell"
    presigned_nonce = engine._presigned.nonce

    engine._graduated_from_feed = True
    fake._wall = FILL_TS + 4.0
    engine.tick()

    sell = _sell_intents(engine)[-1]
    approve = _approve_intents(engine)[-1]
    spender, _amount = decode(["address", "uint256"], approve.data[4:])
    assert sell.kind == "v4_sell"
    assert to_checksum_address(spender).lower() == SWAPPER.lower()
    assert approve.nonce == presigned_nonce
    assert sell.nonce == presigned_nonce + 1
    assert engine.dry_sends[-2] == approve.raw
    assert engine.dry_sends[-1] == sell.raw


def test_v4_pool_key_uses_the_positions_pair_token_and_tick_spacing(tmp_path: Path):
    engine, owner, fake = _engine(
        tmp_path, private_key=DUMMY_KEY, curve_status="graduated"
    )
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt(tick_spacing=60))

    fake._wall = FILL_TS + 4.0
    engine.tick()

    sell = [item for item in engine.intents if item.kind == "v4_sell"][0]
    hops, _amount, _min_out = decode(
        [
            "(bool,address,address,uint24,int24,address,address)[]",
            "uint256",
            "uint256",
        ],
        sell.data[4:],
    )
    # A garbage pool key would address a pool that does not exist, so this
    # asserts the persisted snapshot survived the fill.
    assert hops[0][4] == 60
    assert hops[0][1].lower() == TOKEN.lower()


def test_reset_for_next_lets_a_second_position_exit(tmp_path: Path):
    engine, owner, fake = _engine(tmp_path, private_key=DUMMY_KEY)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())
    fake._wall = FILL_TS + 4.0
    engine.tick()
    first = owner.snapshot().open_position.exit.exit_tx_hash
    assert first

    owner.close_position(first)
    engine.reset_for_next()

    second = "0x" + "dd" * 32
    _claim_with_plan(owner, FILL_TS + 104.0, leader=second)
    engine.on_fill(_receipt(leader_tx_hash=second))
    fake._wall = FILL_TS + 104.0
    engine.tick()

    assert owner.snapshot().open_position.exit.exit_tx_hash
    assert _sell_intents(engine)


def _entry_batch(timestamp: int, tx_hash: str = ENTRY_HASH) -> FeedBatch:
    return FeedBatch(
        sequence=1,
        block_number=1,
        timestamp=timestamp,
        txs=(
            FeedTx(
                tx_hash=tx_hash,
                from_=SLEEPER,
                to=CURVE,
                input=b"\x59\xa8\x7b\xc1",
                value=810_000_000_000_000,
            ),
        ),
    )


def test_feed_sighting_reanchors_the_deadline_to_the_observed_second(tmp_path: Path):
    engine, owner, _ = _engine(tmp_path)
    _claim_with_plan(owner, float(FILL_TS) + 1.0 + 4)

    engine.on_batch(_entry_batch(int(FILL_TS) + 2))

    plan = owner.snapshot().pending_entry.plan
    assert plan.hold_deadline_unix == float(int(FILL_TS) + 2) + 4


def test_feed_replay_does_not_reanchor_twice(tmp_path: Path):
    engine, owner, _ = _engine(tmp_path)
    _claim_with_plan(owner, float(FILL_TS) + 1.0 + 4)

    engine.on_batch(_entry_batch(int(FILL_TS) + 2))
    engine.on_batch(_entry_batch(int(FILL_TS) + 9))

    plan = owner.snapshot().pending_entry.plan
    assert plan.hold_deadline_unix == float(int(FILL_TS) + 2) + 4


def test_unrelated_tx_does_not_reanchor(tmp_path: Path):
    engine, owner, _ = _engine(tmp_path)
    _claim_with_plan(owner, float(FILL_TS) + 1.0 + 4)

    engine.on_batch(_entry_batch(int(FILL_TS) + 2, tx_hash=OTHER_HASH))

    plan = owner.snapshot().pending_entry.plan
    assert plan.hold_deadline_unix == float(FILL_TS) + 1.0 + 4


def test_on_fill_without_a_plan_is_manual_and_does_not_broadcast(tmp_path: Path):
    """A pre-EntryPlan pending must not mint a fresh 4s hold on LIVE restart."""
    engine, owner, fake = _engine(tmp_path, private_key=DUMMY_KEY)
    owner.seed_nonce(6)
    owner.claim_attempt(LEADER_HASH, raw_tx=b"\x01\x02")
    assert owner.snapshot().pending_entry is not None
    assert owner.snapshot().pending_entry.plan is None

    engine.on_fill(_receipt())

    pos = owner.snapshot().open_position
    assert pos is not None
    assert pos.exit.mode == "manual"
    assert engine.dry_sends == []
    assert engine._presigned is None
    fake._wall = FILL_TS + 600.0
    engine.tick()
    assert engine.dry_sends == []
    assert _sell_intents(engine) == []


def test_presigned_sell_survives_engine_restart(tmp_path: Path):
    """Restart must send the reserved sell nonce, not abandon it for N+3."""
    engine, owner, _fake = _engine(tmp_path, private_key=DUMMY_KEY)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())
    presigned = engine._presigned
    assert presigned is not None and presigned.raw is not None
    peek = owner.peek_next()

    boot, _, fake2 = _engine(tmp_path, state=owner, private_key=DUMMY_KEY)
    fake2._wall = FILL_TS + 4.0
    boot.tick()

    assert boot.dry_sends[-1] == presigned.raw
    assert boot._presigned is None or boot.dry_sends[-1] == presigned.raw
    assert owner.peek_next() == peek
    assert owner.snapshot().open_position.exit.exit_tx_hash == presigned.tx_hash


def test_reverted_exit_does_not_restore_consumed_presign_on_restart(tmp_path: Path):
    """A mined+reverted sell must not come back; dump must sign a fresh nonce."""
    from app import SleeperRuntime

    engine, owner, _fake = _engine(tmp_path, private_key=DUMMY_KEY)
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())
    old = engine._presigned
    assert old is not None and old.raw is not None
    old_nonce = old.nonce

    engine.dump_log.append(DumpCommand())
    engine.tick()
    exit_hash = owner.snapshot().open_position.exit.exit_tx_hash
    assert exit_hash == old.tx_hash
    assert owner.snapshot().open_position.exit.presigned_tx_hash == old.tx_hash

    runtime = SleeperRuntime(
        state=owner,
        settings=Settings(state_path=str(tmp_path / "state.json")),
        clock=engine.clock,
        private_key=DUMMY_KEY,
    )
    runtime.on_exit_reverted(exit_hash)

    boot, _, _ = _engine(tmp_path, state=owner, private_key=DUMMY_KEY, dump_log=[])
    assert boot._presigned is None
    pos = owner.snapshot().open_position
    assert pos.exit.presigned_tx_hash is None
    assert pos.exit.presigned_nonce is None
    assert pos.exit.exit_tx_hash is None

    boot.dump_log.append(DumpCommand())
    boot.tick()
    sells = _sell_intents(boot)
    assert sells
    assert sells[-1].nonce != old_nonce
    assert boot.dry_sends[-1] != old.raw


def test_failed_live_send_leaves_exit_unbuilt_and_alerts(tmp_path: Path):
    alerts: list[str] = []
    sends: list[bytes] = []

    def boom(raw: bytes) -> None:
        sends.append(raw)
        # Approve goes out at fill; fail the first sell attempt only.
        if len(sends) == 2:
            raise RuntimeError("transport down")

    engine, owner, fake = _engine(
        tmp_path,
        private_key=DUMMY_KEY,
        live=True,
        broadcast=boom,
        alert=alerts.append,
    )
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())
    alerts.clear()
    fake._wall = FILL_TS + 4.0
    engine.tick()

    assert engine._exit_built is False
    # Recorded even though the send raised: we cannot tell a rejected raw from
    # one the node took, so the reconciler gets to settle it from the chain.
    assert owner.snapshot().open_position.exit.exit_tx_hash
    assert alerts
    assert "http" not in alerts[-1].lower()
    assert "key" not in alerts[-1].lower()

    engine.tick()
    assert engine._exit_built is True
    assert owner.snapshot().open_position.exit.exit_tx_hash
    assert len(sends) == 3
    assert sends[1] == sends[2]


def test_ambiguous_exit_send_records_the_hash_so_the_sale_can_close(tmp_path: Path):
    """The node can accept the raw and still fail the client.

    Live on 2026-08-29 the sell mined while the send raised, so `_fire_exit`
    returned before recording the hash. `Reconciler.poll` only resolves an exit
    when a hash is stored, so the sold position never closed and every later
    leader taped `skipped:position_open`. The identical-raw retry cannot rescue
    it either: the tx is already known, so every further attempt raises too.
    """
    sends: list[bytes] = []

    def took_it_then_failed(raw: bytes) -> None:
        sends.append(raw)
        # Approve goes out at fill. Every sell attempt raises, as it does once
        # the node holds the tx and the fallback rejects it as already known.
        if len(sends) >= 2:
            raise RuntimeError("transport down")

    engine, owner, fake = _engine(
        tmp_path,
        private_key=DUMMY_KEY,
        live=True,
        broadcast=took_it_then_failed,
        alert=[].append,
    )
    owner.seed_nonce(6)
    _claim_with_plan(owner, FILL_TS + 4.0)
    engine.on_fill(_receipt())
    presigned = owner.snapshot().open_position.exit.presigned_tx_hash
    assert presigned
    fake._wall = FILL_TS + 4.0

    engine.tick()
    assert len(sends) == 2, "the sell was attempted"
    assert owner.snapshot().open_position.exit.exit_tx_hash == presigned

    # Still recorded however long the doomed retry runs.
    engine.tick()
    assert owner.snapshot().open_position.exit.exit_tx_hash == presigned


def test_boot_with_stale_hold_secs_position_does_not_auto_sell(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    owner.confirm_fill(
        leader_tx_hash=LEADER_HASH,
        token=TOKEN,
        curve=CURVE,
        hold_deadline_unix=FILL_TS - 10.0,
        entry_tx_hash=ENTRY_HASH,
    )
    reloaded = StateOwner(path=path)
    fake = FakeClock(wall=FILL_TS, monotonic=FILL_TS)
    boot, _, _ = _engine(tmp_path, state=reloaded, clock=fake, private_key=DUMMY_KEY)
    assert reloaded.snapshot().open_position.exit.mode == "manual"
    boot.tick()
    assert boot.dry_sends == []

