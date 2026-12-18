"""FastAPI dashboard. Mutations need token + local Host/Origin. No live send."""

from __future__ import annotations

import hmac
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

from fastapi import FastAPI, HTTPException, Request
from fastapi.responses import HTMLResponse
from pydantic_settings import BaseSettings, SettingsConfigDict
from starlette.middleware.trustedhost import TrustedHostMiddleware

from state import (
    DisarmCandidate,
    ExitRule,
    Knobs,
    SetKnobs,
    SetLeader,
    SetMaster,
    StateOwner,
    clamp_backfill_hours,
    clamp_candidates_page_size,
)

STATIC_DIR = Path(__file__).resolve().parent / "static"
INDEX_HTML = STATIC_DIR / "index.html"
LOCAL_HOSTS = frozenset({"127.0.0.1", "localhost"})
EXIT_MODES = frozenset({"hold_secs", "copy_deployer_sell", "manual"})
DEFAULT_FEED_HEALTH = {
    "relay": "unknown",
    "last_sequence_age_s": None,
    "fallback": "idle",
    "sequence": None,
    "watermark": None,
    "last_l2_ts": None,
    "feed_lag_ms": None,
}


class Settings(BaseSettings):
    model_config = SettingsConfigDict(
        env_prefix="SLEEPER_",
        env_file=None,
        extra="ignore",
    )

    env: str = "dev"
    bind_host: str = "127.0.0.1"
    bind_port: int = 8788
    control_token: str = ""
    state_path: Path = Path("/var/lib/sleeper/state.json")
    feed_ws: str = "ws://127.0.0.1:9642/feed"
    # Unified Pro API host. The per-instance hosts are deprecated since
    # 2026-07-01, and robinhoodchain.blockscout.com serves a Cloudflare
    # challenge to non-browser clients; api.blockscout.com does not.
    arb_blockscout: str = "https://api.blockscout.com/42161/api/v2"
    rh_blockscout: str = "https://api.blockscout.com/4663/api/v2"
    blockscout_key: str = ""
    live: bool = False
    private_key: str = ""
    exec_rpc: str = ""
    sequencer_rpc: str = "https://sequencer.mainnet.chain.robinhood.com"
    swapper_v4: str = ""


@dataclass(frozen=True)
class DumpCommand:
    op: str = "dump"


def _resolve(value: Any) -> Any:
    return value() if callable(value) else value


def _host_name(host: str) -> str:
    text = (host or "").strip()
    if text.startswith("["):
        end = text.find("]")
        if end != -1:
            return text[1:end].lower()
    return text.split(":", 1)[0].lower()


def _origin_host(origin: str) -> str | None:
    parsed = urlparse(origin)
    if parsed.scheme not in ("http", "https"):
        return None
    return (parsed.hostname or "").lower() or None


def _knobs_json(knobs: Knobs) -> dict[str, Any]:
    return {
        "buy_size_eth": knobs.buy_size_eth,
        "slippage_pct": knobs.slippage_pct,
        "max_snipe_tax_bps": knobs.max_snipe_tax_bps,
        "max_total_haircut_bps": knobs.max_total_haircut_bps,
        "boundary_guard_ms": knobs.boundary_guard_ms,
        "entry_deadline_ms": knobs.entry_deadline_ms,
        "backfill_hours": knobs.backfill_hours,
        "candidates_page_size": knobs.candidates_page_size,
        "exit": {
            "mode": knobs.exit.mode,
            "hold_secs": knobs.exit.hold_secs,
        },
    }


def _exit_json(rule: ExitRule) -> dict[str, Any]:
    return {
        "mode": rule.mode,
        "hold_secs": rule.hold_secs,
        "hold_deadline_unix": rule.hold_deadline_unix,
        "entry_tx_hash": rule.entry_tx_hash,
        "exit_tx_hash": rule.exit_tx_hash,
    }


