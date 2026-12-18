#!/usr/bin/env python3
"""Alert-only pointer follower for the Instant hive baton.

Blockscout HTTP only — never Alchemy / PUBLIC_RPC / SEQUENCER. Zero CU.

COPY in every Telegram is the address to paste (0.291 class, Instant 0x59a87bc1).
0.283 is sibling. Leftover native hops retarget the *watch*, not the copy.

Phases:
  idle      — RH copy+lead only (not siblings). Leftover or ≥5 ETH LiFi sweep.
              Arb spray backup every other idle tick.
  spray     — ARB consolidator, 8s, ≤120s. 0.27–0.30 dests. Burst only.
  wait_lifi — confirm LiFi dest 4663. At most 2 dests, 30s.

    python3 watch_hive_lead.py           # loop
    python3 watch_hive_lead.py --once    # current pointer, then exit

Do not ingest into desk / sniper / pump / dafc.
"""
from __future__ import annotations

import argparse
import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
OUT = HERE / "out" / "c87-a276"

ENV_FILES = (
    Path("/opt/radar/.env"),
    Path("/var/lib/sleeper/sleeper.env"),
    REPO / "core" / ".env",
    HERE / ".env",
)
ENV_KEEP = frozenset(
    {
        "TELEGRAM_TOKEN",
        "TELEGRAM_CHAT_ID",
        "TELEGRAM_HEALTH_CHAT_ID",
        "HIVE_LEAD_STATE_DIR",
        "BLOCKSCOUT_API_KEY",
        "SLEEPER_BLOCKSCOUT_KEY",
    }
)

RH = "https://api.blockscout.com/4663/api/v2"
ARB = "https://api.blockscout.com/42161/api/v2"
UA = (
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 "
    "(KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36"
)

LIFI_RH = "0xb477751b76cf82d00a686a1232f5fcd772414af3"
LIFI_ARB = "0x1231deb6f5749ef6ce6943a275a1d3e7486f4eae"
DUST = "0xc7b504b1668e66c866a4b6ad5b6de9ba977d193c"
CHAIN_RH = 4663
CHAIN_ARB = 42161
INSTANT_BUY = "0x59a87bc1"

# Live 2026-08-28 19:18Z spray (7C39 sweep). Copy = 0.291.
LEAD = "0x6a6f9fbb9f23662b05709052235a5b90dafa5f92"
SIBLING = "0x38831c26ec53317f406b3d58586d813b211789bc"

SWEEP_ETH = 5.0
LEFTOVER_ETH = 0.45
COPY_ETH = 0.291
SIB_ETH = 0.283
ARM_LO, ARM_HI = 0.270, 0.305
NEVER_FOLLOW = frozenset({LIFI_RH, LIFI_ARB, DUST, "0x" + "0" * 40})
MAX_CANDIDATES = 2
SPRAY_SECS = 120
CAND_TTL_SECS = 6 * 3600
IDLE_POLL = 60
SPRAY_POLL = 8
WAIT_POLL = 30
# Idle Arb is a miss-sweep backup. RH leftover/sweep is the primary pointer.
IDLE_ARB_EVERY = 2


def log(msg: str) -> None:
    print(msg, flush=True)


def load_env() -> None:
    """Telegram + Blockscout Pro key only. Do not import Alchemy/RPC/wallet keys."""
    for path in ENV_FILES:
        if not path.is_file():
            continue
        for line in path.read_text().splitlines():
            s = line.strip()
            if not s or s.startswith("#") or "=" not in s:
                continue
            key, _, val = s.partition("=")
            key = key.strip()
            if key not in ENV_KEEP or key in os.environ:
                continue
            os.environ[key] = val.strip().strip('"').strip("'")


def blockscout_key() -> str:
    return (
        os.environ.get("BLOCKSCOUT_API_KEY")
        or os.environ.get("SLEEPER_BLOCKSCOUT_KEY")
        or ""
    ).strip()


