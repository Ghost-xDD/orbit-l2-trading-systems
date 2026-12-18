#!/usr/bin/env python3
"""Aug 14 fat caf681 census. Native ETH only. Does not touch pump/sniper/dafc."""
from __future__ import annotations

import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = HERE / "out" / "parallel-v3"
OUT.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-parallel-v3/1.0"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
PONS = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
INSTANT = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
STRATEGY = "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
RELAY = "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f"
EXACT_INPUT_SINGLE = "0x04e45aaf"
WINDOW_START = datetime(2026, 8, 14, 0, 0, tzinfo=timezone.utc)
MIN_ETH = 3.0

INFRA = {
    CAF,
    PONS,
    INSTANT,
    STRATEGY,
    RELAY,
    "0x0000000000000000000000000000000000000000",
}

LABELS = {
    "0xc75f9de181e6cb4bd89aa657f28141364309d013": "C75F9",
    "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d": "f4d15",
    "0x7f29800f4e1548446ad19159e47b0be5adac1adf": "7f29",
    "0x8569b6806ac5e569a2cbeba2ef20c99915747279": "8569",
    "0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff": "777a",
    "0x619b26184ea96b3df7b2da39e36f345876bf03f4": "619b",
    "0xf2081e1d5e657d63f913f2dfea597a348d4ac239": "f208",
    "0xfc317aeefbe923cc48f687217b8d16fd0988b995": "fc317",
    "0xa230986051d42d7db1a83a163692e82a9b16245e": "a230",
    "0xecb429d40bde67bac0f3c8806e5a0f402134eb72": "ecb429",
    "0xb5874b2b8eca702450c1eb878a5dc79d7f181a77": "b587",
    "0xc62c16c8f4cbbfa321996f17182637feeaf29c7e": "c62c16c8",
    "0x0826cb9a5073c78c9db82a7aa53b0f5395aa4043": "0826cb9a",
    "0x31049544eddbef8502419e232ef58b27a02487ff": "31049544",
    "0xad5330c020a8688a3ac7f84c8e93b08f25affd84": "AD5330",
    "0xd9c3ddd1b4f6b8ac252f280786bdbc3bca4a2778": "D9c3dD",
    "0x6017da2d3a521df6e16664058d7d73581b28a1c1": "6017da",
    "0x8afa869e6fc12a9b93d672cf0b06c87415cac421": "8afa",
    "0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6": "7e35",
    "0x5432c5b33248a2e35b805c2d920d93ed63e68124": "5432",
    "0x24f81fed941938f320cdd3aaf5e9301f1665654b": "24f81",
    "0xaa89854a44706b4d55430e2246a5ce843a280624": "aa8985",
    "0x89fa3b313b75eb49ccf11b199c7f20600cf873a0": "89fa3b",
    "0x4e75fa856209c84abf47f5afbb2d4e06dc75dad8": "4e75",
    "0xf49356718ece3cc8cd6fee3d0ba93385d96dc707": "f49356",
    "0x7537f316cbe6157e4cdaf869b7a2992291253999": "7537",
    "0x3a92eb68ba58822d6be5d09ca5727fa7796c9823": "3a92eb",
    "0xf47a150692e4d4223ff7d85150e17cf5cf105be8": "f47a",
    "0xa8855064d7701171dfd50e84752fc0fa226bf5d1": "a88550",
    "0x737bf3d03268c1792d1445329525e05804c5bee7": "737bf3",
}

EXCLUSION = {
    "0xc75f9de181e6cb4bd89aa657f28141364309d013",
    "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d",
    "0x7f29800f4e1548446ad19159e47b0be5adac1adf",
    "0x8569b6806ac5e569a2cbeba2ef20c99915747279",
    "0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff",
    "0x619b26184ea96b3df7b2da39e36f345876bf03f4",
    "0xf2081e1d5e657d63f913f2dfea597a348d4ac239",
    "0xfc317aeefbe923cc48f687217b8d16fd0988b995",
    "0xa230986051d42d7db1a83a163692e82a9b16245e",
    "0xecb429d40bde67bac0f3c8806e5a0f402134eb72",
    "0xb5874b2b8eca702450c1eb878a5dc79d7f181a77",
    "0xc62c16c8f4cbbfa321996f17182637feeaf29c7e",
    "0x0826cb9a5073c78c9db82a7aa53b0f5395aa4043",
    "0x31049544eddbef8502419e232ef58b27a02487ff",
    "0xad5330c020a8688a3ac7f84c8e93b08f25affd84",
    "0xd9c3ddd1b4f6b8ac252f280786bdbc3bca4a2778",
    "0x6017da2d3a521df6e16664058d7d73581b28a1c1",
    CAF,
    PONS,
    INSTANT,
    "0x8afa869e6fc12a9b93d672cf0b06c87415cac421",
    "0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6",
    "0x5432c5b33248a2e35b805c2d920d93ed63e68124",
    "0x24f81fed941938f320cdd3aaf5e9301f1665654b",
    "0xaa89854a44706b4d55430e2246a5ce843a280624",
    "0x89fa3b313b75eb49ccf11b199c7f20600cf873a0",
}

