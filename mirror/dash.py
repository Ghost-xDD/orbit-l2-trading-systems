#!/usr/bin/env python3
"""Mirror admin dashboard. Bind loopback only.

Does not load mirror.env. Does not call exec/sequencer RPC.
Funding balances prefer `balances.json` from detect (DualPath exec, ~15s).
Our copy fills come from public Robinhood receipts (Transfer logs + gas), not
Blockscout token-transfers. Blockscout is names, USD rates, and EOA↔swapper
deposits. Desk PnL is swapper USDG+WETH minus those deposits. Gas EOA is out of both
sides. Tape OurFill+OurExit is closed; dollar PnL waits on the receipt.
"""

from __future__ import annotations

import json
import os
import re
import threading
import time
import urllib.error
import urllib.request
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import parse_qsl, urlencode

ROOT = Path(os.environ.get("MIRROR_DIR", "/var/lib/mirror"))
STATE = ROOT / "state.json"
TAPE = ROOT / "tape.jsonl"
FILLS = ROOT / "fills.jsonl"
FILLS_KEEP = 500
ROSTER = ROOT / "roster.json"
BOOK = ROOT / "book.json"
PID = ROOT / "detect.pid"
CONTROL = ROOT / "control.json"
DESK = ROOT / "desk.json"
BALANCES = ROOT / "balances.json"
CACHE = ROOT / "dash-cache.json"
HOST = os.environ.get("MIRROR_DASH_HOST", "127.0.0.1")
PORT = int(os.environ.get("MIRROR_DASH_PORT", "8790"))
# Default off on the live 2-core box. Isolate kept GET off TAIL.poll(); the
# PnL worker still chewed CPU (uncapped events + Blockscout/receipts).
DASH_PNL = os.environ.get("MIRROR_DASH_PNL", "0").strip().lower() in ("1", "true", "yes", "on")
BS_BASE = "https://api.blockscout.com/4663/api/v2"
# Public Robinhood HTTP only. Not DualPath, not exec.
PUBLIC_RPC = os.environ.get("MIRROR_PUBLIC_RPC") or "https://rpc.mainnet.chain.robinhood.com"
TRANSFER_TOPIC = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"
BS_KEEP = frozenset({"BLOCKSCOUT_API_KEY", "SLEEPER_BLOCKSCOUT_KEY"})
BS_BAL_TTL = 30.0
SIDECAR_FRESH = 45.0
BS_TX_MISS_TTL = 60.0
RPC_TX_MISS_TTL = 8.0
BS_TOKEN_MISS_TTL = 600.0
BS_KEY_TTL = 60.0
BS_RATE_TTL = 900.0
BS_FUND_TTL = 300.0
BS_FUND_PAGES = 12
BS_ENV_FILES = (
    Path("/var/lib/mirror/dash.env"),
    Path("/var/lib/sleeper/sleeper.env"),
    Path("/opt/radar/.env"),
)
EOA = os.environ.get("MIRROR_DASH_EOA", "0x1111111111111111111111111111111111111111")
SWAPPER = os.environ.get("MIRROR_DASH_SWAPPER", "0x2222222222222222222222222222222222222222")
USDG = "0x5fc5360d0400a0fd4f2af552add042d716f1d168"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
NATIVE = "0x0000000000000000000000000000000000000000"
GMGN = "https://gmgn.ai/robinhood/token/"
RECENT_KEEP = 240
TAPE_KEEP = 400
TAPE_POLL_CHUNK = 256 * 1024
TAPE_INGEST_IDLE = 0.25
ADDR_RE = re.compile(r"^0x[0-9a-fA-F]{40}$")
INTERESTING = (
    "WouldFire",
    "OurFill",
    "OurExit",
    "ExitReject",
    "EntryRevert",
    "AddRevert",
    "ExitRevert",
    "NeverFilled",
    "Skip(NoSizeForAsset)",
    "Skip(NoWallet)",
    "Skip(Paused)",
    "Skip(GasBudget)",
    "GhostDrop",
    "CatchUp",
    "CatchDown",
    "InvRaise",
    "QueueDrop",
    "Skip(Stale)",
    "NewestFrameOnly",
    "Coalesced",
)

_CACHE_LOCK = threading.Lock()
_TAIL_LOCK = threading.Lock()
_FUND_LOCK = threading.Lock()
_MEM: dict[str, Any] = {
    "tokens": {},
    "txs": {},
    "rpc_at": 0.0,
    "rpc": {},
    "try_tokens": {},
    "try_txs": {},
    "bs_backoff_until": 0.0,
    "bs_key": "",
    "bs_key_at": 0.0,
    "rates": {},
    "rates_at": 0.0,
    "try_fee": {},
    "funding": {},
    "funding_at": 0.0,
    "contracts": {},
    "blocks": {},
}


def _norm(addr: str | None) -> str:
    if not addr:
        return ""
    a = addr.strip().lower()
    if a.startswith("0x"):
        return a
    return ""


def valid_addr(addr: str) -> bool:
    return bool(ADDR_RE.match(addr or ""))


def parse_u256(raw: Any) -> int:
    if raw is None:
        return 0
    if isinstance(raw, int):
        return raw
    s = str(raw).strip()
    if not s:
        return 0
    try:
        return int(s, 16) if s.startswith("0x") else int(s)
    except ValueError:
        return 0


def fmt_units(amount: int, decimals: int, sig: int = 6) -> str:
    if amount == 0:
        return "0"
    neg = amount < 0
    amount = abs(amount)
    q = 10**decimals
    whole, frac = divmod(amount, q)
    s = f"{whole}.{frac:0{decimals}d}".rstrip("0").rstrip(".")
    if "." in s:
        w, f = s.split(".", 1)
        s = w + "." + f[:sig].rstrip("0")
        s = s.rstrip(".")
    return ("-" if neg else "") + s


def usdg_fmt(amount: int) -> str:
    return fmt_units(amount, 6)


def pnl_pct(pnl: int | None, buy: int) -> float | None:
    if pnl is None or buy <= 0:
        return None
    return pnl * 100.0 / buy


def pct_fmt(pct: float | None) -> str:
    if pct is None:
        return ""
    sign = "+" if pct > 0 else ""
    return f"{sign}{pct:.1f}%"


def parse_px(raw: Any) -> float:
    if raw is None or raw == "":
        return 0.0
    try:
        v = float(raw)
    except (TypeError, ValueError):
        return 0.0
    return v if v > 0 else 0.0


def usd_fmt(amount: float, digits: int = 4) -> str:
    if abs(amount) < 0.5 * 10 ** (-digits):
        return "0"
    s = f"{amount:.{digits}f}".rstrip("0").rstrip(".")
    return s or "0"


def age_fmt(seconds: float) -> str:
    s = max(0, int(seconds))
    if s < 60:
        return f"{s}s ago"
    m = s // 60
    if m < 120:
        return f"{m}m ago"
    return f"{m // 60}h ago"


def parse_fee_wei(info: Any) -> int:
    if not isinstance(info, dict):
        return 0
    fee = info.get("fee")
    if isinstance(fee, dict):
        got = parse_u256(fee.get("value"))
        if got:
            return got
    if fee is not None and not isinstance(fee, dict):
        got = parse_u256(fee)
        if got:
            return got
    used = parse_u256(info.get("gas_used"))
    price = parse_u256(info.get("gas_price") or info.get("effective_gas_price"))
    return used * price


def fee_from_transfers(items: list) -> int:
    for row in items:
        if not isinstance(row, dict):
            continue
        tx = row.get("transaction")
        if isinstance(tx, dict):
            got = parse_fee_wei(tx)
            if got:
                return got
    return 0


def default_rates() -> dict[str, float]:
    return {"usdg": 1.0, "eth": 0.0, "weth": 0.0}


def remember_rates(usdg: float, eth: float, weth: float) -> dict[str, float]:
    if not eth and weth:
        eth = weth
    if eth and not weth:
        weth = eth
    rates = {"usdg": usdg if usdg > 0 else 1.0, "eth": eth, "weth": weth}
    if eth > 0:
        _MEM["rates"] = rates
        _MEM["rates_at"] = time.time()
    return rates


def harvest_rates(eoa: Any, bags: Any) -> None:
    eth = parse_px((eoa or {}).get("exchange_rate")) if isinstance(eoa, dict) else 0.0
    usdg = 0.0
    weth = 0.0
    items = bags if isinstance(bags, list) else ((bags or {}).get("items") or [] if isinstance(bags, dict) else [])
    for row in items:
        if not isinstance(row, dict):
            continue
        addr = token_row_address(row)
        tok = row.get("token") if isinstance(row.get("token"), dict) else {}
        px = parse_px((tok or {}).get("exchange_rate") or row.get("exchange_rate"))
        if addr == USDG and px:
            usdg = px
        if addr == WETH and px:
            weth = px
    remember_rates(usdg, eth, weth)


def usd_rates() -> dict[str, float]:
    now = time.time()
    hit = _MEM.get("rates") or {}
    if now - float(_MEM.get("rates_at") or 0) < BS_RATE_TTL and parse_px(hit.get("eth")):
        return {
            "usdg": parse_px(hit.get("usdg")) or 1.0,
            "eth": parse_px(hit.get("eth")),
            "weth": parse_px(hit.get("weth")) or parse_px(hit.get("eth")),
        }
    st = _bs_get("/stats")
    eth = parse_px((st or {}).get("coin_price")) if isinstance(st, dict) else 0.0
    usdg = 1.0
    weth = eth
    u = _bs_get(f"/tokens/{USDG}")
    w = _bs_get(f"/tokens/{WETH}")
    if isinstance(u, dict) and parse_px(u.get("exchange_rate")):
        usdg = parse_px(u.get("exchange_rate"))
    if isinstance(w, dict) and parse_px(w.get("exchange_rate")):
        weth = parse_px(w.get("exchange_rate"))
        if not eth:
            eth = weth
    return remember_rates(usdg, eth, weth)


def cached_usd_rates() -> dict[str, float] | None:
    hit = _MEM.get("rates") or {}
    eth = parse_px(hit.get("eth"))
    if not eth:
        return None
    return {
        "usdg": parse_px(hit.get("usdg")) or 1.0,
        "eth": eth,
        "weth": parse_px(hit.get("weth")) or eth,
    }


def net_weth(tx: dict) -> tuple[int, int]:
    out = int(tx.get("weth_out") or 0)
    inn = int(tx.get("weth_in") or 0)
    return max(0, out - inn), max(0, inn - out)


def tx_to_usd(tx: dict, rates: dict[str, float]) -> dict[str, float]:
    usdg_px = parse_px(rates.get("usdg")) or 1.0
    eth_px = parse_px(rates.get("eth"))
    weth_px = parse_px(rates.get("weth")) or eth_px
    spent, recv = net_weth(tx)
    buy = int(tx.get("usdg_out") or 0) / 1e6 * usdg_px + spent / 1e18 * weth_px
    sell = int(tx.get("usdg_in") or 0) / 1e6 * usdg_px + recv / 1e18 * weth_px
    gas = int(tx.get("fee_wei") or 0) / 1e18 * eth_px
    return {"buy_usd": buy, "sell_usd": sell, "gas_usd": gas}


def atomic_write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f".{path.name}.tmp")
    tmp.write_text(text)
    tmp.replace(path)


def read_json(path: Path, default: Any) -> Any:
    if not path.exists():
        return default
    try:
        return json.loads(path.read_text())
    except (OSError, json.JSONDecodeError):
        return default


def default_sizes() -> dict[str, str]:
    desk = read_json(DESK, {})
    if isinstance(desk, dict) and desk.get("usdg"):
        return {
            "usdg": str(desk.get("usdg") or "500000"),
            "weth": str(desk.get("weth") or "100000000000000"),
            "native": str(desk.get("native") or "100000000000000"),
        }
    roster = read_json(ROSTER, [])
    sizes = {"usdg": "500000", "weth": "100000000000000", "native": "100000000000000"}
    if isinstance(roster, list) and roster:
        by = roster[0].get("size_by_asset") or {}
        for key, addr in (("native", NATIVE), ("weth", WETH), ("usdg", USDG)):
            for k, v in by.items():
                if _norm(k) == addr:
                    sizes[key] = str(v)
    return sizes


def roster_usdg_raw(entry: dict) -> int | None:
    by = entry.get("size_by_asset") or {}
    if not isinstance(by, dict):
        return None
    for k, v in by.items():
        if _norm(k) == USDG:
            return parse_u256(v)
    return None


def roster_cap_eth_raw(entry: dict) -> int:
    by = entry.get("match_cap_by_asset") or {}
    if not isinstance(by, dict):
        return 0
    for want in (WETH, NATIVE):
        for k, v in by.items():
            if _norm(k) == _norm(want):
                n = parse_u256(v)
                if n:
                    return n
    return 0


def _size_positive(value: Any) -> bool:
    try:
        return parse_u256(value) > 0
    except (TypeError, ValueError):
        return False


def leader_armed(entry: dict) -> bool:
    by = entry.get("size_by_asset") or {}
    if not isinstance(by, dict):
        return False
    return any(_size_positive(v) for v in by.values())


def roster_size_fmt(entry: dict) -> str:
    if not leader_armed(entry):
        return "off"
    by = entry.get("size_by_asset") or {}
    labels = ((USDG, "USDG", 6), (WETH, "WETH", 18), (NATIVE, "ETH", 18))
    parts = []
    for addr, name, dec in labels:
        for k, v in by.items():
            if _norm(k) == addr and _size_positive(v):
                parts.append(f"{fmt_units(parse_u256(v), dec)} {name}")
                break
    return " · ".join(parts) if parts else "off"


def decorate_roster(entries: list[dict], occupancy: dict | None = None) -> list[dict]:
    occ = occupancy or {}
    out = []
    for e in entries:
        row = dict(e)
        raw = roster_usdg_raw(e)
        row["usdg_fmt"] = usdg_fmt(raw) if raw is not None else "—"
        row["armed"] = leader_armed(e)
        row["size_fmt"] = roster_size_fmt(e)
        wei = parse_u256(e.get("min_leader_wei") or 0)
        row["min_fmt"] = fmt_units(wei, 18) if wei else ""
        cap_wei = roster_cap_eth_raw(e)
        row["cap_eth_fmt"] = fmt_units(cap_wei, 18) if cap_wei else ""
        key = str(e.get("address") or "").lower()
        slot = occ.get(key) or {}
        row["would_fire"] = int(slot.get("would_fire") or 0)
        row["no_wallet"] = int(slot.get("no_wallet") or 0)
        row["in_flight"] = int(slot.get("in_flight") or 0)
        out.append(row)
    return out


def _asset_map(existing: dict, amounts: dict[str, str]) -> dict:
    by = dict(existing or {})
    mapping = {NATIVE: amounts["native"], WETH: amounts["weth"], USDG: amounts["usdg"]}
    lower = {_norm(k): k for k in by}
    for addr, amt in mapping.items():
        if addr in lower:
            by[lower[addr]] = amt
        else:
            by[addr] = amt
    return by


def apply_sizes_to_entry(entry: dict, sizes: dict[str, str]) -> dict:
    entry["size_by_asset"] = _asset_map(entry.get("size_by_asset") or {}, sizes)
    return entry


def apply_match_caps_to_entry(entry: dict, caps: dict[str, str]) -> dict:
    by = dict(entry.get("match_cap_by_asset") or {})
    key_for = {"usdg": USDG, "weth": WETH, "native": NATIVE}
    lower = {_norm(k): k for k in by}
    for name, amt in caps.items():
        addr = key_for.get(name)
        if addr is None:
            continue
        if addr in lower:
            by[lower[addr]] = amt
        else:
            by[addr] = amt
    entry["match_cap_by_asset"] = by
    return entry


