"""Process supervisor: shadow fire, detect poll, HTTP, no hot-path HTTP."""

from __future__ import annotations

import asyncio
import inspect
import time
from pathlib import Path
from urllib.parse import urlparse

import pytest

from clock import Clock, FakeClock
from fire import ShadowFire
from rpc import JsonRpc, client_for
from state import DisarmCandidate, SetLeader, StateOwner, UpsertCandidate

from app import (
    FEED_MAX_QUEUE,
    FEED_MAX_SIZE,
    COINBASE_ETH_USD,
    DetectLoop,
    EthUsdCache,
    Settings,
    SleeperRuntime,
    WarmRpcCache,
    _default_feed_connect,
    main,
    parse_coinbase_eth_usd,
    require_local_feed_url,
)

TOKEN = "test-control-token"
LEADER = "0x00fd13758751bc179794e47a97d7237e3c64b6a9"
DEST = "0xae60166000000000000000000000000000000001"
FEED_ENVELOPE = Path(__file__).parent / "fixtures" / "feed" / "envelope_signed_tx.json"


def _runtime(tmp_path: Path, **kwargs) -> SleeperRuntime:
    owner = kwargs.pop("state", None) or StateOwner(path=tmp_path / "state.json")
    settings = kwargs.pop("settings", None) or Settings(control_token=TOKEN)
    return SleeperRuntime(state=owner, settings=settings, **kwargs)


def test_runtime_constructs_shadow_fire_without_key(tmp_path: Path):
    runtime = _runtime(tmp_path)
    assert isinstance(runtime.fire, ShadowFire)
    assert runtime.fire.live is False
    assert runtime.fire.private_key is None
    assert runtime.exiter.live is False
    assert runtime.state.snapshot().effective_master == "paused"


def test_set_send_live_flips_fire_and_exiter(tmp_path: Path):
    runtime = _runtime(tmp_path)
    runtime.set_send_live(True)
    assert runtime.fire.live is True
    assert runtime.exiter.live is True
    runtime.set_send_live(False)
    assert runtime.fire.live is False
    assert runtime.exiter.live is False


def test_parse_coinbase_eth_usd():
    assert parse_coinbase_eth_usd({"data": {"amount": "2410.5"}}) == 2410.5
    cache = EthUsdCache(get_json=lambda _url: {"data": {"amount": "1000"}})
    cache.refresh()
    assert cache.usd == 1000.0
    assert COINBASE_ETH_USD.startswith("https://api.coinbase.com/")


def test_wallet_json_uses_eoa_balance_and_spot(tmp_path: Path):
    runtime = _runtime(tmp_path, sleeper_eoa=DEST, balance_wei=10**18)
    runtime.eth_usd.usd = 2000.0
    wallet = runtime.wallet_json()
    assert wallet["eoa"].lower() == DEST.lower()
    assert wallet["balance_eth"] == 1.0
    assert wallet["eth_usd"] == 2000.0
    assert wallet["balance_usd"] == 2000.0
    assert "private" not in wallet
    blank = _runtime(tmp_path).wallet_json()
    assert blank["eoa"] is None


def test_runtime_does_not_load_radar_env_or_key():
    root = Path(__file__).resolve().parents[1]
    for name in ("app.py", "web.py"):
        text = (root / name).read_text(encoding="utf-8")
        assert "/opt/radar/.env" not in text
        assert "SLEEPER_PRIVATE_KEY" not in text


