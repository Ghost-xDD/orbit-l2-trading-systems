"""Arb spray + Across confirm. Callers inject fetch; no live HTTP."""

from __future__ import annotations

from collections.abc import Callable, Sequence
from dataclasses import dataclass
from datetime import datetime, timezone
from typing import Any
from urllib.parse import urlencode

from eth_abi import decode
from eth_utils import keccak, to_checksum_address

from clock import Clock
from state import (
    clamp_backfill_hours,
    ClearCandidates,
    DropCandidatesNotMatching,
    ExpireCandidate,
    SetLeader,
    StateOwner,
    UpsertCandidate,
)

ARM_BAND_MIN_WEI = 65 * 10**15
ARM_BAND_MAX_WEI = 120 * 10**15
# RH-side balance that counts as an Across fill for a fresh spray EOA. Well under
# the 0.065 band floor (relayer fee + gas shrink the arrival) and well over dust.
ACROSS_MIN_FILL_WEI = 50 * 10**15
SPRAY_WINDOW_S = 30
WATCH_TTL_S = 6 * 3600
# Bridge-lookup backoff by candidate age: every scan while fresh, then rarer.
BRIDGE_FRESH_S = 5 * 60
BRIDGE_WARM_S = 3600
BRIDGE_WARM_GAP_S = 60.0
BRIDGE_STALE_GAP_S = 600.0
BACKFILL_S = 6 * 3600
# Leader Arb `from` pages after the first fetch. Detect still ticks every
# 15s so dest LiFi/Across keep their own cadence; this only skips repeating
# the same current `backfill_hours` leader walk. Prefund sits ~1h, so 15s
# bought nothing.
LEADER_REFRESH_S = 60.0
# One Blockscout page is 50 txs. A hive spray is ~50 native outs plus
# leftover/LiFi, so a single unfiltered page misses dests. Cap pages so a
# stuck cursor cannot burn the daily credit budget.
ADDR_TX_PAGE_CAP = 20
ROBINHOOD_CHAIN_ID = 4663
LIFI_DIAMOND_ARB = to_checksum_address("0x1231deb6f5749ef6ce6943a275a1d3e7486f4eae")
SELECTOR_BUY = bytes.fromhex("59a87bc1")

_BRIDGE_T = "(bytes32,string,string,address,address,address,uint256,uint256,bool,bool)"
_ACROSS_T = "(bytes32,bytes32,bytes32,bytes32,uint256,uint128,bytes32,uint32,uint32,uint32,bytes)"
SELECTOR_ACROSS_V4 = keccak(text=f"startBridgeTokensViaAcrossV4({_BRIDGE_T},{_ACROSS_T})")[:4]
_SWAP_T = "(address,address,address,address,uint256,bytes,bool)"
SELECTOR_SWAP_ACROSS_V4 = keccak(
    text=f"swapAndStartBridgeTokensViaAcrossV4({_BRIDGE_T},{_SWAP_T}[],{_ACROSS_T})"
)[:4]
_DETECT_TERMINAL = frozenset({"armed", "attempted", "disarmed", "expired"})

FetchLeaderTxs = Callable[[str, int], Sequence[Any]]
AcrossFilled = Callable[[str], Any]


@dataclass(frozen=True)
class ArbTx:
    tx_hash: str
    from_: str
    to: str | None
    value: int
    input: bytes = b""
    timestamp: int = 0
    to_is_contract: bool = False


@dataclass(frozen=True)
class AcrossStart:
    receiver: str
    destination_chain_id: int
    integrator: str = ""


def _lower(value: str | None) -> str:
    return (value or "").lower()


def classify_native_out(tx: ArbTx) -> str | None:
    if tx.to is None:
        return None
    if _lower(tx.to) == _lower(LIFI_DIAMOND_ARB):
        return None
    if tx.to_is_contract:
        return None
    if tx.input not in (b"", b"\x00"):
        return None
    if not ARM_BAND_MIN_WEI <= tx.value <= ARM_BAND_MAX_WEI:
        return None
    return "watching_across"


def cluster_spray(
    txs: Sequence[ArbTx], window_s: float = SPRAY_WINDOW_S
) -> list[list[ArbTx]]:
    ordered = sorted(txs, key=lambda item: item.timestamp)
    if not ordered:
        return []
    groups: list[list[ArbTx]] = [[ordered[0]]]
    for tx in ordered[1:]:
        if tx.timestamp - groups[-1][-1].timestamp <= window_s:
            groups[-1].append(tx)
        else:
            groups.append([tx])
    return groups