def state_file() -> Path:
    raw = os.environ.get("HIVE_LEAD_STATE_DIR")
    if raw:
        p = Path(raw)
        p.mkdir(parents=True, exist_ok=True)
        return p / "watch_state.json"
    OUT.mkdir(parents=True, exist_ok=True)
    return OUT / "watch_state.json"


def now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def unix() -> float:
    return time.time()


_last_credit_log = 0.0


def _note_credits(left: str) -> None:
    global _last_credit_log
    now = time.time()
    if now - _last_credit_log < 60:
        return
    _last_credit_log = now
    log(f"blockscout credits_remaining={left}")


def http_json(url: str, retries: int = 2):
    """One page. Retry 429 only — 403 retries just burn the credit budget."""
    last = None
    headers = {"User-Agent": UA, "Accept": "application/json"}
    key = blockscout_key()
    if key:
        headers["Authorization"] = f"Bearer {key}"
    for i in range(retries):
        try:
            req = urllib.request.Request(url, headers=headers)
            with urllib.request.urlopen(req, timeout=20) as resp:
                left = resp.headers.get("x-credits-remaining")
                if left:
                    _note_credits(left)
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            last = e
            if e.code in (401, 403, 404):
                raise RuntimeError(f"HTTP {url}: {e}") from e
            wait = float(e.headers.get("Retry-After") or (0.8 * (i + 1)))
            time.sleep(wait)
        except Exception as e:
            last = e
            time.sleep(0.5 * (i + 1))
    raise RuntimeError(f"HTTP {url}: {last}")


def wei_eth(v) -> float:
    try:
        return int(str(v or 0), 0) / 1e18
    except Exception:
        return 0.0


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or x.get("address") or "").lower()
    return (x or "").lower()


def is_copy_size(eth: float) -> bool:
    return abs(eth - COPY_ETH) <= abs(eth - SIB_ETH)


def copy_from_pack(cands: list[dict]) -> dict | None:
    band = [c for c in cands if ARM_LO <= float(c.get("eth") or 0) <= ARM_HI]
    if not band:
        return None
    return min(band, key=lambda c: abs(float(c.get("eth") or 0) - COPY_ETH))


def is_followable_leftover(to: str, eth: float) -> bool:
    if eth < LEFTOVER_ETH:
        return False
    t = (to or "").lower()
    return bool(t) and t not in NEVER_FOLLOW


def copy_alert(addr: str, eth: float, why: str) -> str:
    a = (addr or "").lower()
    return (
        f"COPY {a}\n"
        f"Instant {INSTANT_BUY}  ({eth:.3f} lead)\n"
        f"{why}"
    )


def watch_set(st: dict) -> list[str]:
    """Idle RH: COPY (leftover) and lead (sweep). Siblings are not polled."""
    out: list[str] = []
    for a in [st.get("copy"), st.get("lead")]:
        a = (a or "").lower()
        if a and a not in out:
            out.append(a)
    return out[:2]


def recent_from(base: str, addr: str) -> list[dict]:
    q = urllib.parse.urlencode({"filter": "from"})
    data = http_json(f"{base}/addresses/{addr}/transactions?{q}") or {}
    return data.get("items") or []


def lifi_dest_chain(it: dict) -> int | None:
    meth = str(it.get("method") or "")
    if "Across" not in meth and "startBridgeTokens" not in meth:
        return None
    dec = it.get("decoded_input") or {}
    params = dec.get("parameters") if isinstance(dec, dict) else None
    if not params:
        return None
    for p in params:
        if p.get("name") != "_bridgeData":
            continue
        val = p.get("value")
        if isinstance(val, list) and len(val) >= 8:
            try:
                return int(str(val[7]), 0)
            except Exception:
                return None
        if isinstance(val, dict):
            try:
                return int(str(val.get("destinationChainId") or 0), 0)
            except Exception:
                return None
    return None