def _position_json(pos: Any, now: float | None = None) -> dict[str, Any] | None:
    if pos is None:
        return None
    deadline = pos.exit.hold_deadline_unix
    stale = bool(
        pos.exit.mode == "manual"
        and deadline is not None
        and now is not None
        and now >= deadline
    )
    return {
        "leader_tx_hash": pos.leader_tx_hash,
        "token": pos.token,
        "curve": pos.curve,
        "exit": _exit_json(pos.exit),
        "stale": stale,
    }


def _pending_json(pending: Any) -> dict[str, Any] | None:
    if pending is None:
        return None
    plan = pending.plan
    return {
        "leader_tx_hash": pending.leader_tx_hash,
        "entry_tx_hash": plan.entry_tx_hash if plan is not None else None,
        "hold_deadline_unix": plan.hold_deadline_unix if plan is not None else None,
        "unresolvable": plan is None or not plan.curve,
    }


def _knobs_from_payload(payload: dict[str, Any], current: Knobs) -> Knobs:
    exit_raw = payload.get("exit") or {}
    mode = str(exit_raw.get("mode", current.exit.mode))
    if mode not in EXIT_MODES:
        raise HTTPException(status_code=400, detail="invalid exit mode")
    return Knobs(
        buy_size_eth=float(payload.get("buy_size_eth", current.buy_size_eth)),
        slippage_pct=int(payload.get("slippage_pct", current.slippage_pct)),
        max_snipe_tax_bps=int(payload.get("max_snipe_tax_bps", current.max_snipe_tax_bps)),
        max_total_haircut_bps=int(
            payload.get("max_total_haircut_bps", current.max_total_haircut_bps)
        ),
        boundary_guard_ms=int(payload.get("boundary_guard_ms", current.boundary_guard_ms)),
        entry_deadline_ms=int(payload.get("entry_deadline_ms", current.entry_deadline_ms)),
        backfill_hours=clamp_backfill_hours(
            payload.get("backfill_hours", current.backfill_hours)
        ),
        candidates_page_size=clamp_candidates_page_size(
            payload.get("candidates_page_size", current.candidates_page_size)
        ),
        exit=ExitRule(
            mode=mode,
            hold_secs=int(exit_raw.get("hold_secs", current.exit.hold_secs)),
        ),
    )