SLEEPER_FIRST = {
    "0x8afa869e6fc12a9b93d672cf0b06c87415cac421",
    "0x7537f316cbe6157e4cdaf869b7a2992291253999",
    "0x3a92eb68ba58822d6be5d09ca5727fa7796c9823",
    "0x8569b6806ac5e569a2cbeba2ef20c99915747279",
    "0x7f29800f4e1548446ad19159e47b0be5adac1adf",
    "0xc75f9de181e6cb4bd89aa657f28141364309d013",
    "0xb5874b2b8eca702450c1eb878a5dc79d7f181a77",
    "0xfc317aeefbe923cc48f687217b8d16fd0988b995",
}
INDUSTRIAL_FIRST = {
    "0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff",
    "0xc62c16c8f4cbbfa321996f17182637feeaf29c7e",
    "0xf47a150692e4d4223ff7d85150e17cf5cf105be8",
    "0x24f81fed941938f320cdd3aaf5e9301f1665654b",
    "0x5432c5b33248a2e35b805c2d920d93ed63e68124",
    "0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6",
    "0xa230986051d42d7db1a83a163692e82a9b16245e",
    "0x31049544eddbef8502419e232ef58b27a02487ff",
}
SELECTOR_FIRST = {
    "0xecb429d40bde67bac0f3c8806e5a0f402134eb72",
    "0x4e75fa856209c84abf47f5afbb2d4e06dc75dad8",
    "0xf49356718ece3cc8cd6fee3d0ba93385d96dc707",
}

SPECIAL_619B = "0x619b26184ea96b3df7b2da39e36f345876bf03f4"


def log(msg: str) -> None:
    print(msg, flush=True)


def load_env_key(name: str) -> str:
    v = os.environ.get(name, "").strip()
    if v:
        return v
    for env_path in (ROOT / "pump" / ".env", ROOT / "core" / ".env", ROOT / "sniper" / ".env"):
        if not env_path.exists():
            continue
        for line in env_path.read_text().splitlines():
            line = line.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, val = line.split("=", 1)
            if k == name:
                return val.strip().strip('"').strip("'")
    return ""


def load_rpc() -> str:
    for key in ("ALCHEMY_RPC", "PUBLIC_RPC", "RPC_URL"):
        v = load_env_key(key)
        if v and "REPLACE" not in v:
            return v
    raise SystemExit("no RPC in env")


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
            time.sleep((2.0 if getattr(e, "code", None) == 429 else 0.6) * (i + 1))
    raise RuntimeError(f"RPC {method}: {last}")


def rpc_batch(calls: list[tuple[str, list]], retries: int = 6) -> list:
    payload = [{"jsonrpc": "2.0", "id": i, "method": m, "params": p} for i, (m, p) in enumerate(calls)]
    body = json.dumps(payload).encode()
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
            if isinstance(data, list):
                by_id = {row.get("id"): row for row in data}
                return [by_id.get(i, {}) for i in range(len(calls))]
            raise RuntimeError(data)
        except Exception as e:
            last = e
            time.sleep(0.8 * (i + 1))
    raise RuntimeError(f"batch: {last}")


