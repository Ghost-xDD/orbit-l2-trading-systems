#!/usr/bin/env python3
"""Watch cluster hubs for the next deployer EOA. See README.md."""
from __future__ import annotations

import argparse
import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
OUT.mkdir(parents=True, exist_ok=True)
ROSTER_PATH = HERE / "roster.json"
STATE_PATH = OUT / "watch_state.json"

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-cluster-watch/1.0"

PONS_FACTORY = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
INSTANT_LAUNCHER = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
INSTANT_STRATEGY = "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
PONS_LAUNCHED = "0x1461370115e1c2be79cb529f8cfcbd11316e789d9c6099fc83417b0b4c48c62a"
INSTANT_LAUNCHED = "0x3b3d2bafdcae274a232217e1f80ee4305d3af6aa25c8b14b1681bd68d18042a4"

INFRA = {
    PONS_FACTORY,
    INSTANT_LAUNCHER,
    "0x23f8209572b4a1c2ad88a42749e830791fb027f1",
    "0x8366a39cc670b4001a1121b8f6a443a643e40951",
    "0x58daec3116aae6d93017baaea7749052e8a04fa7",
    "0x000000e200088d55c39a11f609e5f667729ad49b",
    "0x736d76699c26d0d966744cae304c000d471f7f35",
    "0x0000000000000000000000000000000000000000",
    INSTANT_STRATEGY,
    "0xcaf681a66d020601342297493863e78c959e5cb2",  # Uniswap pool flow, not a funder
}


def log(msg: str) -> None:
    print(msg, flush=True)


def load_roster() -> tuple[dict, dict]:
    data = json.loads(ROSTER_PATH.read_text())
    hubs = {h["address"].lower(): h["role"] for h in data.get("hubs") or []}
    seeds = {s["address"].lower() for s in data.get("seeds") or []}
    siblings = {s["address"].lower() for s in data.get("siblings") or []}
    return {"hubs": hubs, "seeds": seeds, "siblings": siblings}, data


def known_sender_addrs(full: dict) -> list[str]:
    """Seeds plus siblings that already launched on either venue."""
    out: list[str] = []
    for s in full.get("seeds") or []:
        out.append((s.get("address") or "").lower())
    for s in full.get("siblings") or []:
        if (s.get("instant_7d") or 0) > 0 or (s.get("pons_24d") or 0) >= 50:
            out.append((s.get("address") or "").lower())
    return [a for a in dict.fromkeys(out) if a]


def http_json(url: str, retries: int = 5):
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                url, headers={"User-Agent": UA, "Accept": "application/json"}
            )
            with urllib.request.urlopen(req, timeout=45) as resp:
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            last = e
            if e.code in (401, 403):
                raise
            time.sleep(float(e.headers.get("Retry-After") or (1.2 * (i + 1))))
        except Exception as e:
            last = e
            time.sleep(0.5 * (i + 1))
    raise RuntimeError(f"HTTP {url}: {last}")


def wei_eth(v) -> float:
    try:
        return int(str(v)) / 1e18
    except Exception:
        return 0.0


def parse_ts(ts: str | None) -> datetime | None:
    if not ts:
        return None
    try:
        return datetime.fromisoformat(ts.replace("Z", "+00:00"))
    except Exception:
        return None


def load_rpc() -> str:
    for key in ("ALCHEMY_RPC", "PUBLIC_RPC", "RPC_URL"):
        v = os.environ.get(key, "").strip()
        if v and "REPLACE" not in v:
            return v
    env = HERE.parents[2] / "core" / ".env"
    if env.exists():
        for line in env.read_text().splitlines():
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, val = line.split("=", 1)
            if k in ("ALCHEMY_RPC", "PUBLIC_RPC") and val.strip() and "REPLACE" not in val:
                return val.strip()
    return "https://rpc.mainnet.chain.robinhood.com"


RPC = load_rpc()


def rpc(method: str, params: list, retries: int = 8):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                RPC,
                data=body,
                headers={"Content-Type": "application/json", "User-Agent": UA},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=90) as resp:
                data = json.loads(resp.read())
            if data.get("error"):
                raise RuntimeError(data["error"])
            return data.get("result")
        except Exception as e:
            last = e
            time.sleep((2.0 if getattr(e, "code", None) == 429 else 0.5) * (i + 1))
    raise RuntimeError(f"RPC {method}: {last}")