def match_caps_from_human(human: str, rates: dict) -> dict[str, str]:
    raw = apply_human_sizes({"usdg": human})["usdg"]
    usdg_px = parse_px(rates.get("usdg")) or 1.0
    eth_px = parse_px(rates.get("weth")) or parse_px(rates.get("eth"))
    if not eth_px:
        raise ValueError("need ETH price to convert match cap")
    notional = (parse_u256(raw) / 1e6) * usdg_px
    wei = str(int(notional / eth_px * 10**18))
    return {"usdg": raw, "weth": wei, "native": wei}


def desk_match() -> tuple[bool, str]:
    desk = read_json(DESK, {})
    if not isinstance(desk, dict):
        return False, ""
    return bool(desk.get("match_leader")), str(desk.get("match_cap_usdg") or "")


def load_roster_entries() -> list[dict]:
    raw = read_json(ROSTER, [])
    return raw if isinstance(raw, list) else []


def roster_addrs(entries: list[dict] | None = None) -> set[str]:
    out: set[str] = set()
    for e in entries if entries is not None else load_roster_entries():
        if not isinstance(e, dict):
            continue
        addr = _norm(e.get("address"))
        if addr:
            out.add(addr)
    return out


def roster_tape_rows(rows: list[dict], addrs: set[str] | None = None) -> list[dict]:
    want = addrs if addrs is not None else roster_addrs()
    if not want:
        return []
    return [r for r in rows if _norm((r or {}).get("leader")) in want]


def write_roster(entries: list[dict]) -> None:
    atomic_write(ROSTER, json.dumps(entries, indent=2) + "\n")


def load_fills_lines(path: Path) -> list[dict]:
    if not path.exists():
        return []
    seen: set[str] = set()
    out: list[dict] = []
    for line in path.read_text().splitlines():
        if not line.strip():
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(obj, dict):
            continue
        key = _norm(obj.get("our_hash"))
        if not key or key in seen:
            continue
        seen.add(key)
        out.append(obj)
    return out[-FILLS_KEEP:]


def fills_payload() -> dict:
    names = {
        _norm(e.get("address")): str(e.get("name") or "").strip()
        for e in load_roster_entries()
        if isinstance(e, dict)
    }
    rows = []
    for obj in reversed(load_fills_lines(FILLS)):
        token = _norm(obj.get("token"))
        leader = _norm(obj.get("leader"))
        meta = token_meta(token, network=False) if token else {"symbol": "", "name": ""}
        rows.append({
            "ts": obj.get("ts"),
            "token": token or obj.get("token"),
            "leader": leader or obj.get("leader"),
            "our_hash": _norm(obj.get("our_hash")) or obj.get("our_hash"),
            "tx_hash": obj.get("tx_hash"),
            "entry_delta": obj.get("entry_delta"),
            "name": names.get(leader, ""),
            "symbol": meta.get("symbol") or "",
            "token_name": meta.get("name") or "",
            "gmgn": (GMGN + token) if token else "",
        })
    return {"fills": rows}


def _control_dict() -> dict:
    ctl = read_json(CONTROL, None)
    return ctl if isinstance(ctl, dict) else {}


def write_control_flags(
    paused: bool | None = None, patched_copy: bool | None = None
) -> dict:
    del patched_copy
    # Never rewrite state.json — detect owns `seen` and would race.
    # Always persist both keys so a pause click cannot drop patched_copy.
    ctl = _control_dict()
    out = {
        "paused": bool(paused) if paused is not None else bool(ctl.get("paused", False)),
        # Patched copy stays off. A pause click cannot turn it back on.
        "patched_copy": False,
    }
    atomic_write(CONTROL, json.dumps(out, separators=(",", ":")))
    return out


def write_control(paused: bool) -> None:
    write_control_flags(paused=bool(paused))


def write_patched_copy(on: bool) -> None:
    del on
    write_control_flags(patched_copy=False)


def control_paused(state_paused: bool) -> bool:
    ctl = _control_dict()
    if "paused" in ctl:
        return bool(ctl.get("paused"))
    return state_paused


def control_patched_copy(state_patched: bool) -> bool:
    ctl = _control_dict()
    if "patched_copy" in ctl:
        return bool(ctl.get("patched_copy"))
    return state_patched


def validate_leader(body: dict) -> dict:
    addr = str(body.get("address") or "").strip()
    if not valid_addr(addr):
        raise ValueError("invalid leader address")
    mode = str(body.get("exit_mode") or "timer")
    if mode not in ("timer", "mirror_sell", "mirror_proportion", "packed", "mirror_or_timer"):
        raise ValueError("invalid exit_mode")
    sizes = default_sizes()
    if body.get("usdg"):
        sizes["usdg"] = str(int(parse_u256(body.get("usdg"))))
    entry = {
        "address": addr,
        "min_leader_wei": str(body.get("min_leader_wei") or "0"),
        "exit_mode": mode,
        "reentries": bool(body.get("reentries")),
        "size_by_asset": {
            NATIVE: sizes["native"],
            WETH: sizes["weth"],
            USDG: sizes["usdg"],
        },
    }
    if body.get("hold") is not None:
        entry["hold"] = int(body["hold"])
    elif mode == "mirror_or_timer":
        entry["hold"] = 900
    entry["max_adds"] = parse_max_adds(body)
    named = parse_leader_name(body)
    if named:
        entry["name"] = named
    if mode == "mirror_or_timer":
        tp = parse_lane_int(body.get("tp_bps"), 500, 20_000, "tp_bps")
        sl = parse_lane_int(body.get("sl_bps"), 1_000, 9_000, "sl_bps")
        if tp is not None:
            entry["tp_bps"] = tp
        if sl is not None:
            entry["sl_bps"] = sl
    elif body.get("tp_bps") not in (None, "") or body.get("sl_bps") not in (None, ""):
        raise ValueError("tp_bps/sl_bps only valid on mirror_or_timer")
    if mode == "mirror_proportion":
        tps = parse_tps(body.get("tps") or [])
        if tps:
            entry["tps"] = tps
    elif body.get("tps") not in (None, "", []):
        raise ValueError("tps only valid on mirror_proportion")
    if mode == "packed":
        sab = parse_lane_int(body.get("sell_after_blocks"), 0, 5, "sell_after_blocks")
        if sab is not None:
            entry["sell_after_blocks"] = sab
    elif body.get("sell_after_blocks") not in (None, ""):
        raise ValueError("sell_after_blocks only valid on packed")
    return entry


def parse_tps(raw) -> list[dict]:
    if raw is None or raw == "" or raw == []:
        return []
    if not isinstance(raw, list):
        raise ValueError("invalid tps")
    if len(raw) > 4:
        raise ValueError("too many tps")
    out = []
    prev = 0
    sold = 0
    for row in raw:
        if not isinstance(row, dict):
            raise ValueError("invalid tps")
        bps = parse_lane_int(row.get("bps"), 500, 100_000, "tp bps")
        sell = parse_lane_int(row.get("sell_bps"), 100, 10_000, "sell bps")
        if bps is None or sell is None:
            raise ValueError("invalid tps")
        if bps <= prev:
            raise ValueError("tp percents must increase")
        prev = bps
        sold += sell
        out.append({"bps": bps, "sell_bps": sell})
    if sold > 10_000:
        raise ValueError("tp sell shares exceed 100%")
    return out


def parse_lane_int(raw, lo: int, hi: int, label: str) -> int | None:
    if raw is None or str(raw).strip() == "":
        return None
    s = str(raw).strip()
    try:
        n = int(s, 10)
    except ValueError as exc:
        raise ValueError(f"invalid {label}") from exc
    if n < lo or n > hi:
        raise ValueError(f"invalid {label}")
    return n


NAME_MAX = 48


def parse_leader_name(body: dict) -> str | None:
    if "name" not in body:
        return None
    s = str(body.get("name") or "").strip()
    if len(s) > NAME_MAX:
        raise ValueError("name too long")
    return s


def parse_max_adds(body: dict) -> int | None:
    raw = body.get("max_adds")
    if raw is None or str(raw).strip() == "":
        return None
    s = str(raw).strip()
    if not s.isdigit() or (len(s) > 1 and s.startswith("0")):
        raise ValueError("invalid max_adds")
    return int(s)


class TapeTail:
    def __init__(self) -> None:
        self.offset = 0
        self.inode: int | None = None
        self.rows = 0
        self.hist: Counter[str] = Counter()
        self.recent: list[dict] = []
        self.hits: list[dict] = []
        self.events: list[dict] = []
        self.by_hash: dict[str, dict] = {}
        self.leftover = b""
        self.caught_up = False
        self.occupancy: dict[str, Counter] = {}

    def reset(self) -> None:
        self.offset = 0
        self.rows = 0
        self.hist = Counter()
        self.recent = []
        self.hits = []
        self.events = []
        self.by_hash = {}
        self.leftover = b""
        self.caught_up = False
        self.occupancy = {}

    def ingest(self, obj: dict) -> None:
        dec = str(obj.get("decision") or "")
        self.hist[dec] += 1
        leader_key = str(obj.get("leader") or "").lower()
        if leader_key.startswith("0x") and dec in (
            "WouldFire",
            "Skip(NoWallet)",
            "Skip(InFlight)",
        ):
            slot = self.occupancy.setdefault(leader_key, Counter())
            slot[dec] += 1
        self.rows += 1
        venue = obj.get("venue")
        leader = obj.get("leader")
        token = obj.get("token")
        key = obj.get("our_hash") or obj.get("tx_hash")
        if dec == "WouldFire" and key:
            self.by_hash[str(key)] = {
                "venue": venue,
                "leader": leader,
                "token": token,
                "exit": obj.get("exit"),
            }
        elif dec in ("OurFill", "DualPath", "OurExit", "ExitReject", "ExitRevert", "NeverFilled") and key:
            src = self.by_hash.get(str(key))
            if src:
                if venue in (None, "", "unknown"):
                    venue = src.get("venue")
                if not token:
                    token = src.get("token")
                if src.get("leader"):
                    leader = src["leader"]
        slim = {
            "decision": dec,
            "venue": venue,
            "leader": leader,
            "token": token,
            "tx_hash": obj.get("tx_hash"),
            "our_hash": obj.get("our_hash"),
            "entry_delta": obj.get("entry_delta"),
            "exit": obj.get("exit"),
            "exec_ok": obj.get("exec_ok"),
            "sequencer_ok": obj.get("sequencer_ok"),
            # Why a rostered KnownUnadapted row was not PatchedCopied (detect
            # `patched_skip`), and the venue's own reason. Both None when n/a.
            "patched_skip": obj.get("patched_skip"),
            "unadapted_reason": obj.get("unadapted_reason"),
        }
        self.recent.append(slim)
        if len(self.recent) > TAPE_KEEP:
            self.recent = self.recent[-TAPE_KEEP:]
        if dec in INTERESTING or obj.get("entry_delta") is not None:
            self.hits.append(slim)
            if len(self.hits) > RECENT_KEEP:
                self.hits = self.hits[-RECENT_KEEP:]
        if DASH_PNL and dec in ("WouldFire", "OurFill", "OurExit", "ExitReject", "ExitRevert", "NeverFilled", "EntryRevert", "AddRevert"):
            self.events.append(slim)

    def poll(self) -> bool:
        with _TAIL_LOCK:
            return self._poll_unlocked()

    def _poll_unlocked(self) -> bool:
        if not TAPE.exists():
            self.caught_up = True
            return False
        st = TAPE.stat()
        if self.inode is not None and st.st_ino != self.inode:
            self.reset()
        self.inode = st.st_ino
        if st.st_size < self.offset:
            self.offset = 0
            self.leftover = b""
        with TAPE.open("rb") as f:
            f.seek(self.offset)
            chunk = f.read(TAPE_POLL_CHUNK)
            self.offset = f.tell()
        data = self.leftover + chunk
        if not data:
            self.caught_up = self.offset >= st.st_size
            return False
        if self.offset < st.st_size:
            last_nl = data.rfind(b"\n")
            if last_nl < 0:
                self.leftover = data
                self.caught_up = False
                return False
            self.leftover = data[last_nl + 1 :]
            data = data[: last_nl + 1]
        else:
            self.leftover = b""
        added = False
        for line in data.decode("utf-8", errors="replace").splitlines():
            if not line.strip():
                continue
            try:
                self.ingest(json.loads(line))
                added = True
            except json.JSONDecodeError:
                continue
        self.caught_up = self.offset >= st.st_size and not self.leftover
        return added

    def view(self, hist_n: int = 16, hits_n: int | None = 40) -> dict:
        with _TAIL_LOCK:
            hits = self.hits if hits_n is None else self.hits[-hits_n:]
            occupancy = {
                addr: {
                    "would_fire": c.get("WouldFire", 0),
                    "no_wallet": c.get("Skip(NoWallet)", 0),
                    "in_flight": c.get("Skip(InFlight)", 0),
                }
                for addr, c in self.occupancy.items()
            }
            return {
                "tape_rows": self.rows,
                "histogram": self.hist.most_common(hist_n),
                "hits": list(reversed(hits)),
                "recent": list(reversed(self.recent)),
                "occupancy": occupancy,
            }

    def events_copy(self) -> list[dict]:
        with _TAIL_LOCK:
            return list(self.events)

    def ingest_caught_up(self) -> bool:
        with _TAIL_LOCK:
            return bool(self.caught_up)


TAIL = TapeTail()


def proc_status() -> tuple[bool, str]:
    if not PID.exists():
        return False, ""
    raw = PID.read_text().strip()
    try:
        pid = int(raw)
    except ValueError:
        return False, raw
    try:
        os.kill(pid, 0)
        return True, str(pid)
    except OSError:
        return False, str(pid)


def load_blockscout_key(env_files: tuple[Path, ...] | None = None) -> str:
    """Telegram-style allowlist. Never ingest wallet / Alchemy / sequencer lines."""
    now = time.time()
    if env_files is None:
        cached = str(_MEM.get("bs_key") or "")
        if cached and now - float(_MEM.get("bs_key_at") or 0) < BS_KEY_TTL:
            return cached
    for key in ("BLOCKSCOUT_API_KEY", "SLEEPER_BLOCKSCOUT_KEY"):
        val = (os.environ.get(key) or "").strip()
        if val:
            if env_files is None:
                _MEM["bs_key"] = val
                _MEM["bs_key_at"] = now
            return val
    got = ""
    for path in env_files or BS_ENV_FILES:
        if not path.is_file():
            continue
        try:
            text = path.read_text()
        except OSError:
            continue
        for line in text.splitlines():
            s = line.strip()
            if not s or s.startswith("#") or "=" not in s:
                continue
            key, _, val = s.partition("=")
            key = key.strip()
            if key not in BS_KEEP:
                continue
            got = val.strip().strip('"').strip("'")
            if got:
                break
        if got:
            break
    if env_files is None:
        _MEM["bs_key"] = got
        _MEM["bs_key_at"] = now
    return got


def _addr_of(obj: Any) -> str:
    if isinstance(obj, str):
        return _norm(obj)
    if isinstance(obj, dict):
        return _norm(obj.get("hash") or obj.get("address") or "")
    return ""


def parse_iso_ts(raw: Any) -> int:
    if raw is None:
        return 0
    if isinstance(raw, (int, float)):
        return int(raw)
    s = str(raw).strip()
    if not s:
        return 0
    if s.isdigit():
        return int(s)
    try:
        from datetime import datetime

        return int(datetime.fromisoformat(s.replace("Z", "+00:00")).timestamp())
    except ValueError:
        return 0