def decode_across_v4_start(data: bytes) -> AcrossStart | None:
    if len(data) < 4:
        return None
    selector = data[:4]
    payload = data[4:]
    try:
        if selector == SELECTOR_ACROSS_V4:
            bridge, _across = decode([_BRIDGE_T, _ACROSS_T], payload)
        elif selector == SELECTOR_SWAP_ACROSS_V4:
            bridge, _swaps, _across = decode(
                [_BRIDGE_T, f"{_SWAP_T}[]", _ACROSS_T], payload
            )
        else:
            return None
    except Exception:
        return None
    receiver = to_checksum_address(bridge[5])
    dest_chain = int(bridge[7])
    integrator = str(bridge[2] or "")
    return AcrossStart(
        receiver=receiver,
        destination_chain_id=dest_chain,
        integrator=integrator,
    )


def _parse_ts(value: Any) -> int:
    if value is None:
        return 0
    if isinstance(value, (int, float)):
        return int(value)
    text = str(value).strip()
    if text.isdigit():
        return int(text)
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    parsed = datetime.fromisoformat(text)
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return int(parsed.timestamp())


def _parse_addr(value: Any) -> str | None:
    if value is None:
        return None
    if isinstance(value, dict):
        raw = value.get("hash")
        return str(raw) if raw else None
    text = str(value)
    return text or None


def _parse_input(value: Any) -> bytes:
    if not value:
        return b""
    if isinstance(value, (bytes, bytearray)):
        return bytes(value)
    text = str(value)
    if text in ("0x", "0X"):
        return b""
    if text.startswith(("0x", "0X")):
        text = text[2:]
    return bytes.fromhex(text) if text else b""


def _parse_value(value: Any) -> int:
    if value is None:
        return 0
    if isinstance(value, int):
        return value
    text = str(value)
    if text.startswith(("0x", "0X")):
        return int(text, 16)
    return int(text)


def parse_blockscout_items(items: Sequence[dict[str, Any]]) -> list[ArbTx]:
    out: list[ArbTx] = []
    for item in items:
        to_obj = item.get("to")
        to_is_contract = False
        if isinstance(to_obj, dict):
            to_is_contract = bool(to_obj.get("is_contract"))
        out.append(
            ArbTx(
                tx_hash=str(item.get("hash") or ""),
                from_=_parse_addr(item.get("from")) or "",
                to=_parse_addr(to_obj),
                value=_parse_value(item.get("value")),
                input=_parse_input(item.get("raw_input") or item.get("input")),
                timestamp=_parse_ts(item.get("timestamp")),
                to_is_contract=to_is_contract,
            )
        )
    return out


def _as_tx(row: Any) -> ArbTx:
    if isinstance(row, ArbTx):
        return row
    if isinstance(row, dict):
        return parse_blockscout_items([row])[0]
    raise TypeError(f"unsupported tx row: {type(row)!r}")


def _fill_status(raw: Any) -> tuple[bool, float | None]:
    if raw is False or raw is None:
        return False, None
    if raw is True:
        return True, None
    if isinstance(raw, (int, float)):
        return True, float(raw)
    return bool(raw), None


