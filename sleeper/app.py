"""Process supervisor: state owner, detect poll, shadow fire, HTTP.

Hot path (`tick_hot`) syncs `ShadowFire.armed` from state candidates then
runs `ShadowFire.tick`. It must not await dashboard or Telegram HTTP —
Telegram is enqueue-only. Local Nitro feed is attached in `run`.
"""

from __future__ import annotations

import asyncio
import json
import logging
import os
import threading
import time
import urllib.parse
import urllib.request
from collections.abc import AsyncIterator, Awaitable, Callable
from typing import Any
from urllib.parse import urlparse

import uvicorn
import websockets

from clock import Clock
from detect import (
    AcrossFilled,
    BlockscoutClient,
    FetchLeaderTxs,
    SprayDetector,
    WarmJsonClient,
)
from eth_account import Account
from exit import ExitEngine
from feed import require_fast_ecdsa
from fire import ShadowFire
from pons import LIVE_FEE_POLICY, SnipeTerms
from reconcile import SendReconciler
from rpc import JsonRpc, client_for, send_raw_exec_then_sequencer
from state import StateOwner
from web import Settings, create_app

__all__ = ["DetectLoop", "Settings", "SleeperRuntime", "require_local_feed_url"]

log = logging.getLogger("sleeper")

ZERO_EOA = "0x0000000000000000000000000000000000000000"
# Funding lands ~1h before a launch, so a 2s leader scan bought nothing and cost
# one ~7s blocking explorer call plus two per candidate every 2s.
DETECT_INTERVAL_S = 15.0
HOT_TICK_S = 0.05
RECONCILE_INTERVAL_S = 0.2
RECONCILE_IDLE_S = HOT_TICK_S * 10
TELEGRAM_DRAIN_S = 1.0
SELECTOR_BALANCE_OF = bytes.fromhex("70a08231")
WAKE_FLOOR_S = 0.001
# Dashboard/health thresholds on sequence age. Matches the healthcheck timer,
# which alerts past 15s and ignores single socket blips.
FEED_UP_S = 5.0
FEED_DEGRADED_S = 15.0
WARM_BALANCE_S = 5.0
WARM_BLOCK_S = 1.0
ETH_USD_REFRESH_S = 60.0
COINBASE_ETH_USD = "https://api.coinbase.com/v2/prices/ETH-USD/spot"
# Refill blocks a little before `fire.FEED_SILENCE_S` so the RPC fallback finds
# them already cached instead of blocking on a fetch.
FEED_SILENCE_WARM_S = 3.0
FEED_BACKOFF_S = 0.1
FEED_BACKOFF_MAX_S = 5.0
FEED_MAX_QUEUE = 2048
FEED_MAX_SIZE = 32 * 1024 * 1024
LOCAL_FEED_HOSTS = frozenset({"127.0.0.1", "localhost"})

FeedConnect = Callable[[str], Awaitable[AsyncIterator[str]] | AsyncIterator[str]]


def _noop_fetch(_leader: str, _since: int) -> list:
    return []


def _noop_filled(_addr: str) -> bool:
    return False


def require_local_feed_url(url: str) -> None:
    host = (urlparse(url).hostname or "").lower()
    if host not in LOCAL_FEED_HOSTS:
        raise ValueError(f"refusing non-local sleeper feed host {host!r}")