def rpc_batch(calls: list[tuple[str, list]], retries: int = 6) -> list:
    payload = [{"jsonrpc": "2.0", "id": i, "method": m, "params": p} for i, (m, p) in enumerate(calls)]
    body = json.dumps(payload).encode()
    last = None
    for attempt in range(retries):
        try:
            req = urllib.request.Request(
                RPC,
                data=body,
                headers={"Content-Type": "application/json", "User-Agent": UA},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=120) as resp:
                data = json.loads(resp.read())
            if not isinstance(data, list):
                raise RuntimeError("not a batch list")
            by_id = {item.get("id"): item for item in data}
            return [(by_id.get(i) or {}).get("result") for i in range(len(calls))]
        except Exception as e:
            last = e
            time.sleep(0.8 * (attempt + 1))
    raise RuntimeError(f"batch: {last}")


def pad_addr(addr: str) -> str:
    return "0x" + addr.lower().replace("0x", "").rjust(64, "0")


def topic_addr(topic: str) -> str:
    return ("0x" + topic[-40:]).lower()


def find_block_at_or_before(target: datetime) -> int:
    latest = int(rpc("eth_blockNumber", []), 16)
    approx = max(0, latest - int((datetime.now(timezone.utc) - target).total_seconds() * 10))
    lo = max(0, approx - 200_000)
    hi = min(latest, approx + 200_000)
    target_unix = int(target.timestamp())
    for _ in range(8):
        if int(rpc("eth_getBlockByNumber", [hex(lo), False])["timestamp"], 16) <= target_unix:
            break
        lo = max(0, lo - 500_000)
    for _ in range(8):
        if int(rpc("eth_getBlockByNumber", [hex(hi), False])["timestamp"], 16) >= target_unix:
            break
        hi = min(latest, hi + 500_000)
    while lo < hi:
        mid = (lo + hi + 1) // 2
        ts = int(rpc("eth_getBlockByNumber", [hex(mid), False])["timestamp"], 16)
        if ts <= target_unix:
            lo = mid
        else:
            hi = mid - 1
    return lo


def block_times(blocks: list[int]) -> dict[int, datetime]:
    out: dict[int, datetime] = {}
    uniq = sorted(set(blocks))
    for i in range(0, len(uniq), 40):
        chunk = uniq[i : i + 40]
        results = rpc_batch([("eth_getBlockByNumber", [hex(b), False]) for b in chunk])
        for b, blk in zip(chunk, results):
            if blk:
                out[b] = datetime.fromtimestamp(int(blk["timestamp"], 16), tz=timezone.utc)
        time.sleep(0.03)
    return out


