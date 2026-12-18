"""Single-writer JSON state: knobs, tape, claim, nonce."""

from __future__ import annotations

import copy
import json
import os
import tempfile
from collections import deque
from dataclasses import dataclass, field, fields, is_dataclass
from pathlib import Path
from threading import Lock
from typing import Any

DEFAULT_STATE_PATH = Path("/var/lib/sleeper/state.json")
TAPE_CAP = 200
CANDIDATES_PAGE_SIZE_DEFAULT = 25
CANDIDATES_PAGE_SIZE_MIN = 1
CANDIDATES_PAGE_SIZE_MAX = 200
BACKFILL_HOURS_DEFAULT = 6
BACKFILL_HOURS_MIN = 1
BACKFILL_HOURS_MAX = 24
SKIPPED_PAUSED = "skipped:paused"
SKIPPED_LATE = "skipped:late"
SKIPPED_NO_FUNDS = "skipped:no_funds"
SKIPPED_POSITION_OPEN = "skipped:position_open"


def clamp_candidates_page_size(value: Any) -> int:
    try:
        parsed = int(value)
    except (TypeError, ValueError):
        return CANDIDATES_PAGE_SIZE_DEFAULT
    return max(CANDIDATES_PAGE_SIZE_MIN, min(CANDIDATES_PAGE_SIZE_MAX, parsed))


def clamp_backfill_hours(value: Any) -> int:
    try:
        parsed = int(value)
    except (TypeError, ValueError):
        return BACKFILL_HOURS_DEFAULT
    return max(BACKFILL_HOURS_MIN, min(BACKFILL_HOURS_MAX, parsed))


SKIPPED_SNIPE_TAX = "skipped:snipe_tax"
SKIPPED_HAIRCUT = "skipped:haircut"
SKIPPED_GRADUATION = "skipped:graduation"


class NonceStuck(Exception):
    """Next reserve is blocked until recover_at / replace_stuck."""


@dataclass(frozen=True)
class ClaimResult:
    send_permitted: bool
    reason: str | None = None
    raw_tx: bytes | None = None
    already_attempted: bool = False


@dataclass(frozen=True)
class SetLeader:
    address: str | None


@dataclass(frozen=True)
class SetMaster:
    requested: str


@dataclass
class ExitRule:
    mode: str = "hold_secs"
    hold_secs: int = 4
    hold_deadline_unix: float | None = None
    entry_tx_hash: str | None = None
    exit_tx_hash: str | None = None
    presigned_tx_hash: str | None = None
    presigned_nonce: int | None = None
    presigned_v4: bool = False


@dataclass
class Knobs:
    buy_size_eth: float = 0.02
    slippage_pct: int = 20
    max_snipe_tax_bps: int = 700
    max_total_haircut_bps: int = 900
    boundary_guard_ms: int = 25
    entry_deadline_ms: int = 250
    backfill_hours: int = BACKFILL_HOURS_DEFAULT
    candidates_page_size: int = CANDIDATES_PAGE_SIZE_DEFAULT
    exit: ExitRule = field(default_factory=ExitRule)


@dataclass(frozen=True)
class SetKnobs:
    knobs: Knobs


@dataclass(frozen=True)
class UpsertCandidate:
    addr: str
    leader: str
    arm_eth: float | None = None
    across_ts: float | None = None
    lifecycle: str = "watching_across"
    armed: bool = False
    funding_tx: str | None = None
    bridge_tx: str | None = None
    watching_since: float | None = None


@dataclass(frozen=True)
class DisarmCandidate:
    addr: str


@dataclass(frozen=True)
class ExpireCandidate:
    addr: str


@dataclass(frozen=True)
class ReviveCandidate:
    addr: str


@dataclass(frozen=True)
class ClearCandidates:
    pass


@dataclass(frozen=True)
class DropCandidatesNotMatching:
    leader: str


@dataclass
class TapeEntry:
    leader_tx_hash: str | None = None
    reason: str | None = None