def default_state() -> dict:
    return {
        "lead": LEAD,
        "copy": LEAD,
        "siblings": [SIBLING],
        "candidates": [],
        "seen": {},
        "phase": "idle",
        "phase_since": unix(),
        "last_sweep": None,
        "last_confirm": None,
        "http_tick": 0,
        "heartbeat_at": 0,
        "last_error": None,
    }


def load_state() -> dict:
    path = state_file()
    if path.exists():
        st = json.loads(path.read_text())
        base = default_state()
        base.update(st)
        raw = base.get("candidates") or []
        norm = []
        for c in raw:
            if isinstance(c, str):
                norm.append({"addr": c.lower(), "eth": 0})
            elif isinstance(c, dict) and c.get("addr"):
                norm.append({"addr": c["addr"].lower(), "eth": float(c.get("eth") or 0), "ts": c.get("ts")})
        base["candidates"] = norm
        if base.get("phase") not in ("idle", "spray", "wait_lifi"):
            base["phase"] = "idle"
        if not (base.get("copy") or "").lower():
            base["copy"] = (base.get("lead") or LEAD).lower()
        else:
            base["copy"] = base["copy"].lower()
        return base
    return default_state()


def save_state(st: dict) -> None:
    path = state_file()
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(st, indent=2) + "\n")


def mark_ok(st: dict) -> None:
    st["heartbeat_at"] = unix()
    st["last_error"] = None


def mark_err(st: dict, err: BaseException) -> None:
    st["heartbeat_at"] = unix()
    st["last_error"] = f"{type(err).__name__}: {err}"


def telegram(msg: str) -> None:
    token = os.environ.get("TELEGRAM_TOKEN")
    chat = os.environ.get("TELEGRAM_CHAT_ID") or os.environ.get("TELEGRAM_HEALTH_CHAT_ID")
    if not token or not chat:
        return
    body = urllib.parse.urlencode({"chat_id": chat, "text": msg}).encode()
    req = urllib.request.Request(
        f"https://api.telegram.org/bot{token}/sendMessage", data=body, method="POST"
    )
    try:
        with urllib.request.urlopen(req, timeout=12) as resp:
            json.loads(resp.read())
    except Exception as e:
        log(f"telegram fail: {e}")


def emit(kind: str, msg: str) -> None:
    line = f"[{now()}] {kind} {msg}"
    log(line)
    telegram(line)


def emit_copy(st: dict, addr: str, eth: float, why: str) -> None:
    a = (addr or "").lower()
    st["copy"] = a
    emit("COPY", copy_alert(a, eth, why))


def set_phase(st: dict, phase: str) -> None:
    if st.get("phase") == phase:
        return
    st["phase"] = phase
    st["phase_since"] = unix()
    log(f"phase {phase}")


def new_rows(st: dict, key: str, items: list[dict]) -> list[dict]:
    seen = st["seen"].get(key) or ""
    fresh = []
    for it in items:
        h = it.get("hash") or ""
        if h == seen:
            break
        fresh.append(it)
        if not seen:
            break
    if items:
        st["seen"][key] = items[0].get("hash") or seen
    return fresh if seen else []


def keep_top_candidates(st: dict) -> None:
    cands = st.get("candidates") or []
    cands.sort(key=lambda c: float(c.get("eth") or 0), reverse=True)
    st["candidates"] = cands[:MAX_CANDIDATES]