def http_bs(path: str, params=None, retries: int = 8):
    last = None
    for i in range(retries):
        try:
            q = f"?{urllib.parse.urlencode(params)}" if params else ""
            req = urllib.request.Request(
                f"{BLOCKSCOUT}{path}{q}",
                headers={"User-Agent": UA, "Accept": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=40) as resp:
                return json.loads(resp.read())
        except Exception as e:
            last = e
            time.sleep(1.1 * (i + 1))
    raise last


def lab(a: str) -> str:
    return LABELS.get((a or "").lower(), "")


def wei_eth(v) -> float:
    try:
        if isinstance(v, str) and v.startswith("0x"):
            return int(v, 16) / 1e18
        return int(str(v or 0), 0) / 1e18
    except Exception:
        return 0.0


def parse_ts(ts: str | None) -> datetime | None:
    if not ts:
        return None
    try:
        return datetime.fromisoformat(ts.replace("Z", "+00:00"))
    except Exception:
        return None


def block_at_or_before(target: datetime) -> int:
    latest = int(rpc("eth_blockNumber", []), 16)
    lo, hi = 1, latest
    best = latest
    for _ in range(40):
        mid = (lo + hi) // 2
        blk = rpc("eth_getBlockByNumber", [hex(mid), False])
        ts = datetime.fromtimestamp(int(blk["timestamp"], 16), tz=timezone.utc)
        if ts <= target:
            best = mid
            lo = mid + 1
        else:
            hi = mid - 1
    return best


def alchemy_xfers(params: dict, max_pages: int = 40):
    rows = []
    page = 0
    cur = dict(params)
    while page < max_pages:
        page += 1
        res = rpc("alchemy_getAssetTransfers", [cur]) or {}
        rows.extend(res.get("transfers") or [])
        key = res.get("pageKey")
        if not key:
            return rows, page, True
        cur = dict(params)
        cur["pageKey"] = key
        time.sleep(0.05)
    return rows, page, False


def norm_xfer(x: dict) -> dict:
    return {
        "from": (x.get("from") or "").lower(),
        "to": (x.get("to") or "").lower(),
        "eth": float(x.get("value") or 0),
        "hash": x.get("hash"),
        "ts": (x.get("metadata") or {}).get("blockTimestamp"),
        "block": x.get("blockNum"),
        "category": x.get("category"),
        "asset": x.get("asset"),
    }


def selector(input_hex: str | None) -> str:
    if not input_hex:
        return ""
    h = input_hex.lower()
    return h[:10] if h.startswith("0x") and len(h) >= 10 else ""


def book_of(first_from: str) -> str:
    a = (first_from or "").lower()
    if a in SLEEPER_FIRST:
        return "sleeper"
    if a in INDUSTRIAL_FIRST:
        return "industrial"
    if a in SELECTOR_FIRST:
        return "selector"
    if a == RELAY or "lifi" in lab(a).lower():
        return "c715-class"
    return "unknown"


def classify_dest(dest: str, leftover_ts: str | None, candidate: str) -> dict:
    dest = dest.lower()
    candidate = candidate.lower()
    info = {}
    try:
        info = http_bs(f"/addresses/{dest}") or {}
    except Exception as e:
        info = {"error": str(e)}
    bal = wei_eth(info.get("coin_balance"))
    methods = defaultdict(int)
    spray = []
    rearms = []
    rotates = []
    instant = []
    dafc = []
    c715 = []
    fat_caf = []
    leftover_dt = parse_ts(leftover_ts)
    params = {"filter": "from"}
    pages = 0
    for _ in range(6):
        data = http_bs(f"/addresses/{dest}/transactions", params)
        items = data.get("items") or []
        pages += 1
        if not items:
            break
        stop = False
        for it in items:
            ts = it.get("timestamp")
            dt = parse_ts(ts)
            if leftover_dt and dt and dt < leftover_dt:
                stop = True
                continue
            if leftover_dt and dt and (dt - leftover_dt).total_seconds() > 180:
                continue
            status = str(it.get("status") or "ok").lower()
            if status in ("error", "failed", "0"):
                continue
            m = (it.get("method") or "") or "transfer"
            methods[m.split("(")[0][:40]] += 1
            val = wei_eth(it.get("value"))
            to = ((it.get("to") or {}) if isinstance(it.get("to"), dict) else {}).get("hash") or ""
            to = (to or "").lower()
            created = ((it.get("created_contract") or {}) if isinstance(it.get("created_contract"), dict) else {}).get("hash")
            if m in ("nativeDist", "nativeDistribute", "0xb1902e28") or "nativedist" in m.lower():
                if 0.08 <= val <= 0.25:
                    dafc.append({"ts": ts, "eth": round(val, 4), "to": to})
            if to == INSTANT or created or m in ("launchToken",):
                if 3.4 <= val <= 4.0 or abs(val - 0.1323) < 0.0004:
                    instant.append({"ts": ts, "eth": round(val, 6), "method": m, "to": to or created})
            if abs(val - 0.1323) < 0.0004 and (to == INSTANT or created):
                c715.append({"ts": ts, "eth": round(val, 6), "to": to})
            if to == RELAY or "lifi" in m.lower() or "relay" in m.lower():
                c715.append({"ts": ts, "eth": round(val, 4), "to": to, "method": m})
            if to == CAF and val >= MIN_ETH and "exactinput" in m.lower():
                fat_caf.append({"ts": ts, "eth": round(val, 4), "method": m})
            if 0.05 <= val <= 0.80 and to and to not in INFRA:
                spray.append({"ts": ts, "eth": round(val, 4), "to": to})
            if 3.0 <= val < 8.0 and to and to not in INFRA:
                rec = {"ts": ts, "eth": round(val, 4), "to": to, "label": lab(to)}
                if to == candidate:
                    rearms.append(rec)
                else:
                    rotates.append(rec)
        nxt = data.get("next_page_params")
        if stop or not nxt:
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)

    cls = "unknown"
    if c715:
        cls = "c715-class"
    elif dafc:
        cls = "dafc"
    elif instant and not fat_caf:
        cls = "instant"
    elif rearms:
        cls = "re-arm hopper"
    elif rotates and fat_caf:
        cls = "rotation+self-print"
    elif rotates:
        cls = "possible rotation"
    elif len(spray) >= 10:
        cls = "spray dispatcher"
    elif fat_caf:
        cls = "also-leader"

    return {
        "dest": dest,
        "label": lab(dest),
        "balance_eth": round(bal, 6),
        "is_contract": info.get("is_contract"),
        "class": cls,
        "methods": dict(sorted(methods.items(), key=lambda x: -x[1])[:12]),
        "rearms": rearms[:6],
        "rotates": rotates[:8],
        "spray_n": len(spray),
        "spray_sample": spray[:8],
        "instant": instant[:6],
        "dafc": dafc[:4],
        "c715": c715[:4],
        "fat_caf": fat_caf[:6],
        "pages": pages,
    }