def _bs_get(path: str, timeout: float = 12.0) -> Any:
    now = time.time()
    if now < float(_MEM.get("bs_backoff_until") or 0):
        return None
    key = load_blockscout_key()
    url = BS_BASE + path
    headers = {
        "Accept": "application/json",
        "User-Agent": "mirror-dash/1",
    }
    if key:
        headers["Authorization"] = f"Bearer {key}"
    req = urllib.request.Request(url, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return json.loads(resp.read().decode())
    except urllib.error.HTTPError as e:
        try:
            e.read()
        except OSError:
            pass
        wait = bs_http_error_backoff(
            e.code, e.headers.get("Retry-After") if e.headers else None
        )
        if wait:
            _MEM["bs_backoff_until"] = now + wait
        return None
    except (urllib.error.URLError, TimeoutError, json.JSONDecodeError, OSError):
        return None


def bs_http_error_backoff(code: int, retry_after: str | None = None) -> float | None:
    """Global mute only for auth/rate/server errors. 404 is per-hash."""
    if code in (401, 402, 403):
        return 300.0
    if code == 429:
        try:
            return float(retry_after or 30)
        except (TypeError, ValueError):
            return 30.0
    if code >= 500:
        return 30.0
    return None


def _with_query(path: str, extra: dict[str, Any] | None = None) -> str:
    if "?" in path:
        base, qs = path.split("?", 1)
        cur = dict(parse_qsl(qs, keep_blank_values=True))
    else:
        base, cur = path, {}
    for k, v in (extra or {}).items():
        if v is None or isinstance(v, (dict, list)):
            continue
        cur[str(k)] = str(v)
    return base + ("?" + urlencode(cur) if cur else "")


def _bs_items(path: str, max_pages: int = BS_FUND_PAGES) -> tuple[list, bool]:
    items: list = []
    extra: dict[str, Any] = {}
    for _ in range(max(1, max_pages)):
        data = _bs_get(_with_query(path, extra))
        if data is None:
            return items, False
        if isinstance(data, list):
            items.extend(data)
            return items, True
        if not isinstance(data, dict):
            return items, False
        batch = data.get("items")
        if isinstance(batch, list):
            items.extend(batch)
        nxt = data.get("next_page_params")
        if not nxt:
            return items, True
        extra = dict(nxt) if isinstance(nxt, dict) else {}
        if not extra:
            return items, True
    return items, False


def _tx_ok(row: dict) -> bool:
    st = row.get("status")
    if st in ("error", "failed", "0", 0, False):
        return False
    if st in (None, "", "ok", "success", "1", 1, True):
        return True
    return str(st).lower() in ("ok", "success")


def is_contract(addr: str, known: dict[str, bool] | None = None) -> bool | None:
    a = _norm(addr)
    if not a:
        return None
    if known is not None and a in known:
        return bool(known[a])
    with _CACHE_LOCK:
        hit = _MEM.get("contracts") or {}
        if a in hit:
            return bool(hit[a])
    info = _bs_get(f"/addresses/{a}")
    if not isinstance(info, dict) or "is_contract" not in info:
        return None
    val = bool(info.get("is_contract"))
    with _CACHE_LOCK:
        _MEM.setdefault("contracts", {})[a] = val
    return val


def net_token_eoa_flow(
    items: list, token: str, desk: str, known: dict[str, bool] | None = None
) -> tuple[int, int, bool]:
    """Token in from EOAs minus out to EOAs. Pools are ignored. Incomplete if an address is unknown."""
    desk, want = _norm(desk), _norm(token)
    dep = wdr = 0
    ok = True
    for row in items:
        if not isinstance(row, dict):
            continue
        addr = token_row_address(row)
        if addr and addr != want:
            continue
        frm, to = _addr_of(row.get("from")), _addr_of(row.get("to"))
        amt = token_row_value(row)
        if amt <= 0:
            continue
        if to == desk and frm != desk:
            other = frm
            inbound = True
        elif frm == desk and to != desk:
            other = to
            inbound = False
        else:
            continue
        flag = is_contract(other, known)
        if flag is None:
            ok = False
            continue
        if flag:
            continue
        if inbound:
            dep += amt
        else:
            wdr += amt
    return dep, wdr, ok


def net_eoa_native(txs: list) -> tuple[int, int]:
    """ETH into the EOA from outside, ETH the EOA sent off-desk. Not gas."""
    eoa, sw = _norm(EOA), _norm(SWAPPER)
    skip = {eoa, sw, ""}
    dep = wdr = 0
    for row in txs:
        if not isinstance(row, dict) or not _tx_ok(row):
            continue
        frm, to = _addr_of(row.get("from")), _addr_of(row.get("to"))
        val = parse_u256(row.get("value"))
        if val <= 0:
            continue
        if to == eoa and frm not in skip:
            dep += val
        elif frm == eoa and to not in skip:
            wdr += val
    return dep, wdr


def empty_funding() -> dict[str, Any]:
    return {"ok": False, "usdg": 0, "weth": 0, "eth": 0, "complete": False}


def funding_from_pages(
    usdg_rows: list,
    weth_rows: list,
    tx_rows: list,
    complete: bool,
    known: dict[str, bool] | None = None,
) -> dict[str, Any]:
    usdg_in, usdg_out, usdg_ok = net_token_eoa_flow(usdg_rows, USDG, SWAPPER, known)
    weth_in, weth_out, weth_ok = net_token_eoa_flow(weth_rows, WETH, SWAPPER, known)
    eth_in, eth_out = net_eoa_native(tx_rows)
    usdg = usdg_in - usdg_out
    weth = weth_in - weth_out
    eth = eth_in - eth_out
    ok = bool(complete and usdg_ok and usdg_in > 0)
    return {
        "ok": ok,
        "complete": complete and usdg_ok,
        "usdg": usdg,
        "weth": weth,
        "eth": eth,
        "usdg_in": usdg_in,
        "usdg_out": usdg_out,
        "weth_in": weth_in,
        "weth_out": weth_out,
        "eth_in": eth_in,
        "eth_out": eth_out,
    }


def load_funding() -> dict[str, Any]:
    now = time.time()
    with _CACHE_LOCK:
        hit = _MEM.get("funding") or {}
        at = float(_MEM.get("funding_at") or 0)
        if hit and now - at < BS_FUND_TTL:
            return dict(hit)
    with _FUND_LOCK:
        now = time.time()
        with _CACHE_LOCK:
            hit = _MEM.get("funding") or {}
            at = float(_MEM.get("funding_at") or 0)
            if hit and now - at < BS_FUND_TTL:
                return dict(hit)
        usdg_rows, usdg_ok = _bs_items(f"/addresses/{SWAPPER}/token-transfers?token={USDG}")
        weth_rows, weth_ok = _bs_items(f"/addresses/{SWAPPER}/token-transfers?token={WETH}")
        out = funding_from_pages(usdg_rows, weth_rows, [], usdg_ok and weth_ok)
        with _CACHE_LOCK:
            _MEM["funding"] = out
            # Misses are not sticky — 429s would hide cash PnL for five minutes.
            _MEM["funding_at"] = time.time() if out.get("ok") else 0.0
        return out


def desk_marked_usd(balances: dict) -> float:
    """Swapper float only. Gas EOA ETH is displayed, not PnL."""
    return float(balances.get("usdg_usd") or 0) + float(balances.get("weth_usd") or 0)


def cash_vs_funded(balances: dict, fund: dict, rates: dict[str, float]) -> dict[str, Any]:
    """Desk PnL = swapper USDG+WETH minus net EOA token deposits. Gas EOA is out."""
    usdg_px = parse_px(rates.get("usdg")) or 1.0
    weth_px = parse_px(rates.get("weth")) or parse_px(rates.get("eth"))
    funded_usdg = int(fund.get("usdg") or 0)
    funded_weth = int(fund.get("weth") or 0)
    # Unclassified WETH outflows must not mint profit (negative basis).
    funded_usd = funded_usdg / 1e6 * usdg_px + max(0, funded_weth) / 1e18 * weth_px
    current = desk_marked_usd(balances)
    usdg_now = float(balances.get("usdg_usd") or 0)
    ok = bool(fund.get("ok"))
    pnl = current - funded_usd if ok else None
    usdg_pnl = usdg_now - (funded_usdg / 1e6 * usdg_px) if ok else None
    return {
        "pnl_kind": "cash" if ok else "unset",
        "pnl_total": pnl,
        "pnl_total_fmt": usd_fmt(pnl) if pnl is not None else "",
        "usdg_pnl": usdg_pnl,
        "usdg_pnl_fmt": usd_fmt(usdg_pnl) if usdg_pnl is not None else "",
        "funded_ok": ok,
        "funded_usd": funded_usd if ok else None,
        "funded_fmt": usd_fmt(funded_usd) if ok else "",
        "funded_usdg": funded_usdg,
        "funded_usdg_fmt": usdg_fmt(funded_usdg),
        "funded_weth": funded_weth,
        "funded_eth": 0,
    }


def _try_fresh(bucket: str, key: str, ttl: float) -> bool:
    tries = _MEM.setdefault(bucket, {})
    return time.time() - float(tries.get(key) or 0) >= ttl


def _mark_try(bucket: str, key: str) -> None:
    _MEM.setdefault(bucket, {})[key] = time.time()


def hex_stub(addr: str) -> str:
    a = _norm(addr)
    return a[2:6].upper() if len(a) >= 6 else ""


def parse_token_info(obj: Any) -> dict[str, Any] | None:
    if not isinstance(obj, dict):
        return None
    tok = obj.get("token") if isinstance(obj.get("token"), dict) else obj
    if not isinstance(tok, dict):
        return None
    addr = _norm(
        tok.get("address")
        or tok.get("address_hash")
        or obj.get("address")
        or obj.get("address_hash")
    )
    if not addr:
        return None
    try:
        decimals = int(tok.get("decimals") or 18)
    except (TypeError, ValueError):
        decimals = 18
    return {
        "address": addr,
        "symbol": str(tok.get("symbol") or "").strip(),
        "name": str(tok.get("name") or "").strip(),
        "decimals": decimals,
    }


def meta_resolved(meta: dict | None, addr: str) -> bool:
    if not meta:
        return False
    stub = hex_stub(addr)
    symbol = str(meta.get("symbol") or "").strip()
    name = str(meta.get("name") or "").strip()
    if name and name.lower() not in ("token", stub.lower()):
        return True
    if symbol and symbol.upper() != stub:
        return True
    return False


def store_token_meta(addr: str, symbol: str, name: str, decimals: int) -> dict[str, Any] | None:
    a = _norm(addr)
    meta = {"symbol": (symbol or "").strip(), "name": (name or "").strip(), "decimals": decimals}
    if not a or not meta_resolved(meta, a):
        return None
    with _CACHE_LOCK:
        _MEM["tokens"][a] = meta
    _cache_save()
    return meta


def ingest_token_info(obj: Any) -> None:
    info = parse_token_info(obj)
    if info:
        store_token_meta(info["address"], info["symbol"], info["name"], info["decimals"])


def _cache_load() -> None:
    disk = read_json(CACHE, {})
    if not isinstance(disk, dict):
        return
    kept: dict[str, Any] = {}
    for addr, meta in (disk.get("tokens") or {}).items():
        if isinstance(meta, dict) and meta_resolved(meta, addr):
            kept[_norm(addr)] = meta
    txs: dict[str, Any] = {}
    for h, row in (disk.get("txs") or {}).items():
        if tx_row_complete(row):
            txs[_norm(h)] = row
    with _CACHE_LOCK:
        _MEM["tokens"].update(kept)
        _MEM["txs"].update(txs)


def _cache_save() -> None:
    with _CACHE_LOCK:
        payload = {
            "tokens": _MEM["tokens"],
            "txs": {h: row for h, row in _MEM["txs"].items() if tx_row_complete(row)},
        }
    try:
        atomic_write(CACHE, json.dumps(payload, separators=(",", ":")))
    except OSError:
        pass


def token_meta(addr: str, network: bool = True) -> dict[str, Any]:
    a = _norm(addr)
    if not a or a in (NATIVE, USDG, WETH):
        known = {
            NATIVE: {"symbol": "ETH", "name": "Ether", "decimals": 18},
            USDG: {"symbol": "USDG", "name": "USDG", "decimals": 6},
            WETH: {"symbol": "WETH", "name": "Wrapped Ether", "decimals": 18},
        }
        return known.get(a, {"symbol": "", "name": "", "decimals": 18})
    with _CACHE_LOCK:
        hit = _MEM["tokens"].get(a)
    if hit and meta_resolved(hit, a):
        return hit
    if not network:
        return hit or {"symbol": hex_stub(a), "name": "", "decimals": 18}
    if not _try_fresh("try_tokens", a, BS_TOKEN_MISS_TTL):
        return hit or {"symbol": hex_stub(a), "name": "", "decimals": 18}
    _mark_try("try_tokens", a)
    parsed = parse_token_info(_bs_get(f"/tokens/{a}"))
    if parsed:
        stored = store_token_meta(parsed["address"], parsed["symbol"], parsed["name"], parsed["decimals"])
        if stored:
            return stored
    return {"symbol": hex_stub(a), "name": "", "decimals": 18}


def token_row_address(row: dict) -> str:
    tok = row.get("token")
    if isinstance(tok, str):
        return _norm(tok)
    if isinstance(tok, dict):
        return _norm(tok.get("address") or tok.get("address_hash"))
    return ""


def token_row_decimals(row: dict) -> int:
    tok = row.get("token") if isinstance(row.get("token"), dict) else {}
    try:
        return int((tok or {}).get("decimals") or 18)
    except (TypeError, ValueError):
        return 18


def token_usd(row: dict, rates: dict[str, float]) -> tuple[float, bool]:
    addr = token_row_address(row)
    amt = token_row_value(row)
    if amt <= 0 or not addr:
        return 0.0, True
    if addr not in (USDG, WETH, NATIVE):
        return 0.0, True
    dec = token_row_decimals(row)
    tok = row.get("token") if isinstance(row.get("token"), dict) else {}
    px = parse_px((tok or {}).get("exchange_rate") or row.get("exchange_rate"))
    if addr == USDG:
        px = px or parse_px(rates.get("usdg")) or 1.0
    elif addr == WETH:
        px = px or parse_px(rates.get("weth")) or parse_px(rates.get("eth"))
    if px <= 0:
        return 0.0, False
    return amt / (10**dec) * px, True


def mark_portfolio(eoa_wei: int, sw_wei: int, bags: Any, rates: dict[str, float]) -> dict[str, Any]:
    eth_px = parse_px(rates.get("eth"))
    eoa_usd = eoa_wei / 1e18 * eth_px
    sw_eth_usd = sw_wei / 1e18 * eth_px
    marked = eoa_usd + sw_eth_usd
    unmarked = 0
    items = bags if isinstance(bags, list) else ((bags or {}).get("items") or [] if isinstance(bags, dict) else [])
    usdg_usd = weth_usd = 0.0
    for row in items:
        if not isinstance(row, dict):
            continue
        usd, ok = token_usd(row, rates)
        addr = token_row_address(row)
        if addr == USDG:
            usdg_usd = usd
        elif addr == WETH:
            weth_usd = usd
        if ok:
            marked += usd
        elif token_row_value(row) > 0 and addr in (USDG, WETH, NATIVE):
            unmarked += 1
    return {
        "portfolio_usd": marked,
        "portfolio_fmt": usd_fmt(marked),
        "eoa_usd": eoa_usd,
        "eoa_usd_fmt": usd_fmt(eoa_usd),
        "swapper_eth_usd": sw_eth_usd,
        "swapper_eth_usd_fmt": usd_fmt(sw_eth_usd),
        "usdg_usd": usdg_usd,
        "usdg_usd_fmt": usd_fmt(usdg_usd),
        "weth_usd": weth_usd,
        "weth_usd_fmt": usd_fmt(weth_usd),
        "unmarked_bags": unmarked,
    }


def token_row_value(row: dict) -> int:
    if row.get("value") is not None:
        return parse_u256(row.get("value"))
    total = row.get("total")
    if isinstance(total, dict):
        return parse_u256(total.get("value"))
    return parse_u256(total)


def _pick_token_bal(rows: Any, want: str) -> int | None:
    if rows is None:
        return None
    items = rows if isinstance(rows, list) else (rows.get("items") or [])
    for row in items:
        if isinstance(row, dict) and token_row_address(row) == _norm(want):
            return token_row_value(row)
    return 0


def cash_bags(usdg: int, weth: int) -> list[dict]:
    return [
        {"token": {"address": USDG, "decimals": "6"}, "value": str(usdg or 0)},
        {"token": {"address": WETH, "decimals": "18"}, "value": str(weth or 0)},
    ]


def load_sidecar_balances() -> dict[str, Any] | None:
    raw = read_json(BALANCES, None)
    if not isinstance(raw, dict):
        return None
    try:
        ts = float(raw.get("ts") or 0)
    except (TypeError, ValueError):
        return None
    if ts <= 0:
        return None
    return {
        "ts": ts,
        "eoa_eth": parse_u256(raw.get("eoa_eth")),
        "swapper_eth": parse_u256(raw.get("swapper_eth")),
        "usdg": parse_u256(raw.get("usdg")),
        "weth": parse_u256(raw.get("weth")),
        "weth_total": parse_u256(raw.get("weth_total")) or (parse_u256(raw.get("weth")) + parse_u256(raw.get("swapper_eth"))),
    }


def pack_balances(
    eoa_wei: int,
    sw_wei: int,
    usdg: int,
    weth: int,
    weth_total: int,
    rates: dict[str, float],
    source: str,
    age_s: float,
    as_of: float,
    ok: bool,
) -> dict[str, Any]:
    out = {
        "eoa": EOA,
        "swapper": SWAPPER,
        "eoa_eth": eoa_wei,
        "eoa_eth_fmt": fmt_units(eoa_wei, 18),
        "swapper_eth": sw_wei,
        "swapper_eth_fmt": fmt_units(sw_wei, 18),
        "usdg": usdg,
        "usdg_fmt": usdg_fmt(usdg),
        "weth": weth,
        "weth_fmt": fmt_units(weth, 18),
        "weth_total": weth_total,
        "weth_total_fmt": fmt_units(weth_total, 18),
        "ok": ok,
        "source": source,
        "age_s": age_s,
        "age_fmt": age_fmt(age_s) if as_of else "",
        "as_of": as_of,
    }
    out.update(mark_portfolio(eoa_wei, sw_wei, cash_bags(usdg, weth), rates))
    return out


def fetch_balances() -> dict[str, Any]:
    now = time.time()
    side = load_sidecar_balances()
    if side:
        age = max(0.0, now - float(side["ts"]))
        src = "detect" if age <= SIDECAR_FRESH else "detect-stale"
        return pack_balances(
            int(side["eoa_eth"]),
            int(side["swapper_eth"]),
            int(side["usdg"]),
            int(side["weth"]),
            int(side["weth_total"]),
            usd_rates(),
            src,
            age,
            float(side["ts"]),
            True,
        )
    with _CACHE_LOCK:
        if now - float(_MEM.get("rpc_at") or 0) < BS_BAL_TTL and _MEM.get("rpc"):
            return dict(_MEM["rpc"])
    eoa = _bs_get(f"/addresses/{EOA}")
    sw = _bs_get(f"/addresses/{SWAPPER}")
    bags = _bs_get(f"/addresses/{SWAPPER}/token-balances")
    eoa_wei = parse_u256((eoa or {}).get("coin_balance")) if isinstance(eoa, dict) else 0
    sw_wei = parse_u256((sw or {}).get("coin_balance")) if isinstance(sw, dict) else 0
    usdg = _pick_token_bal(bags, USDG)
    weth = _pick_token_bal(bags, WETH)
    harvest_rates(eoa, bags)
    rates = usd_rates()
    ok = isinstance(eoa, dict) and isinstance(sw, dict) and bags is not None
    out = pack_balances(
        eoa_wei,
        sw_wei,
        usdg or 0,
        weth or 0,
        (weth or 0) + sw_wei,
        rates,
        "blockscout",
        0.0,
        now,
        ok,
    )
    with _CACHE_LOCK:
        _MEM["rpc_at"] = now
        _MEM["rpc"] = out
    return out


def live_balances() -> dict[str, Any]:
    side = load_sidecar_balances()
    if not side:
        return {}
    now = time.time()
    age = max(0.0, now - float(side["ts"]))
    src = "detect" if age <= SIDECAR_FRESH else "detect-stale"
    return pack_balances(
        int(side["eoa_eth"]),
        int(side["swapper_eth"]),
        int(side["usdg"]),
        int(side["weth"]),
        int(side["weth_total"]),
        cached_usd_rates() or default_rates(),
        src,
        age,
        float(side["ts"]),
        True,
    )


def status_ok(status: Any) -> bool:
    if status in ("ok", "success", "1", 1, True):
        return True
    return parse_u256(status) == 1


def topic_address(topic: Any) -> str:
    s = str(topic or "").strip().lower()
    if s.startswith("0x"):
        s = s[2:]
    if len(s) < 40:
        return ""
    return "0x" + s[-40:]


def tx_row_complete(row: Any) -> bool:
    """A receipt we can keep. Empty explorer stubs are not a receipt."""
    if not isinstance(row, dict):
        return False
    if int(row.get("fee_wei") or 0) > 0:
        return True
    if int(row.get("usdg_in") or 0) or int(row.get("usdg_out") or 0):
        return True
    if int(row.get("weth_in") or 0) or int(row.get("weth_out") or 0):
        return True
    return False


def receipt_logs_to_items(logs: Any) -> list[dict]:
    items: list[dict] = []
    if not isinstance(logs, list):
        return items
    want = TRANSFER_TOPIC.lower()
    for log in logs:
        if not isinstance(log, dict):
            continue
        topics = log.get("topics") or []
        if not isinstance(topics, list) or len(topics) < 3:
            continue
        if str(topics[0] or "").strip().lower() != want:
            continue
        items.append(
            {
                "token": {"address": _norm(log.get("address"))},
                "from": {"hash": topic_address(topics[1])},
                "to": {"hash": topic_address(topics[2])},
                "total": {"value": str(parse_u256(log.get("data")))},
            }
        )
    return items


def _rpc_result(method: str, params: list, timeout: float = 8.0) -> Any:
    payload = json.dumps(
        {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
    ).encode()
    req = urllib.request.Request(
        PUBLIC_RPC,
        data=payload,
        headers={
            "Content-Type": "application/json",
            "Accept": "application/json",
            "User-Agent": "Mozilla/5.0",
        },
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            data = json.loads(resp.read().decode())
    except (
        urllib.error.URLError,
        urllib.error.HTTPError,
        TimeoutError,
        json.JSONDecodeError,
        OSError,
        ValueError,
    ):
        return None
    if not isinstance(data, dict) or data.get("error"):
        return None
    return data.get("result")


def block_timestamp(block_hex: str) -> int:
    b = str(block_hex or "").strip().lower()
    if not b:
        return 0
    if not b.startswith("0x"):
        b = hex(parse_u256(b))
    with _CACHE_LOCK:
        hit = (_MEM.get("blocks") or {}).get(b)
    if hit:
        return int(hit)
    raw = _rpc_result("eth_getBlockByNumber", [b, False])
    ts = parse_u256((raw or {}).get("timestamp")) if isinstance(raw, dict) else 0
    if ts:
        with _CACHE_LOCK:
            _MEM.setdefault("blocks", {})[b] = ts
    return ts


def receipt_to_summary(hash_: str, receipt: dict) -> dict[str, Any]:
    items = receipt_logs_to_items(receipt.get("logs"))
    ts = parse_u256(receipt.get("timestamp") or receipt.get("l1Timestamp") or 0)
    if not ts:
        ts = block_timestamp(str(receipt.get("blockNumber") or ""))
    status = "ok" if status_ok(receipt.get("status")) else "0"
    used = parse_u256(receipt.get("gasUsed") or receipt.get("gas_used"))
    price = parse_u256(
        receipt.get("effectiveGasPrice")
        or receipt.get("gasPrice")
        or receipt.get("gas_price")
    )
    row = transfers_to_summary(hash_, items, ts, status)
    row["fee_wei"] = used * price
    return row


def transfers_to_summary(hash_: str, items: list[dict], ts: int, status: str) -> dict[str, Any]:
    swapper = _norm(SWAPPER)
    usdg_in = usdg_out = weth_in = weth_out = 0
    token = ""
    token_in = token_out = 0
    for row in items:
        if not isinstance(row, dict):
            continue
        ingest_token_info(row)
        contract = token_row_address(row)
        frm = _addr_of(row.get("from"))
        to = _addr_of(row.get("to"))
        amt = token_row_value(row)
        if contract == USDG:
            if frm == swapper:
                usdg_out += amt
            if to == swapper:
                usdg_in += amt
        elif contract == WETH:
            if frm == swapper:
                weth_out += amt
            if to == swapper:
                weth_in += amt
        elif contract and contract != NATIVE:
            if to == swapper:
                token = contract
                token_in += amt
            if frm == swapper:
                token = token or contract
                token_out += amt
    return {
        "hash": _norm(hash_),
        "ts": ts,
        "usdg_in": usdg_in,
        "usdg_out": usdg_out,
        "weth_in": weth_in,
        "weth_out": weth_out,
        "token": token,
        "token_in": token_in,
        "token_out": token_out,
        "fee_wei": 0,
        "status": 1 if status_ok(status) else 0,
    }


def tx_summary(hash_: str | None, budget: list[int] | None = None) -> dict[str, Any] | None:
    h = _norm(hash_)
    if not h or h == "0x" + "0" * 64:
        return None
    with _CACHE_LOCK:
        hit = _MEM["txs"].get(h)
        if hit and not tx_row_complete(hit):
            _MEM["txs"].pop(h, None)
            hit = None
    if hit:
        return hit
    if not _try_fresh("try_txs", h, RPC_TX_MISS_TTL):
        return None
    if budget is not None:
        if budget[0] <= 0:
            return None
        budget[0] -= 1
    _mark_try("try_txs", h)
    receipt = _rpc_result("eth_getTransactionReceipt", [h])
    if not isinstance(receipt, dict):
        return None
    row = receipt_to_summary(h, receipt)
    if not tx_row_complete(row):
        return None
    with _CACHE_LOCK:
        _MEM["txs"][h] = row
    _cache_save()
    return row


def pair_rounds(events: list[dict], book_tokens: set[str] | None = None) -> list[dict]:
    """FIFO buy/sell rounds from tape events. Amounts filled later from receipts."""
    held = {_norm(t) for t in (book_tokens or set()) if _norm(t)}
    open_rounds: dict[str, dict] = {}
    closed: list[dict] = []
    used_buy: set[str] = set()
    used_sell: set[str] = set()
    for ev in events:
        dec = ev.get("decision")
        token = _norm(ev.get("token"))
        leader = _norm(ev.get("leader"))
        if not token:
            continue
        key = f"{leader}:{token}"
        if dec == "OurFill":
            buy_hash = _norm(ev.get("our_hash") or ev.get("tx_hash"))
            if buy_hash and buy_hash in used_buy:
                continue
            cur = open_rounds.get(key)
            if cur is None:
                cur = {
                    "leader": leader,
                    "token": token,
                    "buy_hashes": [],
                    "sell_hashes": [],
                    "venue": ev.get("venue"),
                    "entry_delta": ev.get("entry_delta"),
                    "open": True,
                }
                open_rounds[key] = cur
            elif cur.get("entry_delta") is None and ev.get("entry_delta") is not None:
                cur["entry_delta"] = ev.get("entry_delta")
            if buy_hash and buy_hash not in cur["buy_hashes"]:
                cur["buy_hashes"].append(buy_hash)
        elif dec == "OurExit" and key in open_rounds:
            cur = open_rounds[key]
            sell_hash = _norm(ev.get("tx_hash"))
            if sell_hash and sell_hash in used_sell:
                continue
            if sell_hash and sell_hash not in cur["sell_hashes"]:
                cur["sell_hashes"].append(sell_hash)
            cur["open"] = False
            used_buy.update(h for h in cur["buy_hashes"] if h)
            used_sell.update(h for h in cur["sell_hashes"] if h)
            closed.append(cur)
            del open_rounds[key]
    out = closed + list(open_rounds.values())
    for rnd in out:
        if rnd.get("open"):
            if rnd["token"] in held:
                rnd["state"] = "open"
            else:
                rnd["state"] = "orphaned"
                rnd["open"] = False
        else:
            rnd["state"] = "closed"
    return out


def buy_legged(tx: dict | None) -> bool:
    if not tx:
        return False
    return int(tx.get("usdg_out") or 0) > 0 or net_weth(tx)[0] > 0


def sell_legged(tx: dict | None) -> bool:
    if not tx:
        return False
    return int(tx.get("usdg_in") or 0) > 0 or net_weth(tx)[1] > 0


def enrich_rounds(rounds: list[dict]) -> dict[str, Any]:
    now = int(time.time())
    cutoff = now - 86400
    rows = []
    total = 0.0
    day = 0.0
    omitted = 0
    closed_n = 0
    open_n = 0
    orphaned_n = 0
    budget = [24]
    rates = usd_rates()
    for rnd in rounds:
        token = rnd["token"]
        state = rnd.get("state") or ("open" if rnd.get("open") else "closed")
        buy_usdg = sell_usdg = 0
        buy_usd = sell_usd = gas_usd = 0.0
        ts0 = ts1 = 0
        buy_ok = True
        sell_ok = True
        buys = rnd.get("buy_hashes") or []
        sells = rnd.get("sell_hashes") or []
        for h in buys:
            tx = tx_summary(h, budget)
            if not buy_legged(tx):
                buy_ok = False
                continue
            buy_usdg += int(tx.get("usdg_out") or 0)
            legs = tx_to_usd(tx, rates)
            buy_usd += legs["buy_usd"]
            gas_usd += legs["gas_usd"]
            ts0 = ts0 or int(tx.get("ts") or 0)
        if state == "closed":
            if not buys or not sells:
                buy_ok = sell_ok = False
            for h in sells:
                tx = tx_summary(h, budget)
                if not sell_legged(tx):
                    sell_ok = False
                    continue
                sell_usdg += int(tx.get("usdg_in") or 0)
                legs = tx_to_usd(tx, rates)
                sell_usd += legs["sell_usd"]
                gas_usd += legs["gas_usd"]
                ts1 = int(tx.get("ts") or 0) or ts1
        meta = token_meta(token) if token else {"symbol": "?", "name": "?", "decimals": 18}
        pnl = None
        filled = buy_ok and sell_ok and bool(buys) and bool(sells)
        if state == "open":
            open_n += 1
        elif state == "orphaned":
            orphaned_n += 1
        elif state == "closed":
            closed_n += 1
            if filled:
                pnl = sell_usd - buy_usd - gas_usd
                total += pnl
                if (ts1 or ts0) >= cutoff:
                    day += pnl
            else:
                omitted += 1
        else:
            omitted += 1
        cost = buy_usd + gas_usd
        rows.append(
            {
                "leader": rnd.get("leader"),
                "token": token,
                "symbol": meta.get("symbol") or token[:8],
                "name": meta.get("name") or "",
                "gmgn": GMGN + token if token else "",
                "venue": rnd.get("venue"),
                "buy_usdg": buy_usdg,
                "buy_usd": buy_usd,
                "buy_fmt": usd_fmt(buy_usd) if buy_usd else (usdg_fmt(buy_usdg) if buy_usdg else ""),
                "sell_usdg": sell_usdg,
                "sell_usd": sell_usd,
                "sell_fmt": usd_fmt(sell_usd) if sell_usd else (usdg_fmt(sell_usdg) if sell_usdg else ""),
                "gas_usd": gas_usd,
                "gas_fmt": usd_fmt(gas_usd),
                "pnl_usd": pnl,
                "pnl_usdg": None if pnl is None else sell_usdg - buy_usdg,
                "pnl_fmt": usd_fmt(pnl) if pnl is not None else "",
                "pnl_pct": None if pnl is None or cost <= 0 else pnl * 100.0 / cost,
                "pnl_pct_fmt": pct_fmt(None if pnl is None or cost <= 0 else pnl * 100.0 / cost),
                "open": state == "open",
                "state": state,
                "opened_ts": ts0,
                "closed_ts": ts1,
                "entry_delta": rnd.get("entry_delta"),
                "buy_hashes": rnd.get("buy_hashes") or [],
                "sell_hashes": rnd.get("sell_hashes") or [],
            }
        )
    rows.sort(key=lambda r: r.get("opened_ts") or 0, reverse=True)
    return {
        "trades": rows,
        "rates": rates,
        "pnl_total": total,
        "pnl_total_fmt": usd_fmt(total),
        "pnl_24h": day,
        "pnl_24h_fmt": usd_fmt(day),
        "pnl_closed": closed_n,
        "pnl_omitted": omitted,
        "pnl_open": open_n,
        "pnl_orphaned": orphaned_n,
    }


def book_tokens() -> set[str]:
    book = read_json(BOOK, {})
    out = set()
    for pos in book.get("positions") or []:
        token = _norm((pos or {}).get("token") if isinstance(pos, dict) else "")
        if token:
            out.add(token)
    return out


def open_book() -> list[dict]:
    book = read_json(BOOK, {})
    rows = []
    for pos in book.get("positions") or []:
        token = _norm(pos.get("token"))
        if not token:
            continue
        meta = token_meta(token, network=False) if token else {"symbol": "?", "decimals": 18}
        rows.append(
            {
                "token": token,
                "symbol": meta.get("symbol"),
                "name": meta.get("name") or "",
                "gmgn": GMGN + token if token else "",
                "amount": str(pos.get("amount") or "0"),
                "amount_fmt": fmt_units(parse_u256(pos.get("amount")), int(meta.get("decimals") or 18)),
                "leader": _norm(pos.get("leader")),
                "exit_mode": pos.get("exit_mode"),
                "fill_known": pos.get("fill_known"),
                "our_hash": pos.get("our_hash"),
            }
        )
    return rows


def snapshot() -> dict:
    tape = TAIL.view()
    shadow = True
    paused = True
    seen = 0
    if STATE.exists():
        try:
            st = json.loads(STATE.read_text())
            shadow = bool(st.get("shadow", True))
            paused = bool(st.get("paused", True))
            seen = len(st.get("seen") or [])
        except (OSError, json.JSONDecodeError):
            pass
    paused = control_paused(paused)
    patched_copy = control_patched_copy(False)
    alive, pid = proc_status()
    sizes = default_sizes()
    match_on, match_cap = desk_match()
    return {
        "shadow": shadow,
        "paused": paused,
        "patched_copy": patched_copy,
        "proc_alive": alive,
        "pid": pid,
        "seen": seen,
        "tape_rows": tape["tape_rows"],
        "histogram": tape["histogram"],
        "hits": tape["hits"],
        "roster": decorate_roster(load_roster_entries(), occupancy=tape.get("occupancy")),
        "sizes": sizes,
        "sizes_fmt": {
            "usdg": usdg_fmt(parse_u256(sizes["usdg"])),
            "weth": fmt_units(parse_u256(sizes["weth"]), 18),
            "native": fmt_units(parse_u256(sizes["native"]), 18),
        },
        "match_leader": match_on,
        "match_cap_usdg": match_cap,
        "eoa": EOA,
        "swapper": SWAPPER,
    }


PNL_ATTACH = (
    "trades",
    "rates",
    "pnl_total",
    "pnl_total_fmt",
    "pnl_24h",
    "pnl_24h_fmt",
    "pnl_closed",
    "pnl_omitted",
    "pnl_open",
    "pnl_orphaned",
    "tape_pnl",
    "tape_pnl_fmt",
    "tape_24h",
    "tape_24h_fmt",
    "pnl_kind",
    "usdg_pnl",
    "usdg_pnl_fmt",
    "funded_ok",
    "funded_usd",
    "funded_fmt",
    "funded_usdg",
    "funded_usdg_fmt",
    "funded_weth",
    "funded_eth",
)


def publish_pnl(status: str, payload: dict | None) -> None:
    with _CACHE_LOCK:
        _MEM["pnl_status"] = status
        _MEM["pnl"] = dict(payload) if status == "ready" and payload else {}


def published_pnl() -> tuple[str, dict]:
    with _CACHE_LOCK:
        status = str(_MEM.get("pnl_status") or "fetching")
        payload = dict(_MEM.get("pnl") or {})
    if status not in ("fetching", "ready", "failed", "off"):
        status = "fetching"
    return status, payload


def run_pnl_pass() -> str:
    try:
        bals = fetch_balances()
        tape = enrich_rounds(pair_rounds(TAIL.events_copy(), book_tokens()))
        cash = cash_vs_funded(bals, load_funding(), tape.get("rates") or usd_rates())
        payload = dict(tape)
        payload["tape_pnl"] = tape.get("pnl_total") or 0.0
        payload["tape_pnl_fmt"] = tape.get("pnl_total_fmt") or "0"
        payload["tape_24h"] = tape.get("pnl_24h") or 0.0
        payload["tape_24h_fmt"] = tape.get("pnl_24h_fmt") or "0"
        payload.update(cash)
        publish_pnl("ready", payload)
        return "ready"
    except Exception:
        publish_pnl("failed", None)
        return "failed"


def _ingest_loop() -> None:
    while True:
        try:
            added = TAIL.poll()
        except Exception:
            time.sleep(TAPE_INGEST_IDLE)
            continue
        if not added:
            time.sleep(TAPE_INGEST_IDLE)


def start_ingest_worker() -> None:
    threading.Thread(target=_ingest_loop, name="dash-ingest", daemon=True).start()


def _pnl_loop() -> None:
    while True:
        if not TAIL.ingest_caught_up():
            time.sleep(TAPE_INGEST_IDLE)
            continue
        status = run_pnl_pass()
        time.sleep(30.0 if status == "failed" else BS_FUND_TTL)


def start_pnl_worker() -> None:
    threading.Thread(target=_pnl_loop, name="dash-pnl", daemon=True).start()


def desk_payload() -> dict:
    snap = snapshot()
    snap["balances"] = live_balances()
    # Live book.json is hundreds of MB (inventory). Do not parse it on GET.
    snap["positions"] = []
    status, payload = published_pnl()
    snap["pnl_status"] = status
    if status == "ready" and payload:
        snap.update(payload)
        return snap
    for k in PNL_ATTACH:
        snap[k] = None
    snap["trades"] = []
    snap["pnl_status"] = status if status in ("fetching", "failed", "off") else "fetching"
    return snap


def tape_payload() -> dict:
    v = TAIL.view(hist_n=24, hits_n=None)
    recent = v["recent"]
    return {
        "tape_rows": v["tape_rows"],
        "histogram": v["histogram"],
        "recent": recent,
        "hits": v["hits"],
        "roster": roster_tape_rows(recent),
    }


HTML = r"""<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Mirror desk</title>
  <link rel="preconnect" href="https://fonts.googleapis.com">
  <link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
  <link href="https://fonts.googleapis.com/css2?family=IBM+Plex+Mono:wght@400;500&family=Instrument+Serif:ital@0;1&family=Schibsted+Grotesk:wght@400;500;600;700&display=swap" rel="stylesheet">
  <style>
    :root {
      --ink: #0c0d10;
      --panel: #14161c;
      --panel-2: #1b1e26;
      --line: rgba(255,255,255,.08);
      --text: #ece8df;
      --mute: #8b877c;
      --gold: #e3c27a;
      --live: #e24b4b;
      --ok: #6fbf8a;
      --warn: #e3c27a;
      --bad: #e24b4b;
      --chip: #22262f;
    }
    * { box-sizing: border-box; }
    html, body { margin: 0; background: var(--ink); color: var(--text); }
    body {
      font: 15px/1.45 "Schibsted Grotesk", ui-sans-serif, system-ui, sans-serif;
      min-height: 100vh;
    }
    code, .mono { font-family: "IBM Plex Mono", ui-monospace, monospace; font-size: 12px; }
    a { color: var(--gold); text-decoration: none; }
    a:hover { text-decoration: underline; }
    header {
      padding: 22px 28px 10px;
      display: flex; align-items: flex-end; justify-content: space-between; gap: 20px;
      border-bottom: 1px solid var(--line);
    }
    .brand h1 {
      font-family: "Instrument Serif", serif;
      font-size: 34px; font-weight: 400; margin: 0; letter-spacing: -0.03em;
    }
    .brand p { margin: 4px 0 0; color: var(--mute); font-size: 13px; }
    .status { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
    .pill {
      border: 1px solid var(--line); background: var(--chip);
      padding: 5px 10px; border-radius: 999px; font-size: 12px; letter-spacing: .04em;
      text-transform: uppercase;
    }
    .pill.live { color: #fff; background: var(--live); border-color: var(--live); }
    .pill.shadow { color: var(--warn); }
    .pill.armed { color: var(--ok); border-color: rgba(111,191,138,.4); }
    .pill.paused { color: var(--warn); }
    .pill.off { color: var(--mute); }
    .pill.down { color: var(--bad); }
    .btn {
      appearance: none; border: 1px solid var(--line); background: var(--panel-2);
      color: var(--text); padding: 8px 14px; border-radius: 10px; cursor: pointer;
      font: inherit; font-size: 13px;
    }
    .btn:hover { border-color: var(--gold); }
    .btn.primary { background: var(--gold); color: #1a1408; border-color: var(--gold); font-weight: 600; }
    .btn.danger { background: transparent; color: var(--live); border-color: rgba(226,75,75,.4); }
    nav {
      display: flex; gap: 6px; padding: 14px 28px 0;
    }
    nav button {
      background: transparent; border: 0; color: var(--mute); font: inherit;
      padding: 10px 12px; cursor: pointer; border-bottom: 2px solid transparent;
    }
    nav button.on { color: var(--text); border-bottom-color: var(--gold); }
    main { padding: 18px 28px 40px; }
    .page { display: none; }
    .page.on { display: block; }
    .subnav {
      display: flex; gap: 6px; margin: 0 0 12px;
      border-bottom: 1px solid var(--line);
    }
    .subnav button {
      background: transparent; border: 0; color: var(--mute); font: inherit;
      padding: 8px 10px; cursor: pointer; border-bottom: 2px solid transparent;
    }
    .subnav button.on { color: var(--text); border-bottom-color: var(--gold); }
    .kpis { display: grid; grid-template-columns: repeat(4, minmax(0,1fr)); gap: 12px; }
    .idents { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; margin-top: 12px; }
    .idents code {
      display: block; word-break: break-all; font-size: 12px; line-height: 1.45;
      color: var(--text); margin-top: 4px;
    }
    .addr { cursor: pointer; }
    .addr:hover { color: var(--gold); }
    .addr.copied::after { content: " copied"; color: var(--ok); font-size: 11px; }
    .card {
      background: linear-gradient(180deg, var(--panel), #12141a);
      border: 1px solid var(--line); border-radius: 16px; padding: 16px 18px;
    }
    .card h3 { margin: 0 0 6px; color: var(--mute); font-size: 11px; letter-spacing: .12em; text-transform: uppercase; font-weight: 600; }
    .card .num { font-family: "Instrument Serif", serif; font-size: 30px; letter-spacing: -.03em; }
    .card .sub { color: var(--mute); font-size: 12px; margin-top: 6px; }
    .pos { color: var(--ok); }
    .neg { color: var(--bad); }
    td .pct { opacity: .75; font-size: 12px; }
    .grid2 { display: grid; grid-template-columns: 1.4fr .8fr; gap: 12px; margin-top: 12px; }
    #bagsTable { display: none; }
    #bagsTable.show { display: table; }
    table { width: 100%; border-collapse: collapse; }
    th { text-align: left; color: var(--mute); font-size: 11px; letter-spacing: .1em; text-transform: uppercase; font-weight: 600; padding: 8px 8px; border-bottom: 1px solid var(--line); }
    td { padding: 10px 8px; border-bottom: 1px solid var(--line); vertical-align: top; }
    td input.adds { width: 4.2em; padding: 4px 6px; }
    tr:hover td { background: rgba(255,255,255,.02); }
    .token a { font-weight: 600; color: var(--text); word-break: break-word; }
    .token span { display: block; color: var(--mute); font-size: 12px; }
    form.row { display: flex; flex-wrap: wrap; gap: 10px; align-items: end; margin: 0 0 14px; }
    label { display: flex; flex-direction: column; gap: 5px; color: var(--mute); font-size: 12px; }
    input, select {
      background: var(--ink); color: var(--text); border: 1px solid var(--line);
      border-radius: 10px; padding: 9px 10px; font: inherit; min-width: 160px;
    }
    input:focus, select:focus { outline: 1px solid var(--gold); }
    .err { color: var(--bad); min-height: 1.2em; }
    .sub.ok { color: var(--ok); }
    .sub.bad { color: var(--bad); }
    @media (max-width: 980px) {
      .kpis, .grid2, .idents { grid-template-columns: 1fr 1fr; }
      header, main, nav { padding-left: 16px; padding-right: 16px; }
    }
  </style>
</head>
<body>
  <header>
    <div class="brand">
      <h1>Mirror</h1>
      <p>Robinhood L2 desk · one EOA · one swapper</p>
    </div>
    <div class="status">
      <span id="send" class="pill">—</span>
      <span id="master" class="pill">—</span>
      <span id="patched" class="pill">—</span>
      <span id="proc" class="pill">—</span>
      <button id="pauseBtn" class="btn danger" type="button">Pause</button>
      <span id="err" class="err"></span>
    </div>
  </header>
  <nav>
    <button class="on" data-tab="desk">Desk</button>
    <button data-tab="trades">Trades</button>
    <button data-tab="fills">Fills</button>
    <button data-tab="leaders">Leaders</button>
    <button data-tab="tape">Relayer tape</button>
  </nav>
  <main>
    <section id="desk" class="page on">
      <div class="kpis">
        <div class="card"><h3>Portfolio</h3><div id="port" class="num">—</div><div class="sub" id="portSub">cash · detect</div></div>
        <div class="card"><h3>PnL</h3><div id="pnlt" class="num">—</div><div class="sub" id="pnltSub">swapper − deposits</div></div>
        <div class="card"><h3>Funded</h3><div id="funded" class="num">—</div><div class="sub" id="fundedSub">EOA → swapper</div></div>
        <div class="card"><h3>Swapper USDG</h3><div id="usdgBal" class="num">—</div><div class="sub" id="swapCash">cash</div></div>
      </div>
      <div class="idents">
        <div class="card">
          <h3>EOA</h3>
          <code class="mono addr" id="eoaFull" title="copy">—</code>
          <div class="sub" id="eoaBal">—</div>
        </div>
        <div class="card">
          <h3>Swapper</h3>
          <code class="mono addr" id="swFull" title="copy">—</code>
          <div class="sub" id="swapSub">—</div>
        </div>
      </div>
      <div class="grid2">
        <div class="card">
          <h3>Open bags</h3>
          <div class="sub" id="bagsEmpty">bags off</div>
          <table id="bagsTable"><thead><tr><th>Token</th><th>Amount</th><th>Mode</th></tr></thead><tbody id="bags"></tbody></table>
        </div>
        <div class="card">
          <h3>Balances</h3>
          <table>
            <tbody>
              <tr><td>EOA ETH</td><td id="eoaEth">—</td></tr>
              <tr><td>Swapper ETH</td><td id="swEth">—</td></tr>
              <tr><td>Swapper WETH</td><td id="swWeth">—</td></tr>
              <tr><td>Swapper USDG</td><td id="swUsdg">—</td></tr>
              <tr><td>Portfolio</td><td id="portLine">—</td></tr>
              <tr><td>Seen / tape</td><td id="counts">—</td></tr>
            </tbody>
          </table>
        </div>
      </div>
    </section>
    <section id="trades" class="page">
      <div class="card">
        <h3>Rounds</h3>
        <table>
          <thead><tr><th>Token</th><th>Δ</th><th>Bought</th><th>Sold for</th><th>PnL</th><th>State</th></tr></thead>
          <tbody id="tradesBody"></tbody>
        </table>
      </div>
    </section>
    <section id="fills" class="page">
      <div class="card">
        <h3>Fills</h3>
        <table>
          <thead><tr><th>Token</th><th>Leader</th><th>Δ</th><th>Our tx</th></tr></thead>
          <tbody id="fillsBody"></tbody>
        </table>
      </div>
    </section>
    <section id="leaders" class="page">
      <div class="card">
        <h3>Default trade size</h3>
        <form class="row" id="sizeForm">
          <label>Leader <input name="address" placeholder="0x… leader" spellcheck="false" required></label>
          <label>USDG <input name="usdg" inputmode="decimal" placeholder="0.5"></label>
          <label>WETH <input name="weth" inputmode="decimal" placeholder="0.0001"></label>
          <label>ETH <input name="native" inputmode="decimal" placeholder="0.0001"></label>
          <label>Match leader <input type="checkbox" name="match_leader"></label>
          <label>Cap USDG <input name="match_cap_usdg" inputmode="decimal" placeholder="200"></label>
          <label>Cap ETH/WETH <input name="cap_eth" inputmode="decimal" placeholder="0.05"></label>
          <label>Min ETH/WETH <input name="min_eth" inputmode="decimal" placeholder="0.0041"></label>
          <button class="btn primary" type="submit">Save sizes</button>
          <button class="btn" type="button" id="applyAllBtn">Apply to all</button>
        </form>
        <p class="sub" id="sizeHint">Fixed sizes when match is off. On: copy each Exact buy’s funding, capped per buy. Writes the leader address in this form only. Cap ETH/WETH is the copy max in wei (same number for ETH and WETH). Empty keeps last. Min is his ETH/WETH amount_in (first buy and adds). Empty min = off. No USD.</p>
        <p class="sub" id="sizeStatus"></p>
      </div>
      <div class="card" style="margin-top:12px">
        <h3>Add leader</h3>
        <form class="row" id="addForm">
          <label>Address <input name="address" placeholder="0x…" spellcheck="false"></label>
          <label>Name <input name="name" maxlength="48" placeholder="1c66"></label>
          <label>Exit
            <select name="exit_mode" id="exitMode">
              <option value="mirror_proportion">proportion</option>
              <option value="timer">timer</option>
              <option value="mirror_sell">mirror sell</option>
              <option value="packed">packed</option>
              <option value="mirror_or_timer">first sell or clock</option>
            </select>
          </label>
          <label id="holdLabel" style="display:none">Hold (s) <input name="hold" id="holdSecs" inputmode="numeric" placeholder="900"></label>
          <label id="tpLabel" style="display:none">TP bps <input name="tp_bps" id="tpBps" inputmode="numeric" placeholder="3000"></label>
          <label id="slLabel" style="display:none">SL bps <input name="sl_bps" id="slBps" inputmode="numeric" placeholder="5000"></label>
          <label id="sellAfterLabel" style="display:none">Sell after blocks <input name="sell_after_blocks" id="sellAfterBlocks" inputmode="numeric" placeholder="2"></label>
          <span id="tpLadder" style="display:none"><span class="sub">TP profit % / sell %</span> <span id="tpRows"></span> <button type="button" class="btn" id="tpAdd">Add TP</button></span>
          <label>Reentries
            <select name="reentries"><option value="true">on</option><option value="false">off</option></select>
          </label>
          <label>Max adds <input name="max_adds" inputmode="numeric" placeholder="empty = off"></label>
          <button class="btn primary" type="submit">Add</button>
        </form>
        <table>
          <thead><tr><th>Leader</th><th>On</th><th>Mode</th><th>Reentries</th><th>Adds</th><th>Size</th><th>USDG</th><th>WF</th><th>NoWallet</th><th>InFlight</th><th></th></tr></thead>
          <tbody id="leaderBody"></tbody>
        </table>
        <p id="leaderOffWrap" hidden><button type="button" class="btn" id="leaderOffBtn"></button></p>
      </div>
    </section>
    <section id="tape" class="page">
      <div class="card">
        <h3>Relayer tape</h3>
        <div class="subnav" id="tapeSubnav">
          <button type="button" data-tape-sub="roster" class="on">Roster</button>
          <button type="button" data-tape-sub="full">Full</button>
        </div>
        <table>
          <thead><tr><th>Decision</th><th>Δ</th><th>Venue</th><th>Leader</th><th>Token</th><th>Tx</th></tr></thead>
          <tbody id="tapeBody"></tbody>
        </table>
      </div>
    </section>
  </main>
  <script>
    const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({"&":"&amp;","<":"&lt;",">":"&gt;","\"":"&quot;","'":"&#39;"}[c]));
    const short = (s) => !s ? "—" : (s.length > 16 ? s.slice(0, 8) + "…" + s.slice(-4) : s);
    const pnlClass = (n) => n > 0 ? "pos" : n < 0 ? "neg" : "";
    let tab = "desk";
    let lastDesk = null;
    let lastTape = null;
    let tapeSub = "roster";
    let showOff = false;
    document.querySelectorAll("nav button").forEach((b) => b.addEventListener("click", () => {
      tab = b.dataset.tab;
      document.querySelectorAll("nav button").forEach((x) => x.classList.toggle("on", x === b));
      document.querySelectorAll(".page").forEach((p) => p.classList.toggle("on", p.id === tab));
      if (tab === "tape") tickTape();
      if (tab === "fills") tickFills();
    }));
    function copy(t, el) {
      if (!t) return;
      navigator.clipboard.writeText(t);
      if (el) {
        el.classList.add("copied");
        setTimeout(() => el.classList.remove("copied"), 900);
      }
    }
    function leaderCell(r) {
      const label = (r.name || "").trim() || short(r.address);
      return `<div class="token"><span class="leader-name" data-name-addr="${esc(r.address)}" title="rename">${esc(label)}</span><span class="mono addr" onclick="copy('${esc(r.address)}'); pickLeader('${esc(r.address)}')">${esc(short(r.address))}</span></div>`;
    }
    function tokenCell(r) {
      const href = r.gmgn || (r.token ? ("https://gmgn.ai/robinhood/token/" + r.token) : "");
      const stub = (r.token || "").replace(/^0x/i, "").slice(0, 4).toUpperCase();
      const rawName = (r.name || "").trim();
      const rawSym = (r.symbol || "").trim();
      const name = (rawName && rawName.toLowerCase() !== "token" && rawName.toUpperCase() !== stub)
        ? rawName
        : (rawSym && rawSym.toUpperCase() !== stub ? rawSym : short(r.token));
      return `<div class="token"><a href="${esc(href)}" target="_blank" rel="noreferrer" title="${esc(rawSym || rawName)}">${esc(name)}</a><span class="mono addr" title="copy" onclick="copy('${esc(r.token||"")}', this)">${esc(short(r.token))}</span></div>`;
    }
    function renderStatus(s) {
      const send = document.getElementById("send");
      send.textContent = s.shadow ? "SHADOW" : "LIVE";
      send.className = "pill " + (s.shadow ? "shadow" : "live");
      const master = document.getElementById("master");
      master.textContent = s.paused ? "paused" : "armed";
      master.className = "pill " + (s.paused ? "paused" : "armed");
      const patched = document.getElementById("patched");
      patched.textContent = s.patched_copy ? "patched" : "exact only";
      patched.className = "pill " + (s.patched_copy ? "armed" : "off");
      const proc = document.getElementById("proc");
      proc.textContent = s.proc_alive ? ("up " + s.pid) : "down";
      proc.className = "pill " + (s.proc_alive ? "armed" : "down");
      const btn = document.getElementById("pauseBtn");
      btn.textContent = s.paused ? "Resume" : "Pause";
      btn.className = "btn " + (s.paused ? "primary" : "danger");
    }
    function tpRow(addr, profit, sell) {
      const p = profit == null ? "" : profit;
      const s = sell == null ? "" : sell;
      return `<span>+<input data-tp-profit inputmode="decimal" placeholder="50" style="width:4em" value="${esc(p)}">% sell <input data-tp-sell inputmode="decimal" placeholder="25" style="width:4em" value="${esc(s)}">% <button type="button" class="btn" data-tp-del>x</button> </span>`;
    }
    function addTpRow(addr) {
      const box = document.querySelector(`[data-tps="${addr}"]`) || document.getElementById("tpRows");
      if (!box || box.querySelectorAll("[data-tp-profit]").length >= 4) return;
      const btn = box.querySelector("[data-tp-add]");
      const html = tpRow(addr, "", "");
      if (btn) btn.insertAdjacentHTML("beforebegin", html);
      else box.insertAdjacentHTML("beforeend", html);
      const del = box.querySelector("span:last-of-type [data-tp-del]");
      if (del) del.onclick = () => del.parentElement && del.parentElement.remove();
    }
    function readTpBox(box) {
      if (!box) return [];
      const profits = [...box.querySelectorAll("[data-tp-profit]")];
      const sells = [...box.querySelectorAll("[data-tp-sell]")];
      const tps = [];
      for (let i = 0; i < profits.length; i++) {
        const profit = profits[i].value.trim();
        const sell = (sells[i] && sells[i].value || "").trim();
        if (profit === "" && sell === "") continue;
        tps.push({bps: Math.round(Number(profit) * 100), sell_bps: Math.round(Number(sell) * 100)});
      }
      return tps;
    }
    function renderLeaders(s) {
      const roster = s.roster || [];
      const on = roster.filter((r) => r.armed);
      const off = roster.filter((r) => !r.armed);
      const rows = showOff ? on.concat(off) : on;
      const empty = on.length ? "no leaders" : "no armed leaders";
      const modes = [["packed","packed"],["mirror_proportion","proportion"],["timer","timer"],["mirror_sell","mirror sell"],["mirror_or_timer","first sell or clock"]];
      const modeOpts = (cur) => modes.map(([v,l]) => `<option value="${v}"${(cur||"timer")===v?" selected":""}>${l}</option>`).join("");
      document.getElementById("leaderBody").innerHTML = rows.map((r) => {
        const armed = !!r.armed;
        const pill = `<span class="pill ${armed ? "armed" : "off"}">${armed ? "on" : "off"}</span>`;
        const toggle = armed
          ? `<button class="btn" data-enable="0" data-addr="${esc(r.address)}">Disable</button>`
          : `<button class="btn primary" data-enable="1" data-addr="${esc(r.address)}">Enable</button>`;
        const addsVal = r.max_adds == null ? "" : esc(r.max_adds);
        const knobs = [];
        if (r.tp_bps != null && r.tp_bps !== "") knobs.push("tp " + r.tp_bps);
        if (Array.isArray(r.tps) && r.tps.length) knobs.push(r.tps.map((t) => "+" + (t.bps/100) + "%/" + (t.sell_bps/100) + "%").join(" "));
        if (r.sl_bps != null && r.sl_bps !== "") knobs.push("sl " + r.sl_bps);
        if (r.sell_after_blocks != null && r.sell_after_blocks !== "") knobs.push("n+" + r.sell_after_blocks);
        const knobHtml = knobs.length ? ` <span class="pct">${knobs.join(" · ")}</span>` : "";
        const showTp = (r.exit_mode || "") === "mirror_proportion" ? "" : "display:none";
        const tpRows = (Array.isArray(r.tps) ? r.tps : []).map((t) => tpRow(r.address, t.bps/100, t.sell_bps/100)).join("");
        return `<tr><td>${leaderCell(r)}</td><td>${pill}</td><td><select data-mode="${esc(r.address)}">${modeOpts(r.exit_mode)}</select>${knobHtml}<div data-tps="${esc(r.address)}" style="${showTp}">${tpRows}<button type="button" class="btn" data-tp-add="${esc(r.address)}">Add TP</button></div></td><td>${r.reentries ? "on" : "off"}</td><td><input class="adds" inputmode="numeric" data-max-adds="${esc(r.address)}" placeholder="off" value="${addsVal}"></td><td>${esc(r.size_fmt || "off")}</td><td>${esc(r.usdg_fmt || "—")}</td><td>${esc(r.would_fire ?? 0)}</td><td>${esc(r.no_wallet ?? 0)}</td><td>${esc(r.in_flight ?? 0)}</td><td><button class="btn" data-patch="${esc(r.address)}">Save</button> ${toggle} <button class="btn" data-rm="${esc(r.address)}">Remove</button></td></tr>`;
      }).join("") || `<tr><td colspan="11">${empty}</td></tr>`;
      const wrap = document.getElementById("leaderOffWrap");
      const btn = document.getElementById("leaderOffBtn");
      if (off.length === 0) {
        wrap.hidden = true;
      } else {
        wrap.hidden = false;
        btn.textContent = showOff ? "Hide off" : `Show ${off.length} off`;
      }
      document.querySelectorAll("[data-rm]").forEach((b) => b.onclick = () => removeLeader(b.dataset.rm));
      document.querySelectorAll("[data-patch]").forEach((b) => b.onclick = () => patchLeader(b.dataset.patch));
      document.querySelectorAll("[data-enable]").forEach((b) => b.onclick = () => setLeaderArmed(b.dataset.addr, b.dataset.enable === "1"));
      document.querySelectorAll("[data-mode]").forEach((sel) => sel.onchange = () => {
        const box = document.querySelector(`[data-tps="${sel.dataset.mode}"]`);
        if (box) box.style.display = sel.value === "mirror_proportion" ? "" : "none";
      });
      document.querySelectorAll("[data-tp-add]").forEach((b) => b.onclick = () => addTpRow(b.dataset.tpAdd));
      document.querySelectorAll("[data-tp-del]").forEach((b) => b.onclick = () => b.parentElement && b.parentElement.remove());
      document.querySelectorAll(".leader-name").forEach((el) => el.onclick = () => startRename(el));
    }
    document.getElementById("leaderOffBtn").onclick = () => {
      showOff = !showOff;
      if (lastDesk) renderLeaders(lastDesk);
    };
    function renderDesk(s) {
      lastDesk = s;
      renderStatus(s);
      const setPnl = (id, fmt, raw) => {
        const el = document.getElementById(id);
        if (raw == null || fmt === "" || fmt == null) {
          el.textContent = "—";
          el.className = "num";
          return;
        }
        el.textContent = (raw > 0 ? "+" : "") + (fmt || "0") + " USD";
        el.className = "num " + pnlClass(raw || 0);
      };
      const note = document.getElementById("pnltSub");
      const fundedEl = document.getElementById("funded");
      const fundedSub = document.getElementById("fundedSub");
      const pnlNote = s.pnl_status === "off" ? "PnL off"
        : s.pnl_status === "failed" ? "PnL fetch failed — retrying"
        : "fetching PnL";
      if (s.pnl_status === "fetching" || s.pnl_status === "failed" || s.pnl_status === "off") {
        setPnl("pnlt", "", null);
        if (note) note.textContent = pnlNote;
        if (fundedEl) { fundedEl.textContent = "—"; fundedEl.className = "num"; }
        if (fundedSub) fundedSub.textContent = pnlNote;
        document.getElementById("tradesBody").innerHTML = `<tr><td colspan="6">${pnlNote}</td></tr>`;
      } else {
        setPnl("pnlt", s.pnl_total_fmt, s.pnl_total);
        if (note) {
          if (s.pnl_kind === "cash") {
            const bits = [];
            if (s.usdg_pnl_fmt) {
              const u = Number(s.usdg_pnl);
              bits.push((u > 0 ? "+" : "") + s.usdg_pnl_fmt + " USDG");
            }
            bits.push("swapper");
            if (s.pnl_orphaned) bits.push(s.pnl_orphaned + " off-book");
            if (s.pnl_open) bits.push(s.pnl_open + " open");
            note.textContent = bits.join(" · ");
          } else {
            note.textContent = "indexing deposits";
          }
        }
        if (fundedEl) {
          fundedEl.textContent = s.funded_fmt ? ("$" + s.funded_fmt) : "—";
          fundedEl.className = "num";
        }
        if (fundedSub) {
          fundedSub.textContent = s.funded_ok
            ? ("EOA → swapper · " + (s.funded_usdg_fmt || "0") + " USDG")
            : "indexing deposits";
        }
        document.getElementById("tradesBody").innerHTML = (s.trades || []).map((r) => {
          const stRaw = r.state || (r.open ? "open" : "closed");
          const st = ({orphaned: "off-book", unindexed: "indexing"}[stRaw] || stRaw);
          const pnlRaw = r.pnl_usd;
          const pnl = r.pnl_fmt === ""
            ? (stRaw === "closed" ? "pending" : "—")
            : ((pnlRaw>0?"+":"") + r.pnl_fmt);
          const pct = r.pnl_pct_fmt ? ` <span class="pct">${esc(r.pnl_pct_fmt)}</span>` : "";
          const gas = r.gas_usd ? ` <span class="pct">gas ${esc(r.gas_fmt)}</span>` : "";
          const buy = r.buy_fmt ? ("$" + esc(r.buy_fmt)) : "—";
          const sell = r.sell_fmt ? ("$" + esc(r.sell_fmt)) : "—";
          return `<tr><td>${tokenCell(r)}</td><td class="mono">${r.entry_delta == null ? "—" : esc(r.entry_delta)}</td><td>${buy}</td><td>${sell}</td><td class="${pnlClass(pnlRaw||0)}">${pnl}${pct}${gas}</td><td>${esc(st)}</td></tr>`;
        }).join("") || `<tr><td colspan="6">no rounds yet</td></tr>`;
      }
      const b = s.balances || {};
      document.getElementById("port").textContent = "$" + (b.portfolio_fmt || "—");
      const src = b.source || "";
      const age = b.age_fmt || "";
      let portSub = "cash (USDG + WETH + ETH)";
      if (src === "detect") portSub = "detect · " + age;
      else if (src === "detect-stale") portSub = "detect stale · " + age;
      else if (src === "blockscout") portSub = "explorer · can lag hours";
      const bagsN = (s.positions || []).length;
      if (bagsN) portSub += " · " + bagsN + " bag" + (bagsN===1?"":"s") + " unpriced";
      document.getElementById("portSub").textContent = portSub;
      document.getElementById("usdgBal").textContent = (b.usdg_fmt || "—");
      document.getElementById("swapCash").textContent = b.usdg_usd_fmt ? (`$${b.usdg_usd_fmt}`) : "cash";
      const eoaFull = document.getElementById("eoaFull");
      const swFull = document.getElementById("swFull");
      eoaFull.textContent = s.eoa || "—";
      swFull.textContent = s.swapper || "—";
      eoaFull.onclick = () => copy(s.eoa, eoaFull);
      swFull.onclick = () => copy(s.swapper, swFull);
      document.getElementById("eoaBal").textContent = (b.eoa_eth_fmt || "—") + " ETH" + (b.eoa_usd_fmt ? ` · $${b.eoa_usd_fmt}` : "");
      document.getElementById("swapSub").textContent = (b.weth_fmt || "—") + " WETH" + (b.weth_usd_fmt ? ` · $${b.weth_usd_fmt}` : "");
      document.getElementById("eoaEth").textContent = (b.eoa_eth_fmt || "—") + " ETH" + (b.eoa_usd_fmt ? ` · $${b.eoa_usd_fmt}` : "");
      document.getElementById("swEth").textContent = (b.swapper_eth_fmt || "—") + " ETH" + (b.swapper_eth_usd_fmt ? ` · $${b.swapper_eth_usd_fmt}` : "");
      document.getElementById("swWeth").textContent = (b.weth_fmt || "—") + (b.weth_usd_fmt ? ` · $${b.weth_usd_fmt}` : "");
      document.getElementById("swUsdg").textContent = (b.usdg_fmt || "—") + (b.usdg_usd_fmt ? ` · $${b.usdg_usd_fmt}` : "");
      document.getElementById("portLine").textContent = b.portfolio_fmt ? (`$${b.portfolio_fmt}`) : "—";
      document.getElementById("counts").textContent = (s.seen ?? "—") + " / " + (s.tape_rows ?? "—");
      const bags = (s.positions || []);
      document.getElementById("bags").innerHTML = bags.map((p) =>
        `<tr><td>${tokenCell(p)}</td><td>${esc(p.amount_fmt)}</td><td>${esc(p.exit_mode||"")}</td></tr>`
      ).join("");
      document.getElementById("bagsEmpty").hidden = bags.length > 0;
      document.getElementById("bagsTable").classList.toggle("show", bags.length > 0);
      const sf = document.getElementById("sizeForm");
      if (s.sizes_fmt) {
        sf.usdg.value = s.sizes_fmt.usdg;
        sf.weth.value = s.sizes_fmt.weth;
        sf.native.value = s.sizes_fmt.native;
      }
      sf.match_leader.checked = !!s.match_leader;
      sf.match_cap_usdg.value = s.match_cap_usdg || "";
      const addr = (sf.address.value || "").toLowerCase();
      const row = (s.roster || []).find((r) => (r.address || "").toLowerCase() === addr) || (s.roster || [])[0];
      sf.min_eth.value = row && row.min_leader_wei && row.min_leader_wei !== "0"
        ? (row.min_fmt || "") : "";
      sf.cap_eth.value = row && row.cap_eth_fmt ? row.cap_eth_fmt : "";
      renderLeaders(s);
    }
    document.querySelectorAll("[data-tape-sub]").forEach((b) => b.addEventListener("click", () => {
      tapeSub = b.dataset.tapeSub;
      document.querySelectorAll("[data-tape-sub]").forEach((x) => x.classList.toggle("on", x === b));
      if (lastTape) renderTape(lastTape);
    }));
    function renderTape(t) {
      lastTape = t;
      const names = {};
      for (const row of (lastDesk && lastDesk.trades) || []) {
        if (row.token) names[row.token.toLowerCase()] = row;
      }
      const leaderNames = {};
      for (const row of (lastDesk && lastDesk.roster) || []) {
        if (row.address && row.name) leaderNames[String(row.address).toLowerCase()] = row.name;
      }
      const rows = tapeSub === "roster" ? (t.roster || []) : (t.recent || []);
      const empty = tapeSub === "roster" ? "no roster rows" : "empty";
      document.getElementById("tapeBody").innerHTML = rows.map((r) => {
        const meta = names[(r.token || "").toLowerCase()] || r;
        const label = (meta.name && meta.name !== "token") ? meta.name : (meta.symbol || short(r.token));
        const leaderLabel = leaderNames[(r.leader || "").toLowerCase()] || short(r.leader);
        // Skip rows: venue reason, then why PatchedCopy declined. WouldFire with
        // our_hash: we signed; without: detect-only, nothing on chain is ours.
        const why = [];
        if (r.unadapted_reason) why.push(esc(r.unadapted_reason));
        if (r.patched_skip) why.push("patched: " + esc(r.patched_skip));
        const decision = esc(r.decision) + (why.length ? ` <span class="pct">${why.join(" · ")}</span>` : "");
        const tx = `<span class="mono addr" onclick="copy('${esc(r.tx_hash||"")}')">${esc(short(r.tx_hash))}</span>`
          + (r.our_hash ? `<br><span class="mono addr pct" onclick="copy('${esc(r.our_hash)}')">ours ${esc(short(r.our_hash))}</span>`
             : (r.decision === "WouldFire" ? ` <span class="pct">not sent</span>` : ""));
        return `<tr><td>${decision}</td><td>${r.entry_delta == null ? "—" : esc(r.entry_delta)}</td><td>${esc(r.venue||"")}</td><td class="mono">${esc(leaderLabel)}</td><td>${r.token ? `<a href="https://gmgn.ai/robinhood/token/${esc(r.token)}" target="_blank" rel="noreferrer">${esc(label)}</a>` : "—"}</td><td>${tx}</td></tr>`;
      }).join("") || `<tr><td colspan="6">${empty}</td></tr>`;
    }
    async function tickDesk() {
      try {
        const s = await (await fetch("/api/desk")).json();
        document.getElementById("err").textContent = "";
        renderDesk(s);
      } catch (e) {
        document.getElementById("err").textContent = "desk poll failed";
      }
    }
    function renderFills(t) {
      const rows = (t && t.fills) || [];
      document.getElementById("fillsBody").innerHTML = rows.map((r) => {
        const leaderLabel = (r.name || "").trim() || short(r.leader);
        const h = r.our_hash || "";
        const href = h ? ("https://robin.etherscan.io/tx/" + h) : "";
        const tok = tokenCell({token: r.token, name: r.token_name, symbol: r.symbol, gmgn: r.gmgn});
        const tx = href
          ? `<a class="mono addr" href="${esc(href)}" target="_blank" rel="noreferrer" onclick="copy('${esc(h)}')">${esc(short(h))}</a>`
          : "—";
        return `<tr><td>${tok}</td><td class="mono">${esc(leaderLabel)}</td><td>${r.entry_delta == null ? "—" : esc(r.entry_delta)}</td><td>${tx}</td></tr>`;
      }).join("") || `<tr><td colspan="4">no fills yet</td></tr>`;
    }
    async function tickTape() {
      try {
        renderTape(await (await fetch("/api/tape")).json());
      } catch (e) {}
    }
    async function tickFills() {
      try {
        renderFills(await (await fetch("/api/fills")).json());
      } catch (e) {}
    }
    async function tickLite() {
      try {
        const s = await (await fetch("/api/status")).json();
        renderStatus(s);
        if (lastDesk) {
          lastDesk.paused = s.paused; lastDesk.shadow = s.shadow;
          lastDesk.patched_copy = s.patched_copy;
          lastDesk.proc_alive = s.proc_alive; lastDesk.pid = s.pid;
        }
      } catch (e) {}
    }
    document.getElementById("pauseBtn").onclick = async () => {
      const want = lastDesk ? !lastDesk.paused : true;
      await fetch("/api/pause", {method:"POST", headers:{"Content-Type":"application/json"}, body: JSON.stringify({paused: want})});
      tickDesk();
    };
    function setSizeStatus(text, kind) {
      const el = document.getElementById("sizeStatus");
      el.textContent = text;
      el.className = "sub" + (kind ? " " + kind : "");
    }
    function sizeBody(f, applyAll) {
      const body = {
        usdg: f.usdg.value, weth: f.weth.value, native: f.native.value,
        match_leader: f.match_leader.checked, match_cap_usdg: f.match_cap_usdg.value,
        cap_eth: f.cap_eth.value, min_eth: f.min_eth.value
      };
      if (applyAll) body.apply_all = true;
      else body.address = f.address.value;
      return body;
    }
    document.getElementById("sizeForm").onsubmit = async (e) => {
      e.preventDefault();
      const f = e.target;
      const btn = f.querySelector("button[type=submit]");
      btn.disabled = true;
      setSizeStatus("saving…", "");
      try {
        const r = await fetch("/api/sizes", {method:"POST", headers:{"Content-Type":"application/json"}, body: JSON.stringify(sizeBody(f, false))});
        if (!r.ok) {
          setSizeStatus((await r.text()).trim() || "save failed", "bad");
          document.getElementById("err").textContent = "";
          return;
        }
        const cap = f.match_leader.checked ? String(f.match_cap_usdg.value || "").trim() : "";
        setSizeStatus(cap ? ("saved · cap " + cap) : "saved", "ok");
        document.getElementById("err").textContent = "";
        tickDesk();
      } catch (err) {
        setSizeStatus(String(err || "save failed"), "bad");
      } finally {
        btn.disabled = false;
      }
    };
    document.getElementById("applyAllBtn").onclick = async () => {
      const f = document.getElementById("sizeForm");
      const btn = document.getElementById("applyAllBtn");
      btn.disabled = true;
      setSizeStatus("saving…", "");
      try {
        const r = await fetch("/api/sizes", {method:"POST", headers:{"Content-Type":"application/json"}, body: JSON.stringify({
          apply_all: true,
          usdg: f.usdg.value, weth: f.weth.value, native: f.native.value,
          match_leader: f.match_leader.checked, match_cap_usdg: f.match_cap_usdg.value,
          cap_eth: f.cap_eth.value, min_eth: f.min_eth.value
        })});
        if (!r.ok) {
          setSizeStatus((await r.text()).trim() || "save failed", "bad");
          return;
        }
        const j = await r.json();
        setSizeStatus("applied to " + (j.applied ?? 0) + " leaders", "ok");
        tickDesk();
      } catch (err) {
        setSizeStatus(String(err || "save failed"), "bad");
      } finally {
        btn.disabled = false;
      }
    };
    document.getElementById("sizeForm").addEventListener("input", () => {
      const el = document.getElementById("sizeStatus");
      if (el && el.textContent.startsWith("saved")) setSizeStatus("", "");
    });
    document.getElementById("addForm").onsubmit = async (e) => {
      e.preventDefault();
      const f = e.target;
      const mode = f.exit_mode.value;
      const sendHold = mode === "timer" || mode === "mirror_or_timer";
      const r = await fetch("/api/leaders", {method:"POST", headers:{"Content-Type":"application/json"}, body: JSON.stringify({
        address: f.address.value, name: f.name.value, exit_mode: mode, reentries: f.reentries.value === "true",
        max_adds: f.max_adds.value,
        hold: sendHold && f.hold && f.hold.value !== "" ? Number(f.hold.value) : undefined,
        tp_bps: mode === "mirror_or_timer" && f.tp_bps && f.tp_bps.value !== "" ? Number(f.tp_bps.value) : undefined,
        tps: mode === "mirror_proportion" ? readTpBox(document.getElementById("tpRows")) : undefined,
        sl_bps: mode === "mirror_or_timer" && f.sl_bps && f.sl_bps.value !== "" ? Number(f.sl_bps.value) : undefined,
        sell_after_blocks: mode === "packed" && f.sell_after_blocks && f.sell_after_blocks.value !== "" ? Number(f.sell_after_blocks.value) : undefined
      })});
      if (!r.ok) { document.getElementById("err").textContent = await r.text(); return; }
      f.address.value = "";
      if (f.name) f.name.value = "";
      if (f.hold) f.hold.value = "";
      if (f.tp_bps) f.tp_bps.value = "";
      if (f.sl_bps) f.sl_bps.value = "";
      if (f.sell_after_blocks) f.sell_after_blocks.value = "";
      const rows = document.getElementById("tpRows");
      if (rows) rows.innerHTML = "";
      tickDesk();
    };
    async function saveLeaderName(address, name) {
      const r = await fetch("/api/leaders", {method:"POST", headers:{"Content-Type":"application/json"}, body: JSON.stringify({
        patch: true, address, name
      })});
      if (!r.ok) { document.getElementById("err").textContent = await r.text(); return; }
      document.getElementById("err").textContent = "";
      tickDesk();
    }
    function startRename(el) {
      const addr = el.dataset.nameAddr;
      if (!addr || el.dataset.editing) return;
      el.dataset.editing = "1";
      const cur = el.textContent || "";
      const input = document.createElement("input");
      input.maxLength = 48;
      input.value = cur;
      input.style.minWidth = "8em";
      el.replaceWith(input);
      input.focus();
      input.select();
      let done = false;
      const finish = () => {
        if (done) return;
        done = true;
        saveLeaderName(addr, input.value);
      };
      input.onkeydown = (ev) => { if (ev.key === "Enter") { ev.preventDefault(); input.blur(); } };
      input.onblur = finish;
    }
    function pickLeader(address) {
      const f = document.getElementById("sizeForm");
      if (f && f.address) f.address.value = address;
      if (f && lastDesk) {
        const row = (lastDesk.roster || []).find((r) => (r.address || "").toLowerCase() === String(address).toLowerCase());
        if (f.min_eth) f.min_eth.value = row && row.min_fmt ? row.min_fmt : "";
        if (f.cap_eth) f.cap_eth.value = row && row.cap_eth_fmt ? row.cap_eth_fmt : "";
      }
    }
    async function removeLeader(address) {
      await fetch("/api/leaders", {method:"POST", headers:{"Content-Type":"application/json"}, body: JSON.stringify({remove: address})});
      tickDesk();
    }
    async function patchLeader(address) {
      const sel = document.querySelector(`[data-mode="${address}"]`);
      const maxAdds = document.querySelector(`[data-max-adds="${address}"]`);
      const body = {
        patch: true, address, exit_mode: sel ? sel.value : undefined,
        max_adds: maxAdds ? maxAdds.value : undefined
      };
      if (sel && sel.value === "mirror_proportion") {
        body.tps = readTpBox(document.querySelector(`[data-tps="${address}"]`));
      } else if (sel) {
        body.tps = [];
      }
      const r = await fetch("/api/leaders", {method:"POST", headers:{"Content-Type":"application/json"}, body: JSON.stringify(body)});
      if (!r.ok) { document.getElementById("err").textContent = await r.text(); return; }
      document.getElementById("err").textContent = "";
      tickDesk();
    }
    async function setLeaderArmed(address, armed) {
      const sel = document.querySelector(`[data-mode="${address}"]`);
      const body = { patch: true, address, exit_mode: sel ? sel.value : undefined };
      if (armed) body.arm = true; else body.disarm = true;
      const r = await fetch("/api/leaders", {method:"POST", headers:{"Content-Type":"application/json"}, body: JSON.stringify(body)});
      if (!r.ok) { document.getElementById("err").textContent = await r.text(); return; }
      document.getElementById("err").textContent = "";
      tickDesk();
    }
    function toggleHoldLabel() {
      const mode = document.getElementById("exitMode");
      const label = document.getElementById("holdLabel");
      const hold = document.getElementById("holdSecs");
      const tp = document.getElementById("tpLabel");
      const sl = document.getElementById("slLabel");
      const sab = document.getElementById("sellAfterLabel");
      const ladder = document.getElementById("tpLadder");
      if (!mode || !label) return;
      const mot = mode.value === "mirror_or_timer";
      const showHold = mode.value === "timer" || mot;
      label.style.display = showHold ? "" : "none";
      if (tp) tp.style.display = mot ? "" : "none";
      if (sl) sl.style.display = mot ? "" : "none";
      if (sab) sab.style.display = mode.value === "packed" ? "" : "none";
      if (ladder) ladder.style.display = mode.value === "mirror_proportion" ? "" : "none";
      if (hold) hold.placeholder = mot ? "900" : "24";
    }
    const tpAdd = document.getElementById("tpAdd");
    if (tpAdd) tpAdd.onclick = () => addTpRow("");
    const exitMode = document.getElementById("exitMode");
    if (exitMode) exitMode.addEventListener("change", toggleHoldLabel);
    toggleHoldLabel();
    tickDesk();
    setInterval(tickLite, 2000);
    setInterval(() => { if (tab === "desk" || tab === "trades" || tab === "leaders") tickDesk(); if (tab === "tape") tickTape(); if (tab === "fills") tickFills(); }, 8000);
  </script>
</body>
</html>
"""


def _human_to_raw(value: str, decimals: int) -> str:
    s = str(value).strip().replace(",", "")
    if not s:
        raise ValueError("empty size")
    if s.startswith("0x"):
        return str(parse_u256(s))
    if "." in s:
        whole, frac = s.split(".", 1)
        frac = (frac + "0" * decimals)[:decimals]
        return str(int(whole or "0") * (10**decimals) + int(frac or "0"))
    n = int(s)
    # bare 0.5-style humans come with a dot; integers < 1e6 for USDG are treated as raw
    # if the caller passed 0.5 we already branched. A value like 500000 is raw units.
    return str(n)


def parse_wei18(raw: str) -> str:
    raw = str(raw or "").strip()
    if not raw:
        return "0"
    return _human_to_raw(raw, 18) if "." in raw else (
        str(parse_u256(raw) * 10**18) if parse_u256(raw) < 10**6 else _human_to_raw(raw, 18)
    )


def parse_min_eth(body: dict) -> str:
    raw = str(body.get("min_eth") if "min_eth" in body else body.get("min_leader_wei") or "").strip()
    if not raw:
        return "0"
    return parse_wei18(raw)


def parse_cap_eth(body: dict) -> str | None:
    if "cap_eth" not in body:
        return None
    raw = str(body.get("cap_eth") or "").strip()
    if not raw:
        return None
    return parse_wei18(raw)


def apply_human_sizes(body: dict) -> dict[str, str]:
    sizes = default_sizes()
    if "usdg" in body and str(body.get("usdg") or "").strip():
        raw = _human_to_raw(str(body["usdg"]), 6)
        # 0.5 typed as 0.5 → 500000; 500000 stays 500000; 0.5 without dot already raw
        if "." in str(body["usdg"]):
            sizes["usdg"] = raw
        elif parse_u256(body["usdg"]) <= 1000:
            sizes["usdg"] = str(parse_u256(body["usdg"]) * 10**6)
        else:
            sizes["usdg"] = raw
    if "weth" in body and str(body.get("weth") or "").strip():
        v = str(body["weth"])
        sizes["weth"] = _human_to_raw(v, 18) if "." in v else (
            str(parse_u256(v) * 10**18) if parse_u256(v) < 10**6 else _human_to_raw(v, 18)
        )
    if "native" in body and str(body.get("native") or "").strip():
        v = str(body["native"])
        sizes["native"] = _human_to_raw(v, 18) if "." in v else (
            str(parse_u256(v) * 10**18) if parse_u256(v) < 10**6 else _human_to_raw(v, 18)
        )
    return sizes


def patch_leader(body: dict) -> list[dict]:
    addr = str(body.get("address") or "").strip()
    if not valid_addr(addr):
        raise ValueError("invalid leader address")
    mode = body.get("exit_mode")
    if mode is not None and mode not in ("timer", "mirror_sell", "mirror_proportion", "packed", "mirror_or_timer"):
        raise ValueError("invalid exit_mode")
    entries = load_roster_entries()
    found = False
    for e in entries:
        if _norm(e.get("address")) != _norm(addr):
            continue
        found = True
        if mode is not None:
            e["exit_mode"] = mode
        if "reentries" in body:
            e["reentries"] = bool(body.get("reentries"))
        if "max_adds" in body:
            e["max_adds"] = parse_max_adds(body)
        if "name" in body:
            named = parse_leader_name(body)
            if named:
                e["name"] = named
            else:
                e.pop("name", None)
        if body.get("disarm"):
            if leader_armed(e):
                e["last_size_by_asset"] = dict(e.get("size_by_asset") or {})
                e["last_match_cap_by_asset"] = dict(e.get("match_cap_by_asset") or {})
                e["last_match_leader"] = bool(e.get("match_leader"))
            e["size_by_asset"] = {}
            e["match_cap_by_asset"] = {}
        elif body.get("arm"):
            last = e.get("last_size_by_asset") or {}
            if last and any(_size_positive(v) for v in last.values()):
                e["size_by_asset"] = dict(last)
                if "last_match_cap_by_asset" in e:
                    e["match_cap_by_asset"] = dict(e.get("last_match_cap_by_asset") or {})
                if "last_match_leader" in e:
                    e["match_leader"] = bool(e.get("last_match_leader"))
            elif not leader_armed(e):
                raise ValueError("no saved sizes — set sizes first")
        effective = str(e.get("exit_mode") or "")
        if "tps" in body or (mode is not None and mode != "mirror_proportion"):
            if effective != "mirror_proportion":
                e.pop("tps", None)
            else:
                tps = parse_tps(body.get("tps") or [])
                if tps:
                    e["tps"] = tps
                else:
                    e.pop("tps", None)
    if not found:
        raise ValueError("leader not on roster")
    write_roster(entries)
    return entries


def upsert_leader(body: dict) -> list[dict]:
    if body.get("remove"):
        addr = str(body["remove"]).strip()
        if not valid_addr(addr):
            raise ValueError("invalid address")
        entries = [e for e in load_roster_entries() if _norm(e.get("address")) != _norm(addr)]
        write_roster(entries)
        return entries
    if body.get("patch") or "disarm" in body or body.get("arm"):
        return patch_leader(body)
    entry = validate_leader(body)
    entries = load_roster_entries()
    out = []
    found = False
    for e in entries:
        if _norm(e.get("address")) == _norm(entry["address"]):
            if "min_leader_wei" not in body and "min_eth" not in body:
                entry.pop("min_leader_wei", None)
            if "hold" not in entry:
                e.pop("hold", None)
            if "tp_bps" not in entry:
                e.pop("tp_bps", None)
            if "tps" not in entry:
                e.pop("tps", None)
            if "sl_bps" not in entry:
                e.pop("sl_bps", None)
            if "sell_after_blocks" not in entry:
                e.pop("sell_after_blocks", None)
            e.update(entry)
            out.append(e)
            found = True
        else:
            out.append(e)
    if not found:
        out.append(entry)
    write_roster(out)
    return out


def save_sizes(body: dict) -> dict:
    apply_all = bool(body.get("apply_all"))
    addr = str(body.get("address") or "").strip()
    if not apply_all and not valid_addr(addr):
        raise ValueError("invalid leader address")
    sizes = apply_human_sizes(body)
    min_wei = parse_min_eth(body)
    match_on = bool(body.get("match_leader"))
    desk = read_json(DESK, {})
    if not isinstance(desk, dict):
        desk = {}
    last_cap = str(body.get("match_cap_usdg") or desk.get("match_cap_usdg") or "").strip()
    caps: dict[str, str] | None = None
    if match_on:
        human = str(body.get("match_cap_usdg") or "").strip() or last_cap
        if not human:
            raise ValueError("match cap required")
        caps = {"usdg": apply_human_sizes({"usdg": human})["usdg"]}
        last_cap = human
    eth_wei = parse_cap_eth(body)
    if eth_wei is not None:
        if caps is None:
            caps = {}
        caps["weth"] = eth_wei
        caps["native"] = eth_wei
    desk.update(sizes)
    desk["match_leader"] = match_on
    if last_cap:
        desk["match_cap_usdg"] = last_cap
    atomic_write(DESK, json.dumps(desk, indent=2) + "\n")
    entries = []
    found = False
    applied = 0
    for e in load_roster_entries():
        row = dict(e)
        hit = apply_all or _norm(row.get("address")) == _norm(addr)
        if hit:
            found = True
            applied += 1
            if apply_all and not leader_armed(row):
                row["last_size_by_asset"] = _asset_map(row.get("last_size_by_asset") or {}, sizes)
                row["last_match_leader"] = match_on
                if caps is not None:
                    tmp = {"match_cap_by_asset": dict(row.get("last_match_cap_by_asset") or {})}
                    apply_match_caps_to_entry(tmp, caps)
                    row["last_match_cap_by_asset"] = tmp["match_cap_by_asset"]
                row["min_leader_wei"] = min_wei
            else:
                row = apply_sizes_to_entry(row, sizes)
                row["match_leader"] = match_on
                row["min_leader_wei"] = min_wei
                if caps is not None:
                    apply_match_caps_to_entry(row, caps)
        entries.append(row)
    if not apply_all and not found:
        raise ValueError("leader not on roster")
    write_roster(entries)
    out = dict(sizes)
    if apply_all:
        out["applied"] = applied
    return out


class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt: str, *args) -> None:
        return

    def _send(self, code: int, body: bytes, ctype: str) -> None:
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def _read_json(self) -> dict:
        ln = int(self.headers.get("Content-Length") or 0)
        if ln <= 0 or ln > 65536:
            raise ValueError("bad body")
        raw = self.rfile.read(ln)
        obj = json.loads(raw.decode())
        if not isinstance(obj, dict):
            raise ValueError("object required")
        return obj

    def do_GET(self) -> None:
        if self.path in ("/", "/index.html"):
            self._send(200, HTML.encode(), "text/html; charset=utf-8")
            return
        if self.path == "/api/status":
            self._send(200, json.dumps(snapshot()).encode(), "application/json")
            return
        if self.path == "/api/desk":
            self._send(200, json.dumps(desk_payload()).encode(), "application/json")
            return
        if self.path == "/api/tape":
            self._send(200, json.dumps(tape_payload()).encode(), "application/json")
            return
        if self.path == "/api/fills":
            self._send(200, json.dumps(fills_payload()).encode(), "application/json")
            return
        self._send(404, b"not found\n", "text/plain")

    def do_POST(self) -> None:
        try:
            body = self._read_json()
        except (ValueError, json.JSONDecodeError):
            self._send(400, b"bad json\n", "text/plain")
            return
        try:
            if self.path == "/api/pause":
                write_control(bool(body.get("paused")))
                self._send(200, json.dumps({"paused": bool(body.get("paused"))}).encode(), "application/json")
                return
            if self.path == "/api/patched-copy":
                write_patched_copy(False)
                self._send(200, json.dumps({"patched_copy": False}).encode(), "application/json")
                return
            if self.path == "/api/leaders":
                entries = upsert_leader(body)
                self._send(200, json.dumps(entries).encode(), "application/json")
                return
            if self.path == "/api/sizes":
                sizes = save_sizes(body)
                self._send(200, json.dumps(sizes).encode(), "application/json")
                return
        except ValueError as e:
            self._send(400, (str(e) + "\n").encode(), "text/plain")
            return
        self._send(404, b"not found\n", "text/plain")


def main() -> None:
    if HOST not in ("127.0.0.1", "localhost", "::1"):
        raise SystemExit("refusing non-loopback dash bind")
    _cache_load()
    start_ingest_worker()
    if DASH_PNL:
        start_pnl_worker()
    else:
        publish_pnl("off", None)
    httpd = ThreadingHTTPServer((HOST, PORT), Handler)
    httpd.serve_forever()


if __name__ == "__main__":
    main()