def scan_lead_rh(st: dict, lead: str) -> None:
    items = recent_from(RH, lead)
    st["http_tick"] = st.get("http_tick", 0) + 1
    copy = (st.get("copy") or "").lower()
    for it in new_rows(st, f"rh:{lead}", items):
        if addr_of(it.get("from")) != lead:
            continue
        eth = wei_eth(it.get("value"))
        to = addr_of(it.get("to"))
        dest = lifi_dest_chain(it)
        if to == LIFI_RH and eth >= SWEEP_ETH and dest in (None, CHAIN_ARB):
            st["last_sweep"] = {
                "ts": it.get("timestamp"),
                "lead": lead,
                "eth": round(eth, 4),
                "hash": it.get("hash"),
            }
            st["candidates"] = []
            set_phase(st, "spray")
            still = copy or lead
            emit(
                "SWEEP",
                f"{lead} LiFi Across {eth:.4f} ETH → ARB\n"
                f"still COPY {still} until next 0.291 spray  {it.get('hash')}",
            )
            return
        if is_followable_leftover(to, eth) and to != lead:
            st["lead"] = to
            paste = copy or lead
            emit(
                "LEFTOVER",
                copy_alert(
                    paste,
                    COPY_ETH,
                    f"unchanged. leftover {eth:.3f} ETH {lead} → {to} (watch consolidator)",
                ),
            )
            return


def scan_lead_arb_spray(st: dict, lead: str) -> None:
    items = recent_from(ARB, lead)
    st["http_tick"] = st.get("http_tick", 0) + 1
    pack = []
    for it in new_rows(st, f"arb:{lead}", items):
        if addr_of(it.get("from")) != lead:
            continue
        eth = wei_eth(it.get("value"))
        to = addr_of(it.get("to"))
        if to == LIFI_ARB or not (ARM_LO <= eth <= ARM_HI):
            continue
        pack.append({"addr": to, "eth": round(eth, 4), "ts": it.get("timestamp")})
    if not pack:
        return
    known = {c["addr"] for c in st.get("candidates") or []}
    added = []
    for p in pack:
        if p["addr"] in known:
            continue
        st.setdefault("candidates", []).append(p)
        known.add(p["addr"])
        added.append(f"{p['addr']} {p['eth']}")
    keep_top_candidates(st)
    if added:
        pick = copy_from_pack(st.get("candidates") or [])
        if pick:
            emit_copy(
                st,
                pick["addr"],
                float(pick["eth"]),
                f"Arb spray from {lead} — paste this, Instant {INSTANT_BUY}",
            )
        sibs = [
            f"{c.get('addr')} {c.get('eth')}"
            for c in (st.get("candidates") or [])
            if c.get("addr") != (st.get("copy") or "")
        ]
        extra = (" sibling " + " | ".join(sibs)) if sibs else ""
        emit("CANDIDATES", f"from {lead}: " + " | ".join(added) + extra)
    if st.get("candidates"):
        set_phase(st, "wait_lifi")


def scan_candidate_lifi(st: dict, cand: str) -> None:
    items = recent_from(ARB, cand)
    st["http_tick"] = st.get("http_tick", 0) + 1
    for it in new_rows(st, f"arb:{cand}", items):
        if addr_of(it.get("from")) != cand:
            continue
        eth = wei_eth(it.get("value"))
        to = addr_of(it.get("to"))
        dest = lifi_dest_chain(it)
        if to != LIFI_ARB or not (ARM_LO <= eth <= ARM_HI):
            continue
        if dest not in (None, CHAIN_RH):
            continue
        st["last_confirm"] = {
            "ts": it.get("timestamp"),
            "lead": cand,
            "eth": round(eth, 4),
            "hash": it.get("hash"),
            "prior": st.get("lead"),
        }
        if not is_copy_size(eth):
            sibs = st.setdefault("siblings", [])
            if cand not in sibs:
                sibs.append(cand)
            emit(
                "SIBLING",
                f"{cand} LiFi {eth:.4f} → RH  (0.283 — do not copy)\n"
                f"COPY {st.get('copy') or ''}  {it.get('hash')}",
            )
            st["candidates"] = [c for c in st.get("candidates") or [] if c.get("addr") != cand]
            continue
        emit_copy(
            st,
            cand,
            eth,
            f"LiFi landed dest {CHAIN_RH} — paste this  {it.get('hash')}",
        )
        st["candidates"] = []
        set_phase(st, "idle")
        return