class SprayDetector:
    """Leader Arb native spray → watching_across → Across-filled armed."""

    def __init__(
        self,
        *,
        state: StateOwner,
        clock: Clock,
        fetch_leader_txs: FetchLeaderTxs,
        across_filled: AcrossFilled,
        fetch_addr_txs: FetchLeaderTxs | None = None,
        spray_window_s: float = SPRAY_WINDOW_S,
        watch_ttl_s: float = WATCH_TTL_S,
        backfill_s: float = BACKFILL_S,
    ) -> None:
        self.state = state
        self.clock = clock
        self.fetch_leader_txs = fetch_leader_txs
        self.across_filled = across_filled
        self.fetch_addr_txs = fetch_addr_txs or fetch_leader_txs
        self.spray_window_s = spray_window_s
        self.watch_ttl_s = watch_ttl_s
        self.backfill_s = backfill_s
        self.last_warm_error: str | None = None
        self._bridge_checked: dict[str, float] = {}
        self._leader_cache_key: str | None = None
        self._leader_cache_rows: list[Any] | None = None
        self._leader_cache_at: float | None = None

    def _bridge_check_due(self, dest: str, existing: dict[str, Any]) -> bool:
        """Back off the bridge lookup as a candidate goes stale.

        Most of a spray never bridges (mixed jobs in the same band), and those
        rows sit in `watching_across` for the full 6h TTL. Polling every one of
        them on every scan is the bulk of the explorer bill.
        """
        last = self._bridge_checked.get(_lower(dest))
        if last is None:
            return True
        started = existing.get("watching_since")
        age = 0.0 if started is None else max(0.0, self.clock.wall() - float(started))
        if age < BRIDGE_FRESH_S:
            gap = 0.0
        elif age < BRIDGE_WARM_S:
            gap = BRIDGE_WARM_GAP_S
        else:
            gap = BRIDGE_STALE_GAP_S
        return self.clock.monotonic() - last >= gap

    def set_leader(self, address: str, *, scan: bool = True) -> None:
        snap = self.state.snapshot()
        old = snap.leader
        if old and _lower(old) != _lower(address):
            self.state.submit(ClearCandidates())
        else:
            self.state.submit(DropCandidatesNotMatching(address))
        self.state.submit(SetLeader(address))
        self.state.drain()
        # A new paste is the initial fetch. Drop the 60s page cache so the next
        # `_scan` actually hits the explorer; dest cadence is unchanged.
        self._leader_cache_key = None
        self._leader_cache_rows = None
        self._leader_cache_at = None
        # A dashboard paste must not run this on the asyncio loop. `_scan` is
        # blocking explorer HTTP (seconds per address, many dests in the current
        # `backfill_hours` window) and a live Set-leader click froze uvicorn +
        # the feed reader. Tests still scan immediately; the HTTP route passes
        # scan=False and the detect thread's next poll uses the same
        # knob-driven `_since`.
        if scan:
            self.backfill()

    def backfill(self) -> None:
        self._scan()

    def poll(self) -> None:
        self._scan()

    def _backfill_s(self) -> float:
        hours = clamp_backfill_hours(self.state.snapshot().knobs.backfill_hours)
        return float(hours * 3600)

    def _since(self) -> int:
        return int(self.clock.wall() - self._backfill_s())

    def _leader_txs(self, leader: str) -> Sequence[Any]:
        """Reuse the last leader page for `LEADER_REFRESH_S` after the first pull.

        Detect still runs every 15s. Dest LiFi/Across use this cached spray
        list; only the Arb `from` explorer walk is throttled.
        """
        hours = clamp_backfill_hours(self.state.snapshot().knobs.backfill_hours)
        key = f"{_lower(leader)}:{hours}"
        now = self.clock.monotonic()
        cached = self._leader_cache_rows
        if (
            cached is not None
            and self._leader_cache_key == key
            and self._leader_cache_at is not None
            and now - self._leader_cache_at < LEADER_REFRESH_S
        ):
            return cached
        rows = list(self.fetch_leader_txs(leader, self._since()))
        self._leader_cache_key = key
        self._leader_cache_rows = rows
        self._leader_cache_at = now
        return rows

    def _scan(self) -> None:
        snap = self.state.snapshot()
        leader = snap.leader
        if not leader:
            return
        if any(_lower(row.get("leader")) != _lower(leader) for row in snap.candidates.values()):
            self.state.submit(DropCandidatesNotMatching(leader))
            self.state.drain()
        try:
            rows = self._leader_txs(leader)
        except WarmPathError as exc:
            self.last_warm_error = str(exc)
            return
        spray: list[ArbTx] = []
        for row in rows:
            tx = _as_tx(row)
            if _lower(tx.from_) != _lower(leader):
                continue
            if classify_native_out(tx) != "watching_across":
                continue
            spray.append(tx)
        self.last_warm_error = None
        for group in cluster_spray(spray, window_s=self.spray_window_s):
            for tx in group:
                try:
                    self._ingest_dest(leader, tx)
                except WarmPathError as exc:
                    # One unreachable candidate must not stall the rest of the
                    # wave, and must never downgrade its row to "not filled".
                    self.last_warm_error = str(exc)
        self.state.drain()
        self._expire_stale()
        self.state.drain()

    def _ingest_dest(self, leader: str, fund_tx: ArbTx) -> None:
        dest = fund_tx.to
        if not dest:
            return
        snap = self.state.snapshot()
        existing = snap.candidates.get(_lower(dest)) or {}
        if existing.get("lifecycle") in _DETECT_TERMINAL:
            return
        self.state.submit(
            UpsertCandidate(
                addr=dest,
                leader=leader,
                arm_eth=fund_tx.value / 10**18,
                lifecycle="armed",
                armed=True,
                funding_tx=fund_tx.tx_hash,
                bridge_tx=existing.get("bridge_tx"),
                watching_since=float(
                    existing.get("watching_since")
                    if existing.get("watching_since") is not None
                    else fund_tx.timestamp
                ),
            )
        )

    def _expire_stale(self) -> None:
        now = self.clock.wall()
        snap = self.state.snapshot()
        for key, row in snap.candidates.items():
            lifecycle = row.get("lifecycle")
            if lifecycle in _DETECT_TERMINAL or lifecycle != "watching_across":
                continue
            started = row.get("watching_since")
            if started is None:
                continue
            if now - float(started) >= self.watch_ttl_s:
                self.state.submit(ExpireCandidate(key))