@dataclass
class EntryPlan:
    """Everything the exit needs, captured at broadcast so a restart loses nothing."""

    entry_tx_hash: str | None = None
    launch_ts: int | None = None
    hold_deadline_unix: float | None = None
    token: str | None = None
    curve: str | None = None
    pair_token: str | None = None
    pool_fee: int = 0
    tick_spacing: int = 200
    recipient: str | None = None


@dataclass
class PendingEntry:
    leader_tx_hash: str
    raw_tx: bytes | None = None
    nonce: int | None = None
    plan: EntryPlan | None = None


@dataclass
class OpenPosition:
    leader_tx_hash: str
    token: str
    curve: str
    exit: ExitRule
    recipient: str | None = None
    pair_token: str | None = None
    token_amount: int = 0
    pool_fee: int = 0
    tick_spacing: int = 200


@dataclass
class StuckNonce:
    nonce: int
    tx_hash: str | None = None
    exit_reconciliation: bool = False


@dataclass
class NonceState:
    next: int = 0
    stuck: StuckNonce | None = None


@dataclass
class SleeperState:
    leader: str | None = None
    requested_master: str = "paused"
    effective_master: str = "paused"
    knobs: Knobs = field(default_factory=Knobs)
    candidates: dict[str, Any] = field(default_factory=dict)
    attempted: list[str] = field(default_factory=list)
    pending_entry: PendingEntry | None = None
    open_position: OpenPosition | None = None
    tape: list[TapeEntry] = field(default_factory=list)
    nonce: NonceState = field(default_factory=NonceState)
    pending_raw_tx: bytes | None = None
    raw_by_hash: dict[str, bytes] = field(default_factory=dict)
    feed_watermark: int | None = None


def _hex_bytes(data: bytes | None) -> str | None:
    if data is None:
        return None
    return "0x" + data.hex()


def _parse_bytes(value: Any) -> bytes | None:
    if value is None:
        return None
    if isinstance(value, bytes):
        return value
    text = str(value)
    if text.startswith("0x"):
        text = text[2:]
    return bytes.fromhex(text) if text else b""


def _to_jsonable(value: Any) -> Any:
    if isinstance(value, bytes):
        return _hex_bytes(value)
    if is_dataclass(value) and not isinstance(value, type):
        return {item.name: _to_jsonable(getattr(value, item.name)) for item in fields(value)}
    if isinstance(value, dict):
        return {key: _to_jsonable(item) for key, item in value.items()}
    if isinstance(value, list):
        return [_to_jsonable(item) for item in value]
    return value


def _atomic_write(path: Path, payload: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=".state.", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(payload)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp_name, path)
        dir_fd = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(dir_fd)
        finally:
            os.close(dir_fd)
    except Exception:
        try:
            os.unlink(tmp_name)
        except FileNotFoundError:
            pass
        raise