def snapshot(st: dict) -> None:
    cands = st.get("candidates") or []
    log(f"phase    {st.get('phase')}  http/tick={st.get('http_tick')}")
    log(f"COPY     {st.get('copy')}")
    log(f"watch    {st.get('lead')}")
    log(f"siblings {st.get('siblings')}")
    log(f"cands    {[(c.get('addr'), c.get('eth')) for c in cands]}")


def poll_secs(st: dict) -> int:
    phase = st.get("phase") or "idle"
    if phase == "spray":
        return SPRAY_POLL
    if phase == "wait_lifi":
        return WAIT_POLL
    return IDLE_POLL


def tick(st: dict) -> int:
    st["http_tick"] = 0
    lead = (st.get("lead") or LEAD).lower()
    phase = st.get("phase") or "idle"
    age = unix() - float(st.get("phase_since") or unix())

    if phase == "idle":
        for addr in watch_set(st):
            try:
                scan_lead_rh(st, addr)
            except Exception as e:
                log(f"rh {addr[:10]} err {e}")
            if st.get("phase") == "spray":
                break
        if st.get("phase") == "idle":
            watch = (st.get("lead") or lead).lower()
            n = int(st.get("idle_arb_n") or 0) + 1
            st["idle_arb_n"] = n
            if n % IDLE_ARB_EVERY == 0:
                try:
                    scan_lead_arb_spray(st, watch)
                except Exception as e:
                    log(f"arb {watch[:10]} err {e}")
    elif phase == "spray":
        spray_from = ((st.get("last_sweep") or {}).get("lead") or lead).lower()
        scan_lead_arb_spray(st, spray_from)
        if st.get("phase") == "spray" and age > SPRAY_SECS:
            if st.get("candidates"):
                set_phase(st, "wait_lifi")
            else:
                log("spray window empty — back to idle")
                set_phase(st, "idle")
    elif phase == "wait_lifi":
        if age > CAND_TTL_SECS:
            log("candidate TTL — back to idle")
            st["candidates"] = []
            set_phase(st, "idle")
        else:
            for c in list(st.get("candidates") or [])[:MAX_CANDIDATES]:
                addr = (c.get("addr") or "").lower()
                if not addr or addr == lead:
                    continue
                try:
                    scan_candidate_lifi(st, addr)
                except Exception as e:
                    log(f"cand {addr[:10]} err {e}")
                if st.get("phase") == "idle":
                    break
    return poll_secs(st)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--once", action="store_true")
    ap.add_argument("--poll", type=int, default=0, help="override adaptive interval")
    args = ap.parse_args()
    load_env()
    if not os.environ.get("HIVE_LEAD_STATE_DIR"):
        OUT.mkdir(parents=True, exist_ok=True)
    st = load_state()
    tg = "on" if os.environ.get("TELEGRAM_TOKEN") and (
        os.environ.get("TELEGRAM_CHAT_ID") or os.environ.get("TELEGRAM_HEALTH_CHAT_ID")
    ) else "off"
    log(f"hive-lead watcher  COPY={st.get('copy')}  watch={st.get('lead')}  telegram={tg}  transport=pro api.blockscout.com  key={'yes' if blockscout_key() else 'NO'}")
    snapshot(st)
    try:
        nxt = tick(st)
        mark_ok(st)
    except Exception as e:
        log(f"tick err {e}")
        mark_err(st, e)
        nxt = IDLE_POLL
    save_state(st)
    snapshot(st)
    if args.once:
        return
    while True:
        delay = args.poll or nxt
        time.sleep(delay)
        try:
            nxt = tick(st)
            mark_ok(st)
            save_state(st)
        except Exception as e:
            log(f"tick err {e}")
            mark_err(st, e)
            save_state(st)
            nxt = IDLE_POLL


if __name__ == "__main__":
    main()