class WarmPathError(RuntimeError):
    """Transport, auth or bot-challenge failure. Never means "address has no txs"."""


class WarmJsonClient:
    """One long-lived httpx client for the warm path.

    A client per call cost a fresh DNS/TCP/TLS handshake, and the per-instance
    Blockscout hosts serve a Cloudflare challenge to the default httpx
    User-Agent, which `_addr_txs` used to swallow as an empty result.
    """

    USER_AGENT = (
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 "
        "(KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36"
    )

    def __init__(self, *, api_key: str = "", timeout: float = 20.0) -> None:
        import httpx

        headers = {"accept": "application/json", "user-agent": self.USER_AGENT}
        if api_key:
            headers["authorization"] = f"Bearer {api_key}"
        self._client = httpx.Client(timeout=timeout, headers=headers, http2=False)
        self.credits_remaining: int | None = None

    def __call__(self, url: str) -> Any:
        try:
            response = self._client.get(url)
            response.raise_for_status()
            payload = response.json()
        except Exception as exc:
            raise WarmPathError(f"warm fetch failed: {type(exc).__name__}") from exc
        left = response.headers.get("x-credits-remaining")
        if left is not None:
            try:
                self.credits_remaining = int(left)
            except ValueError:
                pass
        return payload

    def close(self) -> None:
        self._client.close()


class BlockscoutClient:
    """Warm-path Blockscout v2 JSON. Inject `get_json` in tests; no live network there."""

    def __init__(
        self,
        *,
        arb_base: str,
        rh_base: str,
        get_json: Callable[[str], Any] | None = None,
        rh_balance: Callable[[str], int] | None = None,
    ) -> None:
        self.arb_base = arb_base.rstrip("/")
        self.rh_base = rh_base.rstrip("/")
        self._get_json = get_json or WarmJsonClient()
        self._rh_balance = rh_balance

    def fetch_leader_txs(self, leader: str, since: int) -> list[ArbTx]:
        return self._addr_txs(self.arb_base, leader, since, filt="from")

    def fetch_addr_txs(self, addr: str, since: int) -> list[ArbTx]:
        return self._addr_txs(self.arb_base, addr, since, filt="from")

    def across_filled(self, addr: str) -> bool | int:
        """RH native balance is the gate; the explorer only supplies a timestamp.

        Balance is one cheap real-time RPC call against our own node, so it both
        skips the ~7s explorer query for unfunded candidates and beats indexer
        lag. A fresh spray EOA holding >= the floor has been filled.
        """
        if self._rh_balance is None:
            return self._confirm_incoming(addr)
        try:
            balance = self._rh_balance(addr)
        except Exception as exc:
            raise WarmPathError(f"rh balance failed: {type(exc).__name__}") from exc
        if balance < ACROSS_MIN_FILL_WEI:
            return False
        try:
            confirmed = self._confirm_incoming(addr)
        except WarmPathError:
            return True
        return confirmed if confirmed else True

    def _confirm_incoming(self, addr: str) -> bool | int:
        txs = self._addr_txs(self.rh_base, addr, 0, filt="to")
        incoming = [
            tx
            for tx in txs
            if tx.to and _lower(tx.to) == _lower(addr) and tx.value > 0
        ]
        if not incoming:
            return False
        latest = max(tx.timestamp for tx in incoming)
        return latest if latest else True

    def _addr_txs(
        self, base: str, addr: str, since: int, *, filt: str | None = None
    ) -> list[ArbTx]:
        collected: list[ArbTx] = []
        next_params: dict[str, Any] | None = None
        for _ in range(ADDR_TX_PAGE_CAP):
            query: dict[str, Any] = {}
            if filt:
                query["filter"] = filt
            if next_params:
                query.update(next_params)
            url = f"{base}/addresses/{addr}/transactions"
            if query:
                url = f"{url}?{urlencode(query)}"
            payload = self._get_json(url)
            if not isinstance(payload, dict):
                break
            items = payload.get("items") or []
            if not isinstance(items, list):
                break
            txs = parse_blockscout_items(items)
            if since:
                collected.extend(tx for tx in txs if tx.timestamp >= since)
                if txs and min(tx.timestamp for tx in txs) < since:
                    break
            else:
                collected.extend(txs)
            nxt = payload.get("next_page_params")
            if not isinstance(nxt, dict) or not nxt:
                break
            next_params = {str(key): value for key, value in nxt.items() if value is not None}
            if not next_params:
                break
        return collected