def create_app(
    *,
    state: StateOwner,
    settings: Settings,
    detector: Any | None = None,
    dump_log: list | None = None,
    feed_health: dict[str, Any] | Callable[[], dict[str, Any]] | None = None,
    clock_offset_ms: float | Callable[[], float] = 0.0,
    detect_source: str | Callable[[], str | None] | None = None,
    exiter: Any | None = None,
    get_live: bool | Callable[[], bool] | None = None,
    set_live: Callable[[bool], None] | None = None,
    wallet: dict[str, Any] | Callable[[], dict[str, Any]] | None = None,
) -> FastAPI:
    sink: list = dump_log if dump_log is not None else []
    live_flag = [bool(settings.live)]
    prod = settings.env.lower() in ("prod", "production")
    app = FastAPI(
        title="sleeper",
        docs_url=None if prod else "/docs",
        redoc_url=None if prod else "/redoc",
        openapi_url=None if prod else "/openapi.json",
    )
    app.add_middleware(TrustedHostMiddleware, allowed_hosts=["127.0.0.1", "localhost"])

    def guard_mutation(request: Request) -> None:
        origin = request.headers.get("origin")
        if origin:
            host = _origin_host(origin)
            if host not in LOCAL_HOSTS:
                raise HTTPException(status_code=403, detail="forbidden origin")
        hostname = _host_name(request.headers.get("host") or "")
        if hostname not in LOCAL_HOSTS:
            raise HTTPException(status_code=403, detail="forbidden host")
        token = request.headers.get("x-sleeper-token") or ""
        expected = settings.control_token or ""
        if not expected or not hmac.compare_digest(token, expected):
            raise HTTPException(status_code=401, detail="unauthorized")

    @app.get("/", response_class=HTMLResponse)
    def index() -> str:
        return INDEX_HTML.read_text(encoding="utf-8")

    @app.get("/api/status")
    def status() -> dict[str, Any]:
        snap = state.snapshot()
        health = _resolve(feed_health)
        if not health:
            health = dict(DEFAULT_FEED_HEALTH)
        live = bool(_resolve(get_live)) if get_live is not None else live_flag[0]
        return {
            "leader": snap.leader,
            "requested_master": snap.requested_master,
            "effective_master": snap.effective_master,
            "live": live,
            "send_mode": "LIVE" if live else "SHADOW",
            "knobs": _knobs_json(snap.knobs),
            "feed": health,
            "clock_offset_ms": _resolve(clock_offset_ms),
            "detect_source": _resolve(detect_source),
            "wallet": _resolve(wallet) if wallet is not None else {
                "eoa": None,
                "balance_eth": None,
                "eth_usd": None,
                "balance_usd": None,
            },
        }

    @app.get("/api/candidates")
    def candidates() -> list[dict[str, Any]]:
        snap = state.snapshot()
        return list(snap.candidates.values())

    @app.get("/api/tape")
    def tape() -> list[dict[str, Any]]:
        snap = state.snapshot()
        return [
            {"leader_tx_hash": row.leader_tx_hash, "reason": row.reason}
            for row in snap.tape
        ]

    @app.get("/api/position")
    def position() -> dict[str, Any]:
        snap = state.snapshot()
        return {
            "position": _position_json(snap.open_position, now=time.time()),
            "pending": _pending_json(snap.pending_entry),
        }

    @app.post("/api/pending/clear")
    async def clear_pending(request: Request) -> dict[str, str]:
        guard_mutation(request)
        state.clear_pending_entry("operator_cleared")
        return {"ok": "pending_cleared"}

    @app.post("/api/leader")
    async def set_leader(request: Request) -> dict[str, str]:
        guard_mutation(request)
        payload = await request.json()
        address = str(payload.get("address") or "").strip()
        if not address:
            raise HTTPException(status_code=400, detail="address required")
        if detector is not None:
            detector.set_leader(address, scan=False)
        else:
            state.submit(SetLeader(address))
            state.drain()
        return {"ok": "leader"}

    @app.post("/api/knobs")
    async def set_knobs(request: Request) -> dict[str, str]:
        guard_mutation(request)
        payload = await request.json()
        if not isinstance(payload, dict):
            raise HTTPException(status_code=400, detail="invalid knobs")
        knobs = _knobs_from_payload(payload, state.snapshot().knobs)
        state.submit(SetKnobs(knobs))
        state.drain()
        return {"ok": "knobs"}

    @app.post("/api/master")
    async def set_master(request: Request) -> dict[str, str]:
        guard_mutation(request)
        payload = await request.json()
        requested = str(payload.get("requested") or "")
        if requested not in ("armed", "paused"):
            raise HTTPException(status_code=400, detail="master must be armed or paused")
        state.submit(SetMaster(requested))
        state.drain()
        return {"ok": "master"}

    @app.post("/api/send_mode")
    async def set_send_mode(request: Request) -> dict[str, str]:
        guard_mutation(request)
        payload = await request.json()
        mode = str(payload.get("mode") or payload.get("send_mode") or "").upper()
        if mode not in ("SHADOW", "LIVE"):
            raise HTTPException(status_code=400, detail="send_mode must be SHADOW or LIVE")
        value = mode == "LIVE"
        live_flag[0] = value
        if set_live is not None:
            set_live(value)
        return {"ok": "send_mode", "send_mode": mode}

    @app.post("/api/candidates/{addr}/disarm")
    async def disarm_candidate(addr: str, request: Request) -> dict[str, str]:
        guard_mutation(request)
        state.submit(DisarmCandidate(addr))
        state.drain()
        return {"ok": "disarm"}

    @app.post("/api/dump")
    async def dump(request: Request) -> dict[str, str]:
        guard_mutation(request)
        sink.append(DumpCommand())
        if exiter is not None:
            exiter.honor_dump()
        return {"ok": "dump"}

    return app