class StateOwner:
    """Serializes mutations. Callers submit commands; fire does not write JSON."""

    def __init__(self, path: Path | str = DEFAULT_STATE_PATH) -> None:
        self.path = Path(path)
        self._lock = Lock()
        self._queue: deque[object] = deque()
        self._state = self._load()
        self._state.effective_master = "paused"

    def snapshot(self) -> SleeperState:
        with self._lock:
            return copy.deepcopy(self._state)

    def submit(self, command: object) -> None:
        with self._lock:
            self._queue.append(command)

    def drain(self) -> None:
        with self._lock:
            while self._queue:
                self._apply(self._queue.popleft())
            self._persist()

    def claim_attempt(
        self,
        leader_tx_hash: str,
        raw_tx: bytes | None = None,
        nonce: int | None = None,
        *,
        plan: EntryPlan | None = None,
    ) -> ClaimResult:
        with self._lock:
            if leader_tx_hash in self._state.attempted:
                stored = self._raw_for(leader_tx_hash)
                return ClaimResult(
                    send_permitted=False,
                    already_attempted=True,
                    raw_tx=stored,
                )
            if self._state.pending_entry is not None or self._state.open_position is not None:
                self._append_tape(leader_tx_hash, SKIPPED_POSITION_OPEN)
                self._persist()
                return ClaimResult(send_permitted=False, reason=SKIPPED_POSITION_OPEN)
            self._state.attempted.append(leader_tx_hash)
            if raw_tx is not None:
                self._state.raw_by_hash[leader_tx_hash] = raw_tx
                if plan is not None and plan.entry_tx_hash:
                    # Keyed by our own hash too, so `ExitEngine.rebroadcast` can
                    # find the entry without knowing the leader's hash.
                    self._state.raw_by_hash[plan.entry_tx_hash] = raw_tx
            self._state.pending_raw_tx = raw_tx
            self._state.pending_entry = PendingEntry(
                leader_tx_hash=leader_tx_hash,
                raw_tx=raw_tx,
                nonce=nonce,
                plan=copy.deepcopy(plan),
            )
            self._persist()
            return ClaimResult(send_permitted=True, raw_tx=raw_tx)

    def record_skip(self, leader_tx_hash: str, reason: str) -> None:
        with self._lock:
            self._append_tape(leader_tx_hash, reason)
            self._persist()

    def record_attempted(self, leader_tx_hash: str) -> None:
        """Mark a launch seen (catchup/never_send) without opening pending_entry."""
        with self._lock:
            if leader_tx_hash not in self._state.attempted:
                self._state.attempted.append(leader_tx_hash)
                self._persist()

    def set_watermark(self, sequence: int | None) -> None:
        with self._lock:
            self._state.feed_watermark = sequence
            self._persist()

    def confirm_fill(
        self,
        leader_tx_hash: str,
        token: str,
        curve: str,
        hold_deadline_unix: float,
        entry_tx_hash: str,
        exit_tx_hash: str | None = None,
        recipient: str | None = None,
        pair_token: str | None = None,
        token_amount: int = 0,
        pool_fee: int = 0,
        tick_spacing: int = 200,
        *,
        mode: str | None = None,
    ) -> None:
        with self._lock:
            self._state.open_position = OpenPosition(
                leader_tx_hash=leader_tx_hash,
                token=token,
                curve=curve,
                exit=ExitRule(
                    mode=mode or self._state.knobs.exit.mode,
                    hold_secs=self._state.knobs.exit.hold_secs,
                    hold_deadline_unix=hold_deadline_unix,
                    entry_tx_hash=entry_tx_hash,
                    exit_tx_hash=exit_tx_hash,
                ),
                recipient=recipient,
                pair_token=pair_token,
                token_amount=int(token_amount),
                pool_fee=int(pool_fee),
                tick_spacing=int(tick_spacing),
            )
            self._state.pending_entry = None
            self._persist()

    def clear_pending_entry(self, reason: str) -> None:
        """Drop a pending entry that will never fill; tape it.

        A mined revert still consumes the nonce, so `entry_reverted` must not
        give the slot back. Only `shadow_no_send` (nothing was broadcast) rolls
        `nonce.next` back, and only when it still points at `pending.nonce + 1`.
        """
        with self._lock:
            pending = self._state.pending_entry
            if pending is None:
                return
            self._append_tape(pending.leader_tx_hash, reason)
            nonce = pending.nonce
            if (
                reason == "shadow_no_send"
                and nonce is not None
                and self._state.nonce.stuck is None
                and self._state.nonce.next == int(nonce) + 1
            ):
                self._state.nonce.next = int(nonce)
            self._state.pending_entry = None
            self._state.pending_raw_tx = None
            self._persist()

    def close_position(self, exit_tx_hash: str | None, reason: str = "exit_confirmed") -> None:
        """Clear open_position after the exit sell confirms."""
        with self._lock:
            pos = self._state.open_position
            if pos is None:
                return
            self._append_tape(pos.leader_tx_hash, reason)
            self._state.open_position = None
            self._persist()

    def set_hold_deadline(self, deadline: float) -> None:
        """Re-anchor the hold on whichever of open_position / pending_entry is live."""
        with self._lock:
            pos = self._state.open_position
            if pos is not None:
                pos.exit.hold_deadline_unix = float(deadline)
                self._persist()
                return
            pending = self._state.pending_entry
            if pending is not None and pending.plan is not None:
                pending.plan.hold_deadline_unix = float(deadline)
                self._persist()

    def set_exit_tx_hash(self, tx_hash: str | None) -> None:
        """Record (or clear) the broadcast exit sell the reconciler watches."""
        with self._lock:
            pos = self._state.open_position
            if pos is None:
                return
            pos.exit.exit_tx_hash = tx_hash
            self._persist()

    def set_presigned(
        self,
        tx_hash: str | None,
        nonce: int | None,
        v4: bool = False,
    ) -> None:
        """Persist the pre-signed sell so a restart does not abandon its nonce."""
        with self._lock:
            pos = self._state.open_position
            if pos is None:
                return
            pos.exit.presigned_tx_hash = tx_hash
            pos.exit.presigned_nonce = nonce
            pos.exit.presigned_v4 = bool(v4)
            self._persist()

    def set_exit_mode(self, mode: str) -> None:
        """Override the snapshotted exit mode (boot-stale → manual)."""
        with self._lock:
            pos = self._state.open_position
            if pos is None:
                return
            pos.exit.mode = mode
            self._persist()

    def store_raw(self, tx_hash: str, raw: bytes) -> None:
        with self._lock:
            self._state.raw_by_hash[tx_hash] = raw
            self._persist()

    def seed_nonce(self, n: int) -> None:
        with self._lock:
            self._state.nonce.next = n
            self._persist()

    def reserve(self) -> int:
        with self._lock:
            stuck = self._state.nonce.stuck
            if stuck is not None:
                raise NonceStuck(
                    f"nonce_stuck at {stuck.nonce}; reconcile before another strategy send"
                )
            n = self._state.nonce.next
            self._state.nonce.next = n + 1
            self._persist()
            return n

    def rollback(self) -> None:
        with self._lock:
            if self._state.nonce.next:
                self._state.nonce.next -= 1
            self._persist()

    def mark_stuck(
        self,
        nonce: int,
        tx_hash: str | None = None,
        exit_reconciliation: bool = False,
    ) -> None:
        with self._lock:
            self._state.nonce.stuck = StuckNonce(
                nonce=nonce,
                tx_hash=tx_hash,
                exit_reconciliation=exit_reconciliation,
            )
            self._persist()

    def recover_at(self, chain_pending: int) -> None:
        with self._lock:
            self._state.nonce.next = max(self._state.nonce.next, chain_pending)
            self._state.nonce.stuck = None
            self._persist()

    def replace_stuck(self) -> None:
        with self._lock:
            stuck = self._state.nonce.stuck
            if stuck is not None:
                self._state.nonce.next = stuck.nonce
                self._state.nonce.stuck = None
            self._persist()

    def peek_next(self) -> int:
        with self._lock:
            return self._state.nonce.next

    def stuck(self) -> StuckNonce | None:
        with self._lock:
            return copy.deepcopy(self._state.nonce.stuck)

    def _raw_for(self, leader_tx_hash: str) -> bytes | None:
        stored = self._state.raw_by_hash.get(leader_tx_hash)
        if stored is not None:
            return stored
        pending = self._state.pending_entry
        if pending is not None and pending.leader_tx_hash == leader_tx_hash:
            return pending.raw_tx
        return None

    def _append_tape(self, leader_tx_hash: str, reason: str) -> None:
        self._state.tape.append(TapeEntry(leader_tx_hash=leader_tx_hash, reason=reason))
        extra = len(self._state.tape) - TAPE_CAP
        if extra > 0:
            self._state.tape = self._state.tape[extra:]

    def _apply(self, command: object) -> None:
        if isinstance(command, SetLeader):
            self._state.leader = command.address
            return
        if isinstance(command, SetMaster):
            if command.requested not in ("armed", "paused"):
                raise ValueError(f"master must be armed or paused, got {command.requested!r}")
            self._state.requested_master = command.requested
            self._state.effective_master = command.requested
            return
        if isinstance(command, SetKnobs):
            self._state.knobs = copy.deepcopy(command.knobs)
            return
        if isinstance(command, UpsertCandidate):
            self._upsert_candidate(command)
            return
        if isinstance(command, DisarmCandidate):
            self._set_candidate_lifecycle(command.addr, "disarmed")
            return
        if isinstance(command, ExpireCandidate):
            self._set_candidate_lifecycle(command.addr, "expired")
            return
        if isinstance(command, ReviveCandidate):
            self._revive_candidate(command.addr)
            return
        if isinstance(command, ClearCandidates):
            self._state.candidates = {}
            return
        if isinstance(command, DropCandidatesNotMatching):
            want = (command.leader or "").lower()
            self._state.candidates = {
                key: row
                for key, row in self._state.candidates.items()
                if (row.get("leader") or "").lower() == want
            }
            return
        raise TypeError(f"unknown state command: {type(command)!r}")

    def _candidate_key(self, addr: str) -> str:
        return addr.lower()

    def _upsert_candidate(self, command: UpsertCandidate) -> None:
        key = self._candidate_key(command.addr)
        existing = self._state.candidates.get(key) or {}
        locked = existing.get("lifecycle")
        if locked in ("disarmed", "expired"):
            return
        self._state.candidates[key] = {
            "addr": command.addr,
            "leader": command.leader,
            "arm_eth": command.arm_eth if command.arm_eth is not None else existing.get("arm_eth"),
            "across_ts": (
                command.across_ts if command.across_ts is not None else existing.get("across_ts")
            ),
            "lifecycle": command.lifecycle,
            "armed": command.armed,
            "funding_tx": command.funding_tx or existing.get("funding_tx"),
            "bridge_tx": command.bridge_tx or existing.get("bridge_tx"),
            "watching_since": (
                command.watching_since
                if command.watching_since is not None
                else existing.get("watching_since")
            ),
        }

    def _set_candidate_lifecycle(self, addr: str, lifecycle: str) -> None:
        key = self._candidate_key(addr)
        existing = self._state.candidates.get(key)
        if not existing:
            return
        row = dict(existing)
        row["lifecycle"] = lifecycle
        row["armed"] = False
        self._state.candidates[key] = row

    def _revive_candidate(self, addr: str) -> None:
        key = self._candidate_key(addr)
        existing = self._state.candidates.get(key)
        if not existing:
            return
        if existing.get("lifecycle") != "disarmed":
            return
        row = dict(existing)
        row["lifecycle"] = "watching_across"
        row["armed"] = False
        self._state.candidates[key] = row

    def _persist(self) -> None:
        payload = json.dumps(_to_jsonable(self._state), separators=(",", ":"))
        _atomic_write(self.path, payload)

    def _load(self) -> SleeperState:
        if not self.path.exists():
            return SleeperState()
        raw = json.loads(self.path.read_text(encoding="utf-8"))
        return _state_from_dict(raw)