def first_fund(addr: str) -> dict | None:
    rows, pages, exh = alchemy_xfers(
        {
            "fromBlock": "0x0",
            "toBlock": "latest",
            "toAddress": addr,
            "category": ["external"],
            "excludeZeroValue": True,
            "order": "asc",
            "maxCount": "0x64",
            "withMetadata": True,
        },
        max_pages=8,
    )
    fat = []
    for x in rows:
        r = norm_xfer(x)
        if r["eth"] < MIN_ETH:
            continue
        if r["from"] in INFRA or r["from"] == addr.lower():
            continue
        fat.append(r)
    if not fat:
        return {"exhausted": exh, "pages": pages, "first": None, "ins": []}
    first = fat[0]
    return {
        "exhausted": exh,
        "pages": pages,
        "first": {**first, "label": lab(first["from"]), "book": book_of(first["from"])},
        "ins": [{**r, "label": lab(r["from"])} for r in fat[:12]],
    }


def leftover_outs(addr: str, from_block: str) -> list[dict]:
    rows, _, _ = alchemy_xfers(
        {
            "fromBlock": from_block,
            "toBlock": "latest",
            "fromAddress": addr,
            "category": ["external"],
            "excludeZeroValue": True,
            "order": "desc",
            "maxCount": "0x64",
            "withMetadata": True,
        },
        max_pages=6,
    )
    outs = []
    for x in rows:
        r = norm_xfer(x)
        if r["eth"] < MIN_ETH:
            continue
        if r["to"] in INFRA:
            continue
        outs.append({**r, "label": lab(r["to"])})
    outs.sort(key=lambda r: r.get("ts") or "", reverse=True)
    return outs