def telegram_send(text: str) -> None:
    """Post `text` to the health chat. No-op when Telegram env is unset.

    Reads TELEGRAM_TOKEN plus TELEGRAM_HEALTH_CHAT_ID, falling back to
    TELEGRAM_CHAT_ID so a single-chat deploy still receives desk alerts.
    Transport errors are re-raised without the request URL, which would
    leak the bot token.
    """
    token = os.environ.get("TELEGRAM_TOKEN") or ""
    chat = (
        os.environ.get("TELEGRAM_HEALTH_CHAT_ID")
        or os.environ.get("TELEGRAM_CHAT_ID")
        or ""
    )
    if not token or not chat:
        return
    body = urllib.parse.urlencode({"chat_id": chat, "text": text}).encode()
    req = urllib.request.Request(
        f"https://api.telegram.org/bot{token}/sendMessage",
        data=body,
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            json.loads(resp.read())
    except Exception:
        raise RuntimeError("telegram send failed") from None


async def _default_feed_connect(url: str) -> Any:
    # Library defaults are max_queue=16 / max_size=1MiB / compression="deflate".
    # A full queue stops the transport read, which is what the relay sees as a
    # slow client; an oversized catchup frame is a hard 1009 close; and offering
    # deflate is what produces the relay's "compression not negotiated" warning.
    return await websockets.connect(
        url,
        max_queue=FEED_MAX_QUEUE,
        max_size=FEED_MAX_SIZE,
        compression=None,
    )


class WarmRpcCache:
    """Last known balance and blocks, refreshed off the event loop.

    `ShadowFire` takes plain synchronous callables, and the hot path must never
    perform network I/O: a blocking JSON-RPC round trip inside the 225ms entry
    window also stops the WS reader long enough for the relay to drop us as a
    slow client. Reads here are dict/int lookups; refills happen in a thread.
    """

    def __init__(
        self,
        *,
        rpc: JsonRpc | None,
        eoa: str,
        block_ttl_s: float = WARM_BLOCK_S,
    ) -> None:
        self._rpc = rpc
        self._eoa = eoa
        self._block_ttl_s = block_ttl_s
        self.balance_wei = 0
        self.balance_stamp: float | None = None
        self.last_error: str | None = None
        self._blocks: dict[Any, Any] = {}

    @property
    def enabled(self) -> bool:
        return self._rpc is not None and self._eoa != ZERO_EOA

    def balance(self) -> int:
        return self.balance_wei

    def get_block(self, number: Any) -> Any:
        """Non-blocking read of the last crawl. `None` until a refill lands."""
        return self._blocks.get(number)

    def refresh_balance(self) -> None:
        if self._rpc is None or self._eoa == ZERO_EOA:
            return
        try:
            self.balance_wei = self._rpc.get_balance(self._eoa)
            self.balance_stamp = time.time()
            self.last_error = None
        except Exception as exc:
            self.last_error = f"balance: {type(exc).__name__}"

    def refresh_blocks(self) -> None:
        """Crawl latest and latest-2 so the RPC fallback has them in hand."""
        if self._rpc is None:
            return
        try:
            latest = self._rpc.get_block("latest")
            if not latest:
                return
            number = int(str(latest.get("number")), 16) if isinstance(
                latest.get("number"), str
            ) else int(latest.get("number") or 0)
            target = number - 2
            block = self._rpc.get_block(target)
            fresh: dict[Any, Any] = {"latest": latest}
            if block:
                fresh[target] = block
            self._blocks = fresh
            self.last_error = None
        except Exception as exc:
            self.last_error = f"block: {type(exc).__name__}"


def parse_coinbase_eth_usd(payload: Any) -> float:
    amount = (payload or {}).get("data", {}).get("amount")
    usd = float(amount)
    if usd <= 0:
        raise ValueError("eth usd must be positive")
    return usd


class EthUsdCache:
    """Spot ETH-USD for the dashboard. Never on the fire path."""

    def __init__(self, get_json: Callable[[str], Any] | None = None) -> None:
        self._get_json = get_json
        self.usd: float | None = None
        self.last_error: str | None = None

    def refresh(self) -> None:
        try:
            if self._get_json is not None:
                payload = self._get_json(COINBASE_ETH_USD)
            else:
                import httpx

                payload = httpx.get(COINBASE_ETH_USD, timeout=8.0).json()
            self.usd = parse_coinbase_eth_usd(payload)
            self.last_error = None
        except Exception as exc:
            self.last_error = type(exc).__name__


class DetectLoop:
    """Periodic `SprayDetector.poll` with injected transports."""

    def __init__(self, detector: SprayDetector, interval_s: float = DETECT_INTERVAL_S) -> None:
        self.detector = detector
        self.interval_s = interval_s

    def poll_once(self) -> None:
        self.detector.poll()


class SleeperRuntime:
    """Owns state, detect, shadow fire, and the dashboard ASGI app."""

    def __init__(
        self,
        *,
        state: StateOwner,
        settings: Settings,
        clock: Clock | None = None,
        fetch_leader_txs: FetchLeaderTxs | None = None,
        fetch_addr_txs: FetchLeaderTxs | None = None,
        across_filled: AcrossFilled | None = None,
        fire: ShadowFire | None = None,
        detector: SprayDetector | None = None,
        feed_connect: FeedConnect | None = None,
        sleeper_eoa: str | None = None,
        live: bool | None = None,
        private_key: str | bytes | None = None,
        get_block: Callable[[Any], Any] | None = None,
        balance_wei: int | Callable[[], int] | None = None,
        broadcast: Callable[[bytes], None] | None = None,
        warm: WarmRpcCache | None = None,
        eth_usd: EthUsdCache | None = None,
        get_receipt: Callable[[str], Any] | None = None,
        token_balance: int | Callable[[], int] | None = None,
        send_telegram: Callable[[str], None] | None = None,
    ) -> None:
        self.state = state
        self.settings = settings
        self.clock = clock or Clock()
        self.warm = warm
        self.eth_usd = eth_usd or EthUsdCache()
        self.telegram_queue: list[str] = []
        self._telegram_lock = threading.Lock()
        self._send_telegram = send_telegram
        self.dump_log: list[Any] = []
        self._feed_connect = feed_connect or _default_feed_connect
        self._relay_status = "unknown"
        self._server: uvicorn.Server | None = None
        eoa = sleeper_eoa or ZERO_EOA
        use_live = settings.live if live is None else live
        key = private_key if private_key is not None else (settings.private_key or None)
        if key == "":
            key = None
        self.detector = detector or SprayDetector(
            state=state,
            clock=self.clock,
            fetch_leader_txs=fetch_leader_txs or _noop_fetch,
            across_filled=across_filled or _noop_filled,
            fetch_addr_txs=fetch_addr_txs,
        )
        self.detect_loop = DetectLoop(self.detector)
        self.fire = fire or ShadowFire(
            state=state,
            clock=self.clock,
            fee_policy=LIVE_FEE_POLICY,
            snipe_terms=SnipeTerms(start_bps=9900, seconds=3),
            sleeper_eoa=eoa,
            armed=(),
            balance_wei=0 if balance_wei is None else balance_wei,
            get_block=get_block,
            live=use_live,
            private_key=key,
            broadcast=broadcast,
        )
        self.exiter = ExitEngine(
            state=state,
            clock=self.clock,
            sleeper_eoa=eoa,
            dump_log=self.dump_log,
            live=use_live,
            private_key=key,
            broadcast=broadcast,
            swapper_v4=settings.swapper_v4 or None,
            token_balance=0 if token_balance is None else token_balance,
            alert=self.enqueue_telegram,
        )
        self.reconciler = SendReconciler(
            state=state,
            get_receipt=get_receipt,
            sleeper_eoa=eoa,
            on_fill=self.exiter.on_fill,
            on_closed=self.on_exit_closed,
            on_exit_reverted=self.on_exit_reverted,
            alert=self.enqueue_telegram,
        )
        self._snap: Any = None
        self.app = create_app(
            state=state,
            settings=settings,
            detector=self.detector,
            dump_log=self.dump_log,
            feed_health=self._feed_health,
            clock_offset_ms=lambda: self.fire.clock_offset_ms,
            detect_source=self._detect_source,
            exiter=self.exiter,
            get_live=lambda: self.fire.live,
            set_live=self.set_send_live,
            wallet=self.wallet_json,
        )
        self._stop = asyncio.Event()
        self._wake = asyncio.Event()

    @staticmethod
    def derive_relay(age_s: float | None) -> str:
        """Health is sequence freshness, not socket state.

        Reconnects are normal — the relay kicks slow clients and Python dials
        straight back — so reporting the raw socket painted the dashboard down
        during healthy operation. Only a real sequence stall is unhealthy.
        """
        if age_s is None:
            return "unknown"
        if age_s <= FEED_UP_S:
            return "up"
        if age_s <= FEED_DEGRADED_S:
            return "degraded"
        return "down"

    def _feed_health(self) -> dict[str, Any]:
        last = self.fire._last_feed_mono
        age = None if last is None else max(0.0, self.clock.monotonic() - last)
        fallback = "rpc" if self.fire._rpc_crawled else "idle"
        return {
            "relay": self.derive_relay(age),
            "socket": self._relay_status,
            "last_sequence_age_s": age,
            "fallback": fallback,
            "watermark": self.fire.cursor.watermark,
            "sequence": self.fire.last_sequence,
            "last_l2_ts": self.fire.last_l2_ts,
            "feed_lag_ms": self.fire.feed_lag_ms,
        }

    def _detect_source(self) -> str | None:
        if self.fire.intents:
            return self.fire.intents[-1].detect_source
        return None

    def wallet_json(self) -> dict[str, Any]:
        eoa = self.fire.sleeper_eoa
        if not eoa or eoa == ZERO_EOA:
            return {
                "eoa": None,
                "balance_eth": None,
                "eth_usd": self.eth_usd.usd,
                "balance_usd": None,
            }
        if self.warm is not None:
            wei = int(self.warm.balance_wei)
        else:
            bal = self.fire.balance_wei
            wei = int(bal() if callable(bal) else (bal or 0))
        eth = wei / 10**18
        px = self.eth_usd.usd
        return {
            "eoa": eoa,
            "balance_eth": eth,
            "eth_usd": px,
            "balance_usd": None if px is None else eth * px,
        }

    def tick_hot(self) -> None:
        snap = self.state.snapshot()
        self._snap = snap
        self.fire.set_armed(
            row["addr"] for row in snap.candidates.values() if row.get("armed")
        )
        self.fire.tick()
        self.exiter.tick()
        self._snap = self.state.snapshot()

    def next_wake_s(self) -> float:
        """Sleep until the next scheduled send, not a fixed poll interval.

        The send window is only `entry_deadline_ms - boundary_guard_ms` wide
        (225ms by default), so a flat 50ms tick could burn a fifth of it and
        made the 25ms boundary guard meaningless. The exit deadline is a
        scheduled send too: without it the exit fires up to HOT_TICK_S late
        however good the deadline is.
        """
        now = self.clock.wall()
        gaps = [item.target - now for item in self.fire.pending_launches if item.target > now]
        snap = self._snap
        if snap is not None:
            pos = snap.open_position
            if pos is not None:
                deadline = pos.exit.hold_deadline_unix
                if pos.exit.mode == "hold_secs" and deadline is not None and deadline > now:
                    gaps.append(deadline - now)
            elif snap.pending_entry is not None and snap.pending_entry.plan is not None:
                deadline = snap.pending_entry.plan.hold_deadline_unix
                if deadline is not None and deadline > now:
                    gaps.append(deadline - now)
        if not gaps:
            return HOT_TICK_S
        return max(WAKE_FLOOR_S, min(HOT_TICK_S, min(gaps)))

    def poll_detect(self) -> None:
        self.detect_loop.poll_once()

    def set_send_live(self, live: bool) -> None:
        """Dashboard SHADOW/LIVE. Restart still boots from SLEEPER_LIVE."""
        value = bool(live)
        self.fire.live = value
        self.exiter.live = value

    def enqueue_telegram(self, text: str) -> None:
        """Hot-path safe: log + queue. HTTP happens in drain_telegram."""
        log.info("%s", text)
        with self._telegram_lock:
            self.telegram_queue.append(text)

    def drain_telegram(self) -> None:
        """Send queued alerts. No-op when no sender is wired (tests)."""
        sender = self._send_telegram
        if sender is None:
            return
        while True:
            with self._telegram_lock:
                if not self.telegram_queue:
                    return
                text = self.telegram_queue.pop(0)
            try:
                sender(text)
            except Exception:
                log.exception("sleeper telegram send failed")

    def on_exit_closed(self, exit_tx_hash: str | None, block_number: int) -> None:
        """Exit confirmed: free the desk, then clear per-position engine scratch."""
        self.state.close_position(exit_tx_hash)
        self.exiter.reset_for_next()
        self.enqueue_telegram(
            f"sleeper exit confirmed in block {block_number}: {exit_tx_hash}"
        )

    def on_exit_reverted(self, exit_tx_hash: str) -> None:
        """Keep the position; drop the mined nonce so a dump signs a new one."""
        self.state.set_exit_tx_hash(None)
        self.state.set_presigned(None, None, False)
        self.exiter.reset_for_next()

    def stop(self) -> None:
        self._stop.set()
        self._wake.set()
        if self._server is not None:
            self._server.should_exit = True

    async def _reconcile_task(self) -> None:
        """Background receipt poll. Isolated so a poll exception cannot kill run()."""
        while not self._stop.is_set():
            # Blocking JSON-RPC: must not run on the event loop, and must
            # never be called from tick_hot.
            try:
                outcome = await asyncio.to_thread(self.reconciler.poll)
            except Exception:
                self.enqueue_telegram("sleeper reconcile poll failed")
                outcome = None
            idle = RECONCILE_IDLE_S if outcome is None else RECONCILE_INTERVAL_S
            try:
                await asyncio.wait_for(self._stop.wait(), timeout=idle)
            except TimeoutError:
                continue

    async def _telegram_task(self) -> None:
        """Drain the alert queue off the hot path. Telegram HTTP is blocking."""
        while not self._stop.is_set():
            try:
                await asyncio.to_thread(self.drain_telegram)
            except Exception:
                log.exception("sleeper telegram drain failed")
            try:
                await asyncio.wait_for(self._stop.wait(), timeout=TELEGRAM_DRAIN_S)
            except TimeoutError:
                continue

    async def run(self) -> None:
        """HTTP + detect poll + local feed WS into `ShadowFire.ingest`."""
        require_local_feed_url(self.settings.feed_ws)
        self._stop = asyncio.Event()
        self._wake = asyncio.Event()
        config = uvicorn.Config(
            self.app,
            host=self.settings.bind_host,
            port=self.settings.bind_port,
            log_level="info",
        )
        server = uvicorn.Server(config)
        self._server = server

        async def _detect_task() -> None:
            while not self._stop.is_set():
                # Blocking explorer HTTP: ~7s per call, one per leader scan plus
                # up to two per candidate. On the loop it starves the WS reader.
                await asyncio.to_thread(self.poll_detect)
                try:
                    await asyncio.wait_for(self._stop.wait(), timeout=self.detect_loop.interval_s)
                except TimeoutError:
                    continue

        async def _warm_task() -> None:
            last_block_refresh = 0.0
            last_usd: float | None = None
            while not self._stop.is_set():
                warm = self.warm
                if warm is not None:
                    await asyncio.to_thread(warm.refresh_balance)
                    now = self.clock.monotonic()
                    stale = self.fire._last_feed_mono
                    silent = stale is not None and now - stale >= FEED_SILENCE_WARM_S
                    if silent and now - last_block_refresh >= WARM_BLOCK_S:
                        await asyncio.to_thread(warm.refresh_blocks)
                        last_block_refresh = now
                now = self.clock.monotonic()
                if last_usd is None or now - last_usd >= ETH_USD_REFRESH_S:
                    await asyncio.to_thread(self.eth_usd.refresh)
                    last_usd = now
                try:
                    await asyncio.wait_for(self._stop.wait(), timeout=WARM_BALANCE_S)
                except TimeoutError:
                    continue

        async def _hot_task() -> None:
            while not self._stop.is_set():
                self.tick_hot()
                self._wake.clear()
                try:
                    await asyncio.wait_for(
                        self._wake.wait(), timeout=self.next_wake_s()
                    )
                except TimeoutError:
                    continue

        await asyncio.gather(
            server.serve(),
            _detect_task(),
            self._reconcile_task(),
            self._telegram_task(),
            _hot_task(),
            _warm_task(),
            self._feed_task(),
        )

    async def _feed_task(self) -> None:
        url = self.settings.feed_ws
        require_local_feed_url(url)
        delay = FEED_BACKOFF_S
        while not self._stop.is_set():
            session = asyncio.create_task(self._consume_feed(url))
            stopper = asyncio.create_task(self._stop.wait())
            done, pending = await asyncio.wait(
                {session, stopper}, return_when=asyncio.FIRST_COMPLETED
            )
            for task in pending:
                task.cancel()
                try:
                    await task
                except asyncio.CancelledError:
                    pass
            if stopper in done:
                break
            self._relay_status = "down"
            connected = False
            if session in done:
                try:
                    session.result()
                    connected = True
                except Exception:
                    connected = False
            try:
                await asyncio.wait_for(self._stop.wait(), timeout=delay)
            except TimeoutError:
                pass
            if connected:
                delay = FEED_BACKOFF_S
            else:
                delay = min(delay * 2, FEED_BACKOFF_MAX_S)

    async def _consume_feed(self, url: str) -> None:
        conn = self._feed_connect(url)
        if asyncio.iscoroutine(conn) or asyncio.isfuture(conn):
            conn = await conn
        self._relay_status = "up"
        try:
            async for frame in conn:
                if self._stop.is_set():
                    break
                if isinstance(frame, bytes):
                    frame = frame.decode("utf-8")
                for batch in self.fire.ingest(str(frame)):
                    # Cheap: a hash comparison over already-decoded txs.
                    self.exiter.on_batch(batch)
                # Re-anchor (and pending launches) must move the send: wake
                # so next_wake_s recomputes against the current deadline.
                self._wake.set()
        finally:
            closer = getattr(conn, "aclose", None) or getattr(conn, "close", None)
            if callable(closer):
                result = closer()
                if asyncio.iscoroutine(result):
                    try:
                        await result
                    except Exception:
                        pass
            self._relay_status = "down"


def main() -> None:
    require_fast_ecdsa()
    settings = Settings()
    state = StateOwner(path=settings.state_path)
    key = settings.private_key or None
    eoa = ZERO_EOA
    if key:
        eoa = Account.from_key(key).address
    rpc = client_for(settings.exec_rpc) if settings.exec_rpc else None
    seq_url = settings.sequencer_rpc
    client = BlockscoutClient(
        arb_base=settings.arb_blockscout,
        rh_base=settings.rh_blockscout,
        get_json=WarmJsonClient(api_key=settings.blockscout_key),
        rh_balance=(rpc.get_balance if rpc is not None else None),
    )

    warm = WarmRpcCache(rpc=rpc, eoa=eoa)
    if rpc is not None:
        rpc.warm()
        # The sequencer endpoint answers only send-shaped methods, so this probe
        # returns False. The handshake still lands, which is the point: the
        # fallback socket is open before a send needs it.
        client_for(seq_url).warm()
        warm.refresh_balance()

    def broadcast(raw: bytes) -> None:
        if not settings.exec_rpc:
            raise RuntimeError("SLEEPER_EXEC_RPC is required for live send")
        send_raw_exec_then_sequencer(raw, exec_url=settings.exec_rpc, sequencer_url=seq_url)

    def token_balance() -> int:
        pos = state.snapshot().open_position
        if pos is None or rpc is None:
            return 0
        data = SELECTOR_BALANCE_OF + bytes.fromhex(eoa[2:].rjust(64, "0"))
        return int.from_bytes(rpc.call_contract(pos.token, data), "big")

    runtime = SleeperRuntime(
        state=state,
        settings=settings,
        fetch_leader_txs=client.fetch_leader_txs,
        fetch_addr_txs=client.fetch_addr_txs,
        across_filled=client.across_filled,
        sleeper_eoa=eoa,
        live=settings.live,
        private_key=key,
        get_block=warm.get_block if rpc is not None else None,
        balance_wei=warm.balance if rpc is not None else 0,
        broadcast=broadcast,
        warm=warm,
        get_receipt=rpc.get_receipt if rpc is not None else None,
        token_balance=token_balance if rpc is not None else 0,
        send_telegram=telegram_send,
    )
    asyncio.run(runtime.run())


if __name__ == "__main__":
    main()