def pons_counts(deployers: list[str], from_block: int, to_block: int) -> dict[str, dict]:
    """TokenLaunched topic2 = deployer. Spray-proof."""
    counts: dict[str, dict] = {}
    chunk_addrs = 12
    for i in range(0, len(deployers), chunk_addrs):
        group = [a for a in deployers[i : i + chunk_addrs] if a]
        if not group:
            continue
        pads = [pad_addr(a) for a in group]
        cur = from_block
        block_chunk = 80_000
        n_logs = 0
        while cur <= to_block:
            end = min(cur + block_chunk - 1, to_block)
            try:
                batch = rpc(
                    "eth_getLogs",
                    [
                        {
                            "address": PONS_FACTORY,
                            "fromBlock": hex(cur),
                            "toBlock": hex(end),
                            "topics": [PONS_LAUNCHED, None, pads],
                        }
                    ],
                )
            except Exception as e:
                if block_chunk > 5_000:
                    log(f"  pons getLogs {cur}-{end} fail ({e}); shrink")
                    block_chunk = max(5_000, block_chunk // 2)
                    continue
                raise
            for lg in batch or []:
                n_logs += 1
                topics = lg.get("topics") or []
                if len(topics) < 3:
                    continue
                dep = topic_addr(topics[2])
                blk = int(lg.get("blockNumber"), 16)
                rec = counts.setdefault(dep, {"n": 0, "last_block": 0, "last_tx": None})
                rec["n"] += 1
                if blk >= rec["last_block"]:
                    rec["last_block"] = blk
                    rec["last_tx"] = lg.get("transactionHash")
            cur = end + 1
            time.sleep(0.03)
        log(f"  pons deployers {i}-{i+len(group)-1}: {n_logs} logs")
    times = block_times([c["last_block"] for c in counts.values() if c.get("last_block")])
    for rec in counts.values():
        ts = times.get(rec.get("last_block") or 0)
        rec["last_ts"] = ts.isoformat() if ts else None
    return counts


def instant_counts(from_block: int, to_block: int) -> dict[str, dict]:
    """Instant TokenLaunched is not indexed by deployer. tx.from is the sender."""
    logs = []
    cur = from_block
    block_chunk = 50_000
    while cur <= to_block:
        end = min(cur + block_chunk - 1, to_block)
        try:
            batch = rpc(
                "eth_getLogs",
                [
                    {
                        "address": INSTANT_STRATEGY,
                        "fromBlock": hex(cur),
                        "toBlock": hex(end),
                        "topics": [INSTANT_LAUNCHED],
                    }
                ],
            )
        except Exception as e:
            if block_chunk > 2_000:
                log(f"  instant getLogs {cur}-{end} fail ({e}); shrink")
                block_chunk = max(2_000, block_chunk // 2)
                continue
            raise
        logs.extend(batch or [])
        cur = end + 1
        time.sleep(0.03)
    log(f"  instant events {len(logs)}")
    hashes = list(
        dict.fromkeys((lg.get("transactionHash") or "").lower() for lg in logs if lg.get("transactionHash"))
    )
    froms: dict[str, str] = {}
    for i in range(0, len(hashes), 40):
        chunk = hashes[i : i + 40]
        results = rpc_batch([("eth_getTransactionByHash", [h]) for h in chunk])
        for h, tx in zip(chunk, results):
            if tx:
                froms[h] = (tx.get("from") or "").lower()
        time.sleep(0.03)
    counts: dict[str, dict] = {}
    for lg in logs:
        txh = (lg.get("transactionHash") or "").lower()
        dep = froms.get(txh)
        if not dep:
            continue
        blk = int(lg.get("blockNumber"), 16)
        rec = counts.setdefault(dep, {"n": 0, "last_block": 0, "last_tx": None})
        rec["n"] += 1
        if blk >= rec["last_block"]:
            rec["last_block"] = blk
            rec["last_tx"] = txh
    times = block_times([c["last_block"] for c in counts.values() if c.get("last_block")])
    for rec in counts.values():
        ts = times.get(rec.get("last_block") or 0)
        rec["last_ts"] = ts.isoformat() if ts else None
    return counts


def bs_pages(path: str, max_pages: int):
    params = None
    for _ in range(max_pages):
        q = f"?{urllib.parse.urlencode(params)}" if params else ""
        data = http_json(f"{BLOCKSCOUT}{path}{q}")
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        if not nxt or not items:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.1)


def load_baseline_roster(roster: dict) -> set[str]:
    return set(roster["hubs"]) | set(roster["seeds"]) | set(roster["siblings"])


def load_state(roster: dict) -> dict:
    if STATE_PATH.exists():
        return json.loads(STATE_PATH.read_text())
    return {
        "first_run": True,
        "seen": {},
        "baseline": sorted(load_baseline_roster(roster)),
        "last_run": None,
    }


def save_state(state: dict) -> None:
    state["last_run"] = datetime.now(timezone.utc).isoformat()
    STATE_PATH.write_text(json.dumps(state, indent=2) + "\n")


def peek_activity(addr: str, cutoff: datetime, max_pages: int, skip_to: set[str]) -> dict:
    """Newest-tx peek for last_tx + outbound ETH. Launch counts come from factory logs."""
    last_any = None
    n = 0
    outs: list[dict] = []
    for tx in bs_pages(f"/addresses/{addr}/transactions", max_pages):
        n += 1
        ts = parse_ts(tx.get("timestamp"))
        if ts and ts > (last_any or datetime.min.replace(tzinfo=timezone.utc)):
            last_any = ts
        st = (tx.get("status") or "").lower()
        if st and st not in ("ok", "success", "1"):
            continue
        if ts and ts < cutoff:
            continue
        frm = ((tx.get("from") or {}).get("hash") or "").lower()
        to = ((tx.get("to") or {}).get("hash") or "").lower() if tx.get("to") else ""
        val = wei_eth(tx.get("value"))
        if frm == addr and to and to not in skip_to and val >= 0.4:
            outs.append({"to": to, "eth": round(val, 4), "ts": tx.get("timestamp")})
    return {
        "pons": 0,
        "instant": 0,
        "last_pons": None,
        "last_instant": None,
        "last_tx": last_any.isoformat() if last_any else None,
        "scanned": n,
        "outs": outs[:24],
    }


def hub_outs(hub: str, skip: set[str], cutoff: datetime, min_eth: float, max_pages: int) -> list[dict]:
    by: dict[str, dict] = {}
    for tx in bs_pages(f"/addresses/{hub}/transactions", max_pages):
        ts = parse_ts(tx.get("timestamp"))
        if ts and ts < cutoff:
            break
        st = (tx.get("status") or "").lower()
        if st and st not in ("ok", "success", "1"):
            continue
        frm = ((tx.get("from") or {}).get("hash") or "").lower()
        if frm != hub:
            continue
        to = ((tx.get("to") or {}).get("hash") or "").lower()
        if not to or to in skip:
            continue
        val = wei_eth(tx.get("value"))
        if val < min_eth:
            continue
        rec = by.setdefault(
            to,
            {"address": to, "eth": 0.0, "n": 0, "first": None, "last": None, "txs": []},
        )
        rec["eth"] += val
        rec["n"] += 1
        iso = tx.get("timestamp")
        rec["first"] = iso if rec["first"] is None or iso < rec["first"] else rec["first"]
        rec["last"] = iso if rec["last"] is None or iso > rec["last"] else rec["last"]
        if len(rec["txs"]) < 3:
            rec["txs"].append(tx.get("hash"))
    for rec in by.values():
        rec["eth"] = round(rec["eth"], 4)
    return sorted(by.values(), key=lambda r: -r["eth"])


def role_of(addr: str, roster: dict, baseline: set[str]) -> str:
    if addr in roster["hubs"]:
        return roster["hubs"][addr]
    if addr in roster["seeds"]:
        return "seed"
    if addr in baseline:
        return "known-sibling"
    return "new"


def serve_dashboard(port: int, open_browser: bool) -> None:
    import http.server
    import webbrowser

    class Handler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *a, **kw):
            super().__init__(*a, directory=str(OUT), **kw)

        def log_message(self, fmt, *log_args):
            log(f"  http {self.address_string()} {fmt % log_args}")

    url = f"http://127.0.0.1:{port}/index.html"
    log(f"dashboard → {url}")
    if open_browser:
        webbrowser.open(url)
    http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--hours", type=float, default=24.0)
    ap.add_argument("--min-eth", type=float, default=2.0)
    ap.add_argument("--hub-pages", type=int, default=4)
    ap.add_argument("--peek-pages", type=int, default=3)
    ap.add_argument(
        "--dashboard-only",
        action="store_true",
        help="rebuild out/index.html from existing watch_next.json (no Blockscout)",
    )
    ap.add_argument("--serve", action="store_true", help="serve out/ on --port after writing HTML")
    ap.add_argument("--port", type=int, default=8765)
    ap.add_argument("--open", action="store_true", help="open the dashboard in a browser")
    args = ap.parse_args()

    from dashboard import classify_actions, classify_flow, write_dashboard

    roster, full_roster = load_roster()

    if args.dashboard_only:
        snap_path = OUT / "watch_next.json"
        if not snap_path.exists():
            raise SystemExit(f"no snapshot at {snap_path}; run without --dashboard-only first")
        snapshot = json.loads(snap_path.read_text())
        html_path = write_dashboard(snapshot, full_roster)
        log(f"dashboard → {html_path}")
        if args.serve:
            serve_dashboard(args.port, args.open)
        elif args.open:
            import webbrowser

            webbrowser.open(html_path.as_uri())
        return
    skip = set(roster["hubs"]) | INFRA
    skip_out = set(INFRA)
    hub_set = set(roster["hubs"])
    cutoff = datetime.now(timezone.utc) - timedelta(hours=args.hours)
    state = load_state(roster)
    first = bool(state.get("first_run"))
    baseline = set(a.lower() for a in (state.get("baseline") or load_baseline_roster(roster)))
    seen = {k.lower(): v for k, v in (state.get("seen") or {}).items()}

    log(f"watch_next  lookback={args.hours:g}h  min_eth={args.min_eth:g}  first_run={first}")
    log(f"cutoff {cutoff.isoformat()}  roster={len(baseline)}")
    log("")

    drips: list[dict] = []
    for hub, label in roster["hubs"].items():
        log(f"hub {label:12} {hub}")
        outs = hub_outs(hub, skip, cutoff, args.min_eth, args.hub_pages)
        log(f"  {len(outs)} recipients ≥{args.min_eth:g} ETH")
        for o in outs:
            o["hub"] = hub
            o["hub_label"] = label
            drips.append(o)

    by_addr: dict[str, dict] = {}
    for d in drips:
        a = d["address"]
        cur = by_addr.get(a)
        if cur is None or d["eth"] > cur["eth"]:
            by_addr[a] = d
        elif cur is not None:
            cur["also_hubs"] = list(dict.fromkeys((cur.get("also_hubs") or []) + [d["hub_label"]]))

    recipients = sorted(by_addr.values(), key=lambda r: r["last"] or "", reverse=True)
    log(f"\npeeking {len(recipients)} unique recipients…")

    rows = []
    for rec in recipients:
        addr = rec["address"]
        was_seen = addr in seen
        role = role_of(addr, roster, baseline)
        activity = peek_activity(addr, cutoff, args.peek_pages, skip_out)
        flow = classify_flow(rec.get("eth") or 0, activity.get("outs") or [], hub_set)
        is_new = (not was_seen) and role == "new"
        rec["source"] = "drip"
        rows.append(
            {
                **rec,
                **activity,
                **flow,
                "role": role,
                "is_new": is_new,
                "was_seen": was_seen,
            }
        )
        seen[addr] = {
            "first_seen": (seen.get(addr) or {}).get("first_seen") or rec["first"],
            "last_funded": rec["last"],
            "hub": rec["hub"],
            "eth": rec["eth"],
            "flow": flow["flow"],
        }
        log(f"  {addr}  flow={flow['flow']} last_tx={activity['last_tx']}")
        time.sleep(0.05)

    already = {r["address"] for r in rows}
    follow = []
    for rec in rows:
        dest = (rec.get("forward_to") or "").lower()
        if rec.get("flow") == "relay" and dest and dest not in already and dest not in skip:
            follow.append(rec)
    if follow:
        log(f"\nfollowing {len(follow)} relay destinations…")
        for rec in follow:
            dest = rec["forward_to"]
            role = role_of(dest, roster, baseline)
            activity = peek_activity(dest, cutoff, args.peek_pages, skip_out)
            flow = classify_flow(
                rec.get("forward_eth") or rec.get("eth") or 0,
                activity.get("outs") or [],
                hub_set,
            )
            is_new = dest not in seen and role == "new"
            rows.append(
                {
                    "address": dest,
                    "eth": rec.get("forward_eth") or rec.get("eth") or 0,
                    "n": 1,
                    "first": rec.get("last"),
                    "last": rec.get("last"),
                    "txs": [],
                    "hub": rec.get("hub"),
                    "hub_label": f"via {rec['address'][:10]}",
                    "source": "relay_dest",
                    **activity,
                    **flow,
                    "role": role,
                    "is_new": is_new,
                    "was_seen": dest in seen,
                    "relayed_by": rec["address"],
                }
            )
            already.add(dest)
            log(f"  {dest}  via {rec['address'][:10]} flow={flow['flow']} last_tx={activity['last_tx']}")
            time.sleep(0.05)

    peeks = [a for a in known_sender_addrs(full_roster) if a not in already]
    if peeks:
        log(f"\npeeking {len(peeks)} known senders (no drip this window)…")
        for addr in peeks:
            role = role_of(addr, roster, baseline)
            activity = peek_activity(addr, cutoff, args.peek_pages, skip_out)
            rows.append(
                {
                    "address": addr,
                    "eth": 0.0,
                    "n": 0,
                    "first": None,
                    "last": None,
                    "txs": [],
                    "hub": None,
                    "hub_label": "roster peek",
                    "source": "roster_peek",
                    **activity,
                    "flow": "held",
                    "role": role,
                    "is_new": False,
                    "was_seen": addr in seen,
                }
            )
            log(f"  {addr}  last_tx={activity['last_tx']}")
            time.sleep(0.05)

    log("\nfactory logs (Pons + Instant)…")
    try:
        from_block = find_block_at_or_before(cutoff)
        to_block = int(rpc("eth_blockNumber", []), 16)
        log(f"  blocks {from_block}-{to_block}")
        addrs = [r["address"] for r in rows]
        pons_map = pons_counts(addrs, from_block, to_block)
        inst_map = instant_counts(from_block, to_block)
        for r in rows:
            a = r["address"]
            p = pons_map.get(a) or {}
            i = inst_map.get(a) or {}
            r["pons"] = p.get("n") or 0
            r["instant"] = i.get("n") or 0
            r["last_pons"] = p.get("last_ts")
            r["last_instant"] = i.get("last_ts")
            if p.get("n") or i.get("n"):
                log(f"  {a}  pons={r['pons']} inst={r['instant']}")
    except Exception as e:
        log(f"  factory logs failed ({e}); launch counts stay 0")

    next_up = [r for r in rows if r["is_new"] and r.get("flow") != "relay"]
    launching = [r for r in rows if (r["pons"] + r["instant"]) > 0]
    waiting = [r for r in next_up if r["pons"] + r["instant"] == 0 and r.get("flow") == "held"]

    def emit(title: str, items: list[dict], empty: str) -> None:
        log(f"\n== {title} ({len(items)}) ==")
        if not items:
            log(f"  {empty}")
            return
        log(f"  {'address':42} {'eth':>7} {'n':>3}  {'pons':>4} {'inst':>4}  {'via':12} last_fund")
        for r in items:
            log(
                f"  {r['address']:42} {r['eth']:7.2f} {r['n']:3d}  "
                f"{r['pons']:4d} {r['instant']:4d}  {r['hub_label']:12} {r['last']}"
            )

    if first:
        log("\nFirst run: historical siblings are baseline, not NEXT.")
        log("Re-run later to see new drips only.")

    emit(
        "NEXT — new EOA funded this window (not in prior roster)",
        next_up,
        "none. hubs have not spun a fresh identity in this window.",
    )
    emit(
        "FUNDED, NOT LAUNCHED YET — likely the next sender",
        waiting,
        "no idle fresh bags.",
    )
    emit(
        "LAUNCHING NOW — cluster member fired Pons/Instant in window",
        launching,
        "no launches in window from funded recipients.",
    )

    actions = classify_actions({"all": rows, "hours": args.hours}, full_roster)
    snapshot = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "hours": args.hours,
        "min_eth": args.min_eth,
        "first_run": first,
        "next": next_up,
        "waiting": waiting,
        "launching": launching,
        "add": actions["add"],
        "watch": actions["watch"],
        "all": rows,
    }
    (OUT / "watch_next.json").write_text(json.dumps(snapshot, indent=2, default=str) + "\n")
    html_path = write_dashboard(snapshot, full_roster)

    state["first_run"] = False
    state["seen"] = seen
    state["baseline"] = sorted(baseline | set(seen))
    save_state(state)
    log(f"\n== ADD TO COPYTRADE ({len(actions['add'])}) ==")
    if actions["add"]:
        for r in actions["add"]:
            log(f"  {r['address']}  pons={r.get('pons')} inst={r.get('instant')}")
    else:
        log("  none launching Pons or Instant in this window")
    log(f"\n== WATCH ({len(actions['watch'])}) ==")
    if actions["watch"]:
        for r in actions["watch"]:
            log(f"  {r['address']}  {r.get('why')}")
    else:
        log("  none")
    log(f"\nfull dump → {OUT / 'watch_next.json'}")
    log(f"dashboard → {html_path}")
    log(f"state     → {STATE_PATH}")

    if args.serve:
        serve_dashboard(args.port, args.open)
    elif args.open:
        import webbrowser

        webbrowser.open(html_path.as_uri())


if __name__ == "__main__":
    main()