def test_tick_hot_syncs_armed_from_state_candidates(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.submit(
        UpsertCandidate(addr=DEST, leader=LEADER, lifecycle="armed", armed=True)
    )
    owner.drain()
    runtime = _runtime(tmp_path, state=owner)
    runtime.tick_hot()
    assert DEST.lower() in runtime.fire.armed

    owner.submit(DisarmCandidate(DEST))
    owner.drain()
    runtime.tick_hot()
    assert DEST.lower() not in runtime.fire.armed


def test_hot_tick_is_synchronous_and_does_not_await(tmp_path: Path):
    assert not inspect.iscoroutinefunction(SleeperRuntime.tick_hot)
    runtime = _runtime(tmp_path)
    runtime.tick_hot()


def test_tick_hot_does_not_call_httpx(tmp_path: Path, monkeypatch: object):
    import httpx

    calls: list[str] = []

    def boom(*_args, **_kwargs):
        calls.append("http")
        raise AssertionError("hot path must not call HTTP")

    monkeypatch.setattr(httpx, "get", boom)
    monkeypatch.setattr(httpx, "post", boom)
    monkeypatch.setattr(httpx, "request", boom)
    runtime = _runtime(tmp_path)
    runtime.tick_hot()
    runtime.enqueue_telegram("should-not-send")
    assert calls == []
    assert runtime.telegram_queue[-1] == "should-not-send"


def test_enqueue_telegram_is_visible_in_logs(tmp_path: Path, caplog: pytest.LogCaptureFixture):
    """Alerts must reach the journal even when Telegram is unset.

    Live 2026-08-29 the desk sat blocked for twenty minutes with a clean
    journal because enqueue_telegram only appended to an undrained list.
    """
    runtime = _runtime(tmp_path)
    with caplog.at_level("INFO"):
        runtime.enqueue_telegram("sleeper exit send failed")
    assert runtime.telegram_queue[-1] == "sleeper exit send failed"
    assert "sleeper exit send failed" in caplog.text
    assert "telegram.org" not in caplog.text.lower()


def test_drain_telegram_sends_queued_alerts_off_the_hot_path(tmp_path: Path):
    sent: list[str] = []
    runtime = _runtime(tmp_path, send_telegram=sent.append)
    runtime.enqueue_telegram("sleeper exit send failed")
    runtime.tick_hot()
    assert sent == []
    assert runtime.telegram_queue[-1] == "sleeper exit send failed"

    runtime.drain_telegram()
    assert sent == ["sleeper exit send failed"]
    assert runtime.telegram_queue == []


def test_drain_telegram_drop_on_send_failure_does_not_raise(tmp_path: Path):
    def boom(_text: str) -> None:
        raise RuntimeError("telegram down")

    runtime = _runtime(tmp_path, send_telegram=boom)
    runtime.enqueue_telegram("sleeper exit send failed")
    runtime.drain_telegram()
    assert runtime.telegram_queue == []


def test_telegram_send_is_noop_without_env(monkeypatch: pytest.MonkeyPatch):
    from app import telegram_send

    monkeypatch.delenv("TELEGRAM_TOKEN", raising=False)
    monkeypatch.delenv("TELEGRAM_HEALTH_CHAT_ID", raising=False)
    monkeypatch.delenv("TELEGRAM_CHAT_ID", raising=False)

    def boom(*_args, **_kwargs):
        raise AssertionError("must not HTTP when Telegram env is unset")

    monkeypatch.setattr("urllib.request.urlopen", boom)
    telegram_send("sleeper exit send failed")


def test_telegram_send_failure_does_not_leak_the_bot_token(
    monkeypatch: pytest.MonkeyPatch,
):
    from app import telegram_send

    monkeypatch.setenv("TELEGRAM_TOKEN", "secret-bot-token")
    monkeypatch.setenv("TELEGRAM_HEALTH_CHAT_ID", "123")

    def boom(req: object, timeout: int = 10):
        raise RuntimeError(f"failed {getattr(req, 'full_url', req)}")

    monkeypatch.setattr("urllib.request.urlopen", boom)
    with pytest.raises(RuntimeError, match="telegram send failed") as caught:
        telegram_send("sleeper exit send failed")
    assert "secret-bot-token" not in str(caught.value)
    assert "telegram.org" not in str(caught.value)


async def test_telegram_task_drains_queued_alerts(tmp_path: Path):
    sent: list[str] = []
    runtime = _runtime(tmp_path, send_telegram=sent.append)
    runtime.enqueue_telegram("sleeper exit send failed")
    runtime._stop = asyncio.Event()

    async def stop_soon() -> None:
        await asyncio.sleep(0.05)
        runtime.stop()

    await asyncio.gather(runtime._telegram_task(), stop_soon())
    assert sent == ["sleeper exit send failed"]
    assert runtime.telegram_queue == []


async def test_slow_detect_fetch_does_not_stall_feed_ingest(tmp_path: Path):
    """A ~7s explorer call must not stop the WS reader.

    This is the drain bug: detect ran synchronously on the event loop, so the
    relay saw a client that stopped reading and dropped it on its 2s write
    timeout.
    """
    owner = StateOwner(path=tmp_path / "state.json")
    owner.submit(SetLeader(LEADER))
    owner.drain()

    entered = asyncio.Event()

    def slow_fetch(_leader: str, _since: int):
        entered.set()
        time.sleep(1.0)
        return []

    runtime = _runtime(tmp_path, state=owner, fetch_leader_txs=slow_fetch)

    detect = asyncio.create_task(asyncio.to_thread(runtime.poll_detect))
    await asyncio.wait_for(entered.wait(), timeout=2.0)

    started = time.perf_counter()
    runtime.fire.ingest(FEED_ENVELOPE.read_text())
    ingest_ms = (time.perf_counter() - started) * 1000
    assert runtime.fire.last_sequence == 48_462_964
    assert ingest_ms < 250, f"ingest blocked {ingest_ms:.0f}ms behind detect"

    await asyncio.wait_for(detect, timeout=5.0)


def test_run_gathers_detect_in_a_thread_not_inline(tmp_path: Path):
    source = inspect.getsource(SleeperRuntime.run)
    assert "asyncio.to_thread(self.poll_detect)" in source
    assert "\n                self.poll_detect()" not in source


def test_warm_cache_reads_are_not_network_calls(tmp_path: Path):
    class Rpc:
        def __init__(self) -> None:
            self.calls = 0

        def get_balance(self, _addr: str) -> int:
            self.calls += 1
            return 7 * 10**17

        def get_block(self, number):
            self.calls += 1
            return {"number": 100, "timestamp": 1, "transactions": []} if number == "latest" else None

    rpc = Rpc()
    warm = WarmRpcCache(rpc=rpc, eoa=DEST)
    assert warm.balance() == 0
    assert warm.get_block("latest") is None
    assert rpc.calls == 0, "reads must not touch the transport"

    warm.refresh_balance()
    assert warm.balance() == 7 * 10**17
    before = rpc.calls
    for _ in range(50):
        warm.balance()
        warm.get_block("latest")
    assert rpc.calls == before


def test_json_rpc_reuses_one_client_per_endpoint():
    first = client_for("https://exec.example/rpc")
    again = client_for("https://exec.example/rpc")
    other = client_for("https://sequencer.example/rpc")
    assert first is again
    assert first is not other
    assert "httpx.Client(" not in inspect.getsource(JsonRpc.call)


def test_main_warms_the_same_client_the_send_path_uses():
    """A hand-built JsonRpc would leave the send to open a cold socket."""
    source = inspect.getsource(main)
    assert "JsonRpc(" not in source, "main must not build a client outside the cache"
    assert "client_for(settings.exec_rpc)" in source
    assert "client_for(seq_url).warm()" in source, "the fallback socket must be open too"


def test_derived_relay_health_ignores_socket_reconnects(tmp_path: Path):
    runtime = _runtime(tmp_path)
    runtime._relay_status = "down"
    runtime.fire._last_feed_mono = runtime.clock.monotonic()
    health = runtime._feed_health()
    assert health["relay"] == "up", "a fresh sequence outranks a reconnecting socket"
    assert health["socket"] == "down"


def test_derived_relay_health_thresholds():
    derive = SleeperRuntime.derive_relay
    assert derive(None) == "unknown"
    assert derive(0.0) == "up"
    assert derive(4.9) == "up"
    assert derive(7.0) == "degraded"
    assert derive(14.9) == "degraded"
    assert derive(15.1) == "down"
    assert derive(125.0) == "down"


def test_wake_sleeps_to_the_send_target_not_a_flat_tick(tmp_path: Path):
    fake = FakeClock(wall=1_700_000_000.0, monotonic=100.0)
    runtime = _runtime(
        tmp_path, clock=Clock(wall=fake.wall, monotonic=fake.monotonic)
    )
    assert runtime.next_wake_s() == pytest.approx(0.05), "idle uses the coarse tick"

    class Pending:
        target = 1_700_000_000.0 + 0.012

    runtime.fire._pending.append(Pending())
    assert runtime.next_wake_s() == pytest.approx(0.012, abs=1e-6)

    # already due: fall back to the coarse tick so a held pending cannot spin
    fake._wall = 1_700_000_000.0 + 1.0
    assert runtime.next_wake_s() == pytest.approx(0.05)


def test_consume_feed_does_not_tick_hot_per_frame():
    source = inspect.getsource(SleeperRuntime._consume_feed)
    assert "self.tick_hot()" not in source
    assert "self._wake.set()" in source


def test_feed_connect_raises_library_queue_and_size_limits():
    source = inspect.getsource(_default_feed_connect)
    assert "max_queue=FEED_MAX_QUEUE" in source
    assert "max_size=FEED_MAX_SIZE" in source
    assert "compression=None" in source
    assert FEED_MAX_QUEUE > 16
    assert FEED_MAX_SIZE > 1024 * 1024


def test_relay_unit_raises_write_timeout_above_nitro_default():
    unit = (
        Path(__file__).resolve().parents[2] / "deploy" / "sleeper-feed.service"
    ).read_text()
    assert "--node.feed.output.write-timeout=20s" in unit
    assert "--node.feed.output.addr=127.0.0.1" in unit


def test_detect_loop_polls_injected_fetch(tmp_path: Path):
    fetches: list[tuple[str, int]] = []

    def fetch_leader_txs(leader: str, since: int):
        fetches.append((leader, since))
        return []

    owner = StateOwner(path=tmp_path / "state.json")
    owner.submit(SetLeader(LEADER))
    owner.drain()
    fake = FakeClock(wall=1_700_000_000.0)
    clock = Clock(wall=fake.wall, monotonic=fake.monotonic)
    runtime = _runtime(
        tmp_path,
        state=owner,
        clock=clock,
        fetch_leader_txs=fetch_leader_txs,
        across_filled=lambda _addr: False,
    )
    assert isinstance(runtime.detect_loop, DetectLoop)
    runtime.poll_detect()
    assert fetches
    assert fetches[0][0] == LEADER


def test_run_is_async_and_attaches_local_feed():
    assert inspect.iscoroutinefunction(SleeperRuntime.run)
    src = inspect.getsource(SleeperRuntime.run)
    assert "feed" in src.lower()
    assert "ingest" in src.lower()


def test_require_local_feed_url_allows_loopback_and_rejects_remote():
    require_local_feed_url("ws://127.0.0.1:9642/feed")
    require_local_feed_url("ws://localhost:9642/feed")
    with pytest.raises(ValueError, match="non-local"):
        require_local_feed_url("ws://example.com/feed")
    with pytest.raises(ValueError, match="non-local"):
        require_local_feed_url("wss://evil.example/feed")
    assert urlparse("ws://127.0.0.1:9642/feed").hostname == "127.0.0.1"


def test_feed_health_unknown_age_at_boot_is_not_numeric_stall(tmp_path: Path):
    runtime = _runtime(tmp_path)
    health = runtime._feed_health()
    assert health["last_sequence_age_s"] is None
    assert health["relay"] in ("unknown", "down", "up")
    assert health["sequence"] is None
    assert health["fallback"] == "idle"
    runtime.fire.ingest(FEED_ENVELOPE.read_text())
    stamped = runtime._feed_health()
    assert stamped["last_sequence_age_s"] is not None
    assert stamped["last_sequence_age_s"] >= 0
    assert stamped["watermark"] == 48_462_964
    assert stamped["sequence"] == 48_462_964
    assert stamped["last_l2_ts"] == 1_787_936_689
    assert stamped["feed_lag_ms"] is not None


@pytest.mark.asyncio
async def test_run_consumes_injected_feed_envelope(tmp_path: Path):
    envelope = FEED_ENVELOPE.read_text()

    async def feed_connect(url: str):
        host = (urlparse(url).hostname or "").lower()
        assert host in {"127.0.0.1", "localhost"}

        async def frames():
            yield envelope
            await asyncio.Event().wait()

        return frames()

    settings = Settings(control_token=TOKEN, bind_host="127.0.0.1", bind_port=0)
    runtime = _runtime(tmp_path, settings=settings, feed_connect=feed_connect)
    task = asyncio.create_task(runtime.run())
    try:
        for _ in range(100):
            if runtime.fire.cursor.watermark == 48_462_964:
                break
            await asyncio.sleep(0.02)
        assert runtime.fire.cursor.watermark == 48_462_964
        assert runtime.state.snapshot().feed_watermark == 48_462_964
    finally:
        runtime.stop()
        await asyncio.wait_for(task, timeout=3)


def test_settings_blockscout_use_sleeper_prefix():
    settings = Settings()
    assert settings.arb_blockscout.startswith("https://")
    assert settings.rh_blockscout.startswith("https://")
    assert "blockscout" in settings.arb_blockscout.lower()
    assert "blockscout" in settings.rh_blockscout.lower()