def main():
    as_of = datetime.now(timezone.utc)
    log(f"as_of {as_of.isoformat()}  rpc_host_ok={('alchemy.com' in RPC) or ('robinhood' in RPC)}")
    start_block = block_at_or_before(WINDOW_START)
    start_hex = hex(start_block)
    blk = rpc("eth_getBlockByNumber", [start_hex, False])
    start_ts = datetime.fromtimestamp(int(blk["timestamp"], 16), tz=timezone.utc)
    log(f"window start block {start_block} {start_ts.isoformat()}")

    raw, pages, exh = alchemy_xfers(
        {
            "fromBlock": start_hex,
            "toBlock": "latest",
            "toAddress": CAF,
            "category": ["external"],
            "excludeZeroValue": True,
            "order": "desc",
            "maxCount": "0x3e8",
            "withMetadata": True,
        },
        max_pages=20,
    )
    fat = [norm_xfer(x) for x in raw if float(x.get("value") or 0) >= MIN_ETH]
    log(f"alchemy to caf681: xfers={len(raw)} ge3={len(fat)} pages={pages} exh={exh}")

    hashes = [r["hash"] for r in fat if r.get("hash")]
    methods = {}
    for i in range(0, len(hashes), 20):
        chunk = hashes[i : i + 20]
        rows = rpc_batch([("eth_getTransactionByHash", [h]) for h in chunk])
        for h, row in zip(chunk, rows):
            tx = (row or {}).get("result") or {}
            methods[h.lower()] = selector(tx.get("input"))
        time.sleep(0.05)

    by_from = defaultdict(list)
    for r in fat:
        sel = methods.get((r.get("hash") or "").lower(), "")
        r["selector"] = sel
        r["is_exact_input_single"] = sel == EXACT_INPUT_SINGLE
        r["label"] = lab(r["from"])
        by_from[r["from"]].append(r)

    senders = []
    for frm, txs in sorted(by_from.items(), key=lambda kv: -len(kv[1])):
        eis = [t for t in txs if t["is_exact_input_single"]]
        senders.append(
            {
                "from": frm,
                "label": lab(frm),
                "excluded": frm in EXCLUSION,
                "n_ge3": len(txs),
                "n_exactInputSingle": len(eis),
                "eth_min": round(min(t["eth"] for t in txs), 4),
                "eth_max": round(max(t["eth"] for t in txs), 4),
                "first_ts": min((t.get("ts") or "") for t in txs),
                "last_ts": max((t.get("ts") or "") for t in txs),
                "other_selectors": sorted({t["selector"] for t in txs if not t["is_exact_input_single"] and t["selector"]}),
                "txs": txs,
            }
        )

    candidates = [s for s in senders if not s["excluded"] and s["n_exactInputSingle"] > 0]
    log(f"distinct from={len(senders)} excluded={sum(1 for s in senders if s['excluded'])} candidates={len(candidates)}")
    for s in senders:
        tag = "DROP" if s["excluded"] else ("CAND" if s["n_exactInputSingle"] else "other")
        log(
            f"  {tag:5} {s['from']} {s['label']:10} n={s['n_ge3']:3} eis={s['n_exactInputSingle']:3} "
            f"{s['eth_min']:.2f}-{s['eth_max']:.2f} {s['last_ts']}"
        )

    profiles = {}
    to_profile = [s["from"] for s in candidates]
    if SPECIAL_619B not in to_profile:
        to_profile.append(SPECIAL_619B)

    for addr in to_profile:
        log(f"\n== profile {addr} {lab(addr)}")
        try:
            info = http_bs(f"/addresses/{addr}") or {}
        except Exception as e:
            info = {"error": str(e)}
        bal = wei_eth(info.get("coin_balance"))
        outs = leftover_outs(addr, start_hex)
        # 619b: also look earlier than Aug 14 for last hop
        if addr == SPECIAL_619B and not outs:
            outs = leftover_outs(addr, "0x0")
        dest_classes = []
        seen_dest = set()
        for o in outs[:8]:
            d = o["to"]
            if d in seen_dest:
                continue
            seen_dest.add(d)
            log(f"  leftover {o['ts']} {o['eth']:.3f} -> {d} {o['label']}")
            dest_classes.append({"leftover": o, **classify_dest(d, o.get("ts"), addr)})
            log(f"    class={dest_classes[-1]['class']} spray_n={dest_classes[-1]['spray_n']} rearms={len(dest_classes[-1]['rearms'])}")
        fund = first_fund(addr)
        first = (fund or {}).get("first")
        if first:
            log(f"  FIRST ≥3 in {first['ts']} {first['eth']:.3f} from {first['from']} {first['label']} book={first['book']}")
        else:
            log("  no non-infra ≥3 first-fund")
        profiles[addr] = {
            "address": addr,
            "label": lab(addr),
            "balance_eth": round(bal, 6),
            "is_contract": info.get("is_contract"),
            "leftover_outs": outs,
            "dests": dest_classes,
            "first_fund": fund,
        }

    out = {
        "as_of": as_of.isoformat(),
        "window_start": WINDOW_START.isoformat(),
        "start_block": start_block,
        "start_block_ts": start_ts.isoformat(),
        "alchemy_pages": pages,
        "alchemy_exhausted": exh,
        "n_ge3_to_caf681": len(fat),
        "senders": [{k: v for k, v in s.items() if k != "txs"} | {"txs": s["txs"][:20]} for s in senders],
        "candidates": [s["from"] for s in candidates],
        "profiles": profiles,
    }
    path = OUT / "census.json"
    path.write_text(json.dumps(out, indent=2))
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