def _exit_rule_from_dict(exit_raw: dict[str, Any]) -> ExitRule:
    nonce_raw = exit_raw.get("presigned_nonce")
    return ExitRule(
        mode=exit_raw.get("mode", "hold_secs"),
        hold_secs=exit_raw.get("hold_secs", 4),
        hold_deadline_unix=exit_raw.get("hold_deadline_unix"),
        entry_tx_hash=exit_raw.get("entry_tx_hash"),
        exit_tx_hash=exit_raw.get("exit_tx_hash"),
        presigned_tx_hash=exit_raw.get("presigned_tx_hash"),
        presigned_nonce=int(nonce_raw) if nonce_raw is not None else None,
        presigned_v4=bool(exit_raw.get("presigned_v4")),
    )


def _state_from_dict(raw: dict[str, Any]) -> SleeperState:
    knobs_raw = raw.get("knobs") or {}
    exit_raw = knobs_raw.get("exit") or {}
    knobs = Knobs(
        buy_size_eth=knobs_raw.get("buy_size_eth", 0.02),
        slippage_pct=knobs_raw.get("slippage_pct", 20),
        max_snipe_tax_bps=knobs_raw.get("max_snipe_tax_bps", 700),
        max_total_haircut_bps=knobs_raw.get("max_total_haircut_bps", 900),
        boundary_guard_ms=knobs_raw.get("boundary_guard_ms", 25),
        entry_deadline_ms=knobs_raw.get("entry_deadline_ms", 250),
        backfill_hours=clamp_backfill_hours(
            knobs_raw.get("backfill_hours", BACKFILL_HOURS_DEFAULT)
        ),
        candidates_page_size=clamp_candidates_page_size(
            knobs_raw.get("candidates_page_size", CANDIDATES_PAGE_SIZE_DEFAULT)
        ),
        exit=_exit_rule_from_dict(exit_raw),
    )
    pending_raw = raw.get("pending_entry")
    pending_entry = None
    if pending_raw:
        plan_raw = pending_raw.get("plan") or {}
        plan = None
        if plan_raw:
            plan = EntryPlan(
                entry_tx_hash=plan_raw.get("entry_tx_hash"),
                launch_ts=plan_raw.get("launch_ts"),
                hold_deadline_unix=plan_raw.get("hold_deadline_unix"),
                token=plan_raw.get("token"),
                curve=plan_raw.get("curve"),
                pair_token=plan_raw.get("pair_token"),
                pool_fee=int(plan_raw.get("pool_fee") or 0),
                tick_spacing=int(plan_raw.get("tick_spacing") or 200),
                recipient=plan_raw.get("recipient"),
            )
        pending_entry = PendingEntry(
            leader_tx_hash=pending_raw["leader_tx_hash"],
            raw_tx=_parse_bytes(pending_raw.get("raw_tx")),
            nonce=pending_raw.get("nonce"),
            plan=plan,
        )
    open_raw = raw.get("open_position")
    open_position = None
    if open_raw:
        open_exit = open_raw.get("exit") or {}
        open_position = OpenPosition(
            leader_tx_hash=open_raw["leader_tx_hash"],
            token=open_raw["token"],
            curve=open_raw["curve"],
            exit=_exit_rule_from_dict(open_exit),
            recipient=open_raw.get("recipient"),
            pair_token=open_raw.get("pair_token"),
            token_amount=int(open_raw.get("token_amount") or 0),
            pool_fee=int(open_raw.get("pool_fee") or 0),
            tick_spacing=int(open_raw.get("tick_spacing") or 200),
        )
    nonce_raw = raw.get("nonce") or {}
    stuck_raw = nonce_raw.get("stuck")
    stuck = None
    if stuck_raw:
        stuck = StuckNonce(
            nonce=stuck_raw["nonce"],
            tx_hash=stuck_raw.get("tx_hash"),
            exit_reconciliation=bool(stuck_raw.get("exit_reconciliation")),
        )
    tape = [
        TapeEntry(leader_tx_hash=row.get("leader_tx_hash"), reason=row.get("reason"))
        for row in raw.get("tape") or []
    ]
    raw_by_hash: dict[str, bytes] = {}
    for key, value in (raw.get("raw_by_hash") or {}).items():
        parsed = _parse_bytes(value)
        if parsed is not None:
            raw_by_hash[key] = parsed
    pending_raw_tx = _parse_bytes(raw.get("pending_raw_tx"))
    if pending_entry is not None and pending_entry.leader_tx_hash not in raw_by_hash:
        migrated = pending_entry.raw_tx or pending_raw_tx
        if migrated is not None:
            raw_by_hash[pending_entry.leader_tx_hash] = migrated
    return SleeperState(
        leader=raw.get("leader"),
        requested_master=raw.get("requested_master", "paused"),
        effective_master="paused",
        knobs=knobs,
        candidates=dict(raw.get("candidates") or {}),
        attempted=list(raw.get("attempted") or []),
        pending_entry=pending_entry,
        open_position=open_position,
        tape=tape,
        nonce=NonceState(next=int(nonce_raw.get("next") or 0), stuck=stuck),
        pending_raw_tx=pending_raw_tx,
        raw_by_hash=raw_by_hash,
        feed_watermark=(
            int(raw["feed_watermark"]) if raw.get("feed_watermark") is not None else None
        ),
    )
