#!/usr/bin/env python3
"""Stealth-distributor desk: dafc (RH) + 79fc (Base twin).

Maps how one-off deployers are funded, how leftover ETH is swept, and how
fresh trader wallets get ETH — including optional relay hops.
"""
from __future__ import annotations

import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = HERE / "out"
OUT.mkdir(parents=True, exist_ok=True)

UA = "degen-dafc-trace/1.0"
RH_BS = "https://robinhoodchain.blockscout.com/api/v2"
BASE_BS = "https://base.blockscout.com/api/v2"
ARKHAM = "https://api.arkm.com"

DAFC = "0xdafc3ca22992e08229885f59af0201c3dcfcc8f4"
X79 = "0x79fc35db9f8cf4a9d5b89ddf663f77eee3cdc33a"
C915 = "0xc915f7d3f82318d315b97e1e43414affe8c7a384"
B948 = "0xb9484a15beb7928896f624c1071561810b2b1421"
CREATOR = "0x98216f8524dee8e4aa08ba291e2cf6e8134e7d48"

PONS_FACTORY = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
PONS_LAUNCHED = "0x1461370115e1c2be79cb529f8cfcbd11316e789d9c6099fc83417b0b4c48c62a"
INSTANT_LAUNCHER = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
INSTANT_LAUNCHED = "0x3b3d2bafdcae274a232217e1f80ee4305d3af6aa25c8b14b1681bd68d18042a4"
RELAY_ROUTER = "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f"
UNI_ROUTER = "0xcaf681a66d020601342297493863e78c959e5cb2"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"

SEL_STEALTH = "2ddb54af"  # stealthDistribute(address,address[],uint256[])
SEL_COLLECT_ERC20 = "a12ef25e"  # collect(address,address)
SEL_COLLECT_NATIVE = "a2a1cf85"  # collectNative(address)
SEL_NATIVE_DIST = "b1902e28"  # payable native batch (decoded empirically)
SEL_RESCUE = "4fdf5d1d"
SEL_PAUSE = "8456cb59"
SEL_UNPAUSE = "3f4ba83a"

EVT_DISTRIBUTE = "0xcc27ae92d0cb1b1cee817e78e1fd2d4aaf4b6fceecf8400f074698578a83c9be"
# Collected(address indexed token, address indexed from, address indexed to, uint256)
# filled from first log if needed
EVT_COLLECTED_PREFIX = "0x79f14dbc"

METHOD_NAMES = {
    SEL_STEALTH: "stealthDistribute",
    SEL_COLLECT_ERC20: "collect",
    SEL_COLLECT_NATIVE: "collectNative",
    SEL_NATIVE_DIST: "nativeDistribute",
    SEL_RESCUE: "rescue",
    SEL_PAUSE: "pause",
    SEL_UNPAUSE: "unpause",
}

INFRA = {
    PONS_FACTORY, INSTANT_LAUNCHER, RELAY_ROUTER, UNI_ROUTER, WETH, DAFC, X79,
    "0x0000000000000000000000000000000000000000",
    "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0",
    "0x23f8209572b4a1c2ad88a42749e830791fb027f1",
    "0x8366a39cc670b4001a1121b8f6a443a643e40951",
    "0x58daec3116aae6d93017baaea7749052e8a04fa7",
    "0x000000e200088d55c39a11f609e5f667729ad49b",
    "0x736d76699c26d0d966744cae304c000d471f7f35",
    "0x425ef5986d221d99a39b98b31ff6e10f66148cf5",
}

ONEOFF = {
    "0x8e5461994384861a7d2ff6c0984a1c07dd01cc99": "8e54",
    "0xb2bf4baebad8930945c98c4e6033117bfb20937a": "b2bf",
    "0xe12b56419f23f571810c1f30709d3e66fbf893fe": "e12b",
    "0x93a7b03eb0eb95db7cf24babbdd87a43dfb8e74b": "93a7",
    "0xf30029412c43db46c5b31bef9067c6a1014e5256": "f300",
    "0x884f5129095116f0367dfa41af1c495e6b0bbdc2": "884f",
    "0x1556782f1e08f7fc201727fae3e1fe9e16a15ec0": "155678",
    "0xbb99ae1d46bcb625c45d77fd1e5fefe4fb4a6cb0": "bb99",
}

SEEDS = {"79fc": X79, "dafc": DAFC, "c915": C915, "b948": B948, "creator": CREATOR}


def log(msg: str) -> None:
    print(msg, flush=True)


def load_env() -> dict[str, str]:
    env: dict[str, str] = {}
    for p in (ROOT / "core" / ".env", ROOT / "sniper" / ".env"):
        if not p.exists():
            continue
        for line in p.read_text().splitlines():
            line = line.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, v = line.split("=", 1)
            env.setdefault(k, v.strip().strip('"').strip("'"))
    env.update({k: v for k, v in os.environ.items() if v})
    return env


ENV = load_env()
RH_RPC = ENV.get("ALCHEMY_RPC") or "https://rpc.mainnet.chain.robinhood.com"
BASE_RPC = "https://mainnet.base.org"


def rpc(url: str, method: str, params: list, retries: int = 8, timeout: int = 90):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                url, data=body,
                headers={"Content-Type": "application/json", "User-Agent": UA},
            )
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                data = json.loads(resp.read())
            if data.get("error"):
                raise RuntimeError(data["error"])
            return data.get("result")
        except Exception as e:
            last = e
            time.sleep((2.0 if getattr(e, "code", None) == 429 else 0.4) * (i + 1))
    raise RuntimeError(f"RPC {method}: {last}")


def rpc_batch(url: str, calls: list[tuple[str, list]], retries: int = 6) -> list:
    payload = [{"jsonrpc": "2.0", "id": i, "method": m, "params": p} for i, (m, p) in enumerate(calls)]
    body = json.dumps(payload).encode()
    last = None
    for attempt in range(retries):
        try:
            req = urllib.request.Request(
                url, data=body,
                headers={"Content-Type": "application/json", "User-Agent": UA},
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


def http_json(url: str, headers: dict | None = None, retries: int = 6):
    last = None
    hdrs = {"User-Agent": UA, "Accept": "application/json"}
    if headers:
        hdrs.update(headers)
    for i in range(retries):
        try:
            req = urllib.request.Request(url, headers=hdrs)
            with urllib.request.urlopen(req, timeout=45) as resp:
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            last = e
            if e.code in (401, 403):
                raise
            if e.code == 404:
                return None
            time.sleep(float(e.headers.get("Retry-After") or (1.2 * (i + 1))))
        except Exception as e:
            last = e
            time.sleep(0.4 * (i + 1))
    raise RuntimeError(f"HTTP {url}: {last}")


def bs_pages(base: str, path: str, max_pages: int = 200):
    params = None
    for n in range(max_pages):
        q = f"?{urllib.parse.urlencode(params)}" if params else ""
        data = http_json(f"{base}{path}{q}") or {}
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        if not nxt or not items:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)
        if (n + 1) % 20 == 0:
            log(f"    … {path} page {n + 1}")


def wei_eth(v) -> float:
    if v is None:
        return 0.0
    s = str(v)
    try:
        return int(s, 16) / 1e18 if s.startswith("0x") else int(s) / 1e18
    except Exception:
        return 0.0


def parse_ts(ts) -> datetime | None:
    if not ts:
        return None
    if isinstance(ts, (int, float)):
        return datetime.fromtimestamp(float(ts), tz=timezone.utc)
    try:
        return datetime.fromisoformat(str(ts).replace("Z", "+00:00"))
    except Exception:
        return None


def topic_addr(topic: str) -> str:
    return ("0x" + topic[-40:]).lower()


def pad_addr(addr: str) -> str:
    return "0x" + addr.lower().replace("0x", "").rjust(64, "0")


def a(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or "").lower()
    return (x or "").lower()


def sel_of(inp: str) -> str:
    h = (inp or "").lower().replace("0x", "")
    return h[:8] if len(h) >= 8 else ""


def decode_address_word(word: str) -> str:
    w = word.lower().replace("0x", "").rjust(64, "0")
    return "0x" + w[-40:]


def decode_uint(word: str) -> int:
    w = word.lower().replace("0x", "").rjust(64, "0")
    return int(w, 16)


def words(data_hex: str) -> list[str]:
    h = data_hex.lower().replace("0x", "")
    if len(h) % 64:
        h = h + "0" * (64 - len(h) % 64)
    return [h[i : i + 64] for i in range(0, len(h), 64)] if h else []


def decode_address_uint_arrays(data_hex: str, skip_words: int = 0) -> tuple[list[str], list[int]]:
    """ABI-decode (address[], uint256[]) starting at skip_words (after static args)."""
    ws = words(data_hex)
    if len(ws) < skip_words + 2:
        return [], []
    off1 = decode_uint(ws[skip_words]) // 32
    off2 = decode_uint(ws[skip_words + 1]) // 32
    if off1 >= len(ws) or off2 >= len(ws):
        return [], []
    n1 = decode_uint(ws[off1])
    n2 = decode_uint(ws[off2])
    addrs = [decode_address_word(ws[off1 + 1 + i]) for i in range(n1) if off1 + 1 + i < len(ws)]
    amts = [decode_uint(ws[off2 + 1 + i]) for i in range(n2) if off2 + 1 + i < len(ws)]
    return addrs, amts


def decode_call(inp: str) -> dict:
    h = (inp or "").lower()
    if h.startswith("0x"):
        h = h[2:]
    sel = h[:8]
    data = h[8:]
    out: dict = {"sel": sel, "name": METHOD_NAMES.get(sel, sel)}
    try:
        if sel == SEL_COLLECT_NATIVE:
            ws = words(data)
            out["to"] = decode_address_word(ws[0]) if ws else None
        elif sel == SEL_COLLECT_ERC20:
            ws = words(data)
            out["token"] = decode_address_word(ws[0]) if ws else None
            out["to"] = decode_address_word(ws[1]) if len(ws) > 1 else None
        elif sel == SEL_STEALTH:
            ws = words(data)
            out["token"] = decode_address_word(ws[0]) if ws else None
            addrs, amts = decode_address_uint_arrays(data, skip_words=1)
            out["recipients"] = [{"to": a, "wei": n, "eth": n / 1e18} for a, n in zip(addrs, amts)]
        elif sel == SEL_NATIVE_DIST:
            addrs, amts = decode_address_uint_arrays(data, skip_words=0)
            out["recipients"] = [{"to": a, "wei": n, "eth": n / 1e18} for a, n in zip(addrs, amts)]
        elif sel == SEL_RESCUE:
            ws = words(data)
            out["token"] = decode_address_word(ws[0]) if ws else None
            out["to"] = decode_address_word(ws[1]) if len(ws) > 1 else None
    except Exception as e:
        out["decode_error"] = str(e)
    return out


def get_logs(url: str, address: str, topics: list, from_block: int, to_block: int) -> list:
    out = []
    cur = from_block
    chunk = 80_000
    while cur <= to_block:
        end = min(cur + chunk - 1, to_block)
        try:
            logs = rpc(
                url,
                "eth_getLogs",
                [{"address": address, "fromBlock": hex(cur), "toBlock": hex(end), "topics": topics}],
            )
        except Exception as e:
            if chunk > 2_000:
                chunk = max(2_000, chunk // 2)
                log(f"    getLogs {cur}-{end} fail ({e}); chunk={chunk}")
                continue
            raise
        out.extend(logs or [])
        cur = end + 1
        time.sleep(0.03)
    return out


def load_instant_roster() -> set[str]:
    p = ROOT / "research" / "instant-deployers" / "cluster-watch" / "roster.json"
    addrs = set()
    if not p.exists():
        return addrs
    data = json.loads(p.read_text())
    for key in ("hubs", "seeds", "siblings"):
        for row in data.get(key) or []:
            a = (row.get("address") or "").lower()
            if a:
                addrs.add(a)
            via = (row.get("via_hub") or "").lower()
            if via:
                addrs.add(via)
    return addrs


def arkham_intel(addr: str) -> dict | None:
    key = ENV.get("ARKHAM_API_KEY", "").strip()
    if not key:
        return None
    try:
        return http_json(
            f"{ARKHAM}/intelligence/address/{addr}",
            headers={"API-Key": key},
        )
    except Exception as e:
        log(f"  arkham {addr[:10]} skip: {e}")
        return None


def profile_eoa(addr: str, max_tx_pages: int = 40) -> dict:
    info = http_json(f"{RH_BS}/addresses/{addr}") or {}
    ctr = http_json(f"{RH_BS}/addresses/{addr}/counters") or {}
    txs = []
    for it in bs_pages(RH_BS, f"/addresses/{addr}/transactions", max_pages=max_tx_pages):
        txs.append(it)
    txs_sorted = sorted(txs, key=lambda t: t.get("timestamp") or "")
    first = txs_sorted[0] if txs_sorted else None
    last = txs_sorted[-1] if txs_sorted else None
    methods = Counter((t.get("method") or sel_of(t.get("raw_input") or t.get("decoded_input") or "") or "?") for t in txs)
    native_in = []
    native_out = []
    for t in txs:
        val = wei_eth(t.get("value"))
        if val <= 0:
            continue
        frm, to = a(t.get("from")), a(t.get("to"))
        row = {
            "ts": t.get("timestamp"),
            "eth": val,
            "from": frm,
            "to": to,
            "method": t.get("method"),
            "hash": t.get("hash"),
        }
        if to == addr.lower() and frm != addr.lower():
            native_in.append(row)
        elif frm == addr.lower() and to != addr.lower():
            native_out.append(row)
    internals = []
    for it in bs_pages(RH_BS, f"/addresses/{addr}/internal-transactions", max_pages=20):
        internals.append(
            {
                "ts": it.get("timestamp"),
                "eth": wei_eth(it.get("value")),
                "from": a(it.get("from")),
                "to": a(it.get("to")),
                "type": it.get("type"),
            }
        )
    return {
        "addr": addr.lower(),
        "is_contract": info.get("is_contract"),
        "eth": wei_eth(info.get("coin_balance")),
        "counters": ctr,
        "n_txs_fetched": len(txs),
        "first_tx": {
            "ts": first.get("timestamp") if first else None,
            "from": a(first.get("from")) if first else None,
            "to": a(first.get("to")) if first else None,
            "method": first.get("method") if first else None,
            "eth": wei_eth(first.get("value")) if first else 0,
            "hash": first.get("hash") if first else None,
        } if first else None,
        "last_tx": {
            "ts": last.get("timestamp") if last else None,
            "method": last.get("method") if last else None,
            "eth": wei_eth(last.get("value")) if last else 0,
        } if last else None,
        "methods": methods.most_common(15),
        "native_in_top": sorted(native_in, key=lambda r: -r["eth"])[:12],
        "native_out_top": sorted(native_out, key=lambda r: -r["eth"])[:12],
        "native_in_sum": sum(r["eth"] for r in native_in),
        "native_out_sum": sum(r["eth"] for r in native_out),
        "internal_in": [
            i for i in internals if i["to"] == addr.lower() and i["eth"] > 0
        ][:20],
        "internal_out": [
            i for i in internals if i["from"] == addr.lower() and i["eth"] > 0
        ][:20],
    }


def token_summary(addr: str, max_pages: int = 40) -> dict:
    tokens: dict[str, dict] = {}
    n = 0
    for it in bs_pages(RH_BS, f"/addresses/{addr}/token-transfers", max_pages=max_pages):
        n += 1
        tok = it.get("token") or {}
        taddr = (tok.get("address_hash") or tok.get("address") or "").lower()
        if not taddr:
            continue
        rec = tokens.setdefault(
            taddr,
            {
                "symbol": tok.get("symbol"),
                "name": tok.get("name"),
                "n": 0,
                "first": it.get("timestamp"),
                "last": it.get("timestamp"),
                "methods": Counter(),
            },
        )
        rec["n"] += 1
        rec["last"] = it.get("timestamp")
        if it.get("timestamp") and (not rec["first"] or it["timestamp"] < rec["first"]):
            rec["first"] = it.get("timestamp")
        rec["methods"][(it.get("method") or "?")] += 1
    top = sorted(
        ({"token": k, **{kk: vv if not isinstance(vv, Counter) else vv.most_common(4) for kk, vv in v.items()}} for k, v in tokens.items()),
        key=lambda r: -r["n"],
    )
    return {"n_xfers": n, "n_tokens": len(tokens), "top": top[:40]}


def main() -> None:
    log("== load chain head / creation ==")
    latest = int(rpc(RH_RPC, "eth_blockNumber", []), 16)
    creation = rpc(RH_RPC, "eth_getTransactionByHash", [
        "0x8d7440e62ea674158015128239602adf9e8ef015821c4d860e1d028910ff9bc2"
    ])
    created_block = int(creation["blockNumber"], 16)
    created_from = (creation.get("from") or "").lower()
    log(f"  dafc created block {created_block} by {created_from}  head={latest}")

    code_dafc = rpc(RH_RPC, "eth_getCode", [DAFC, "latest"])
    code_79 = rpc(BASE_RPC, "eth_getCode", [X79, "latest"])
    same_code = code_dafc == code_79
    log(f"  bytecode identical RH dafc vs Base 79fc: {same_code}  bytes={(len(code_dafc)-2)//2}")

    instant = load_instant_roster()
    log(f"  instant roster addrs: {len(instant)}")

    log("\n== page ALL dafc txs ==")
    dafc_txs = []
    for it in bs_pages(RH_BS, f"/addresses/{DAFC}/transactions", max_pages=250):
        inp = ""
        dec = it.get("decoded_input")
        if isinstance(dec, dict):
            inp = (dec.get("method_id") or "") + ""
        raw = it.get("raw_input") or it.get("rawInput") or ""
        method = it.get("method") or ""
        sel = sel_of(raw) or sel_of(inp)
        if not sel and method:
            # reverse from known names
            for k, v in METHOD_NAMES.items():
                if method == v or method.lower() == v.lower():
                    sel = k
                    break
        dafc_txs.append(
            {
                "hash": (it.get("hash") or "").lower(),
                "ts": it.get("timestamp"),
                "from": a(it.get("from")),
                "method": method or METHOD_NAMES.get(sel, sel),
                "sel": sel,
                "eth": wei_eth(it.get("value")),
                "status": it.get("status"),
                "block": it.get("block_number") or it.get("block"),
            }
        )
    log(f"  fetched {len(dafc_txs)} dafc txs")
    by_sel = Counter(t["sel"] or t["method"] for t in dafc_txs)
    log(f"  methods: {by_sel.most_common(12)}")

    # Need raw input for distributes — Blockscout list often omits it.
    dist_hashes = [t["hash"] for t in dafc_txs if t["sel"] in (SEL_NATIVE_DIST, SEL_STEALTH) or t["method"] in ("nativeDistribute", "stealthDistribute", "0xb1902e28")]
    # also treat unknown 0xb1902e28 method strings
    dist_hashes = [t["hash"] for t in dafc_txs if (t["sel"] == SEL_NATIVE_DIST or t["method"] in ("0xb1902e28", "nativeDistribute", "stealthDistribute") or t["sel"] == SEL_STEALTH)]
    collect_hashes = [t["hash"] for t in dafc_txs if t["sel"] == SEL_COLLECT_NATIVE or t["method"] == "collectNative"]
    log(f"  native/erc20 distribute txs: {len(dist_hashes)}  collectNative: {len(collect_hashes)}")

    log("\n== fetch + decode distribute/collect calldata ==")
    need = list(dict.fromkeys(dist_hashes + collect_hashes))
    decoded_txs = {}
    for i in range(0, len(need), 80):
        chunk = need[i : i + 80]
        results = rpc_batch(RH_RPC, [("eth_getTransactionByHash", [h]) for h in chunk])
        for h, tx in zip(chunk, results):
            if not tx:
                continue
            inp = tx.get("input") or "0x"
            d = decode_call(inp)
            d["hash"] = h
            d["from"] = (tx.get("from") or "").lower()
            d["value_eth"] = wei_eth(tx.get("value"))
            d["block"] = int(tx.get("blockNumber"), 16) if tx.get("blockNumber") else None
            decoded_txs[h] = d
        log(f"    decoded {min(i+80, len(need))}/{len(need)}")
        time.sleep(0.05)

    # Attach timestamps
    ts_by_hash = {t["hash"]: t["ts"] for t in dafc_txs}
    for h, d in decoded_txs.items():
        d["ts"] = ts_by_hash.get(h)

    native_dist = [d for d in decoded_txs.values() if d.get("sel") == SEL_NATIVE_DIST]
    stealth = [d for d in decoded_txs.values() if d.get("sel") == SEL_STEALTH]
    collects = [d for d in decoded_txs.values() if d.get("sel") == SEL_COLLECT_NATIVE]
    log(f"  decoded nativeDist={len(native_dist)} stealth={len(stealth)} collectNative={len(collects)}")
    if native_dist:
        sample = native_dist[0]
        log(f"  nativeDist sample recips={len(sample.get('recipients') or [])} from={sample['from'][:12]} value={sample['value_eth']:.4f}")

    # Recipients / callers
    recip_eth: dict[str, float] = defaultdict(float)
    recip_n: Counter = Counter()
    recip_from: dict[str, Counter] = defaultdict(Counter)
    caller_eth: dict[str, float] = defaultdict(float)
    caller_n: Counter = Counter()
    caller_recips: dict[str, int] = defaultdict(int)
    for d in native_dist:
        caller_n[d["from"]] += 1
        caller_eth[d["from"]] += d.get("value_eth") or 0
        for r in d.get("recipients") or []:
            recip_eth[r["to"]] += r["eth"]
            recip_n[r["to"]] += 1
            recip_from[r["to"]][d["from"]] += 1
            caller_recips[d["from"]] += 1

    collect_from_eth: dict[str, float] = defaultdict(float)
    collect_to_eth: dict[str, float] = defaultdict(float)
    collect_pairs: Counter = Counter()
    for d in collects:
        to = d.get("to") or ""
        collect_from_eth[d["from"]] += d.get("value_eth") or 0
        collect_to_eth[to] += d.get("value_eth") or 0
        collect_pairs[(d["from"], to)] += 1

    log(f"  unique nativeDist recipients: {len(recip_n)}")
    log(f"  unique nativeDist callers: {len(caller_n)}")
    log(f"  unique collectNative sweepers: {len(collect_from_eth)}  sinks: {len(collect_to_eth)}")

    log("\n== Pons launches since dafc creation (intersect later) ==")
    pons = []
    cur = created_block
    chunk = 80_000
    while cur <= latest:
        end = min(cur + chunk - 1, latest)
        try:
            logs = rpc(
                RH_RPC,
                "eth_getLogs",
                [{
                    "address": PONS_FACTORY,
                    "fromBlock": hex(cur),
                    "toBlock": hex(end),
                    "topics": [PONS_LAUNCHED],
                }],
            )
        except Exception as e:
            if chunk > 5_000:
                chunk = max(5_000, chunk // 2)
                log(f"    pons {cur}-{end} fail; chunk={chunk} {e}")
                continue
            raise
        for lg in logs or []:
            topics = lg.get("topics") or []
            if len(topics) < 3:
                continue
            pons.append(
                {
                    "tx": (lg.get("transactionHash") or "").lower(),
                    "block": int(lg.get("blockNumber"), 16),
                    "token": topic_addr(topics[1]),
                    "deployer": topic_addr(topics[2]),
                }
            )
        log(f"    pons {cur}-{end}: {len(logs or [])} (total {len(pons)})")
        cur = end + 1
        time.sleep(0.03)
    pons_by_dep: dict[str, list] = defaultdict(list)
    for p in pons:
        pons_by_dep[p["deployer"]].append(p)
    log(f"  pons launches: {len(pons)} unique deployers {len(pons_by_dep)}")

    recip_set = set(recip_n)
    collect_from_set = set(collect_from_eth)
    collect_to_set = set(collect_to_eth)
    caller_set = set(caller_n)

    dep_also_recip = sorted(recip_set & set(pons_by_dep), key=lambda x: -recip_eth[x])
    dep_also_sweeper = sorted(collect_from_set & set(pons_by_dep), key=lambda x: -collect_from_eth[x])
    dep_also_caller = sorted(caller_set & set(pons_by_dep), key=lambda x: -caller_eth[x])
    log(f"  deployers that received nativeDist: {len(dep_also_recip)}")
    log(f"  deployers that swept collectNative: {len(dep_also_sweeper)}")
    log(f"  deployers that called nativeDist: {len(dep_also_caller)}")

    instant_hits = {
        "recip": sorted(recip_set & instant),
        "caller": sorted(caller_set & instant),
        "sweep": sorted(collect_from_set & instant),
        "sink": sorted(collect_to_set & instant),
    }
    oneoff_hits = {
        k: sorted(s & set(ONEOFF))
        for k, s in {
            "recip": recip_set,
            "caller": caller_set,
            "sweep": collect_from_set,
            "sink": collect_to_set,
        }.items()
    }
    log(f"  instant overlap recip={len(instant_hits['recip'])} caller={len(instant_hits['caller'])} sweep={len(instant_hits['sweep'])}")
    log(f"  oneoff-ring overlap recip={oneoff_hits['recip']} sweep={oneoff_hits['sweep']}")

    log("\n== c915 + first-funder (abb2) + b948 + creator ==")
    c915_p = profile_eoa(C915, max_tx_pages=5)
    first_from = (c915_p.get("first_tx") or {}).get("from")
    log(f"  c915 first-from {first_from} eth={(c915_p.get('first_tx') or {}).get('eth')}")
    abb2_p = profile_eoa(first_from, max_tx_pages=30) if first_from else {}
    b948_p = profile_eoa(B948, max_tx_pages=50)
    creator_p = profile_eoa(CREATOR, max_tx_pages=20)

    log("  b948 token summary…")
    b948_tok = token_summary(B948, max_pages=50)
    log(f"  b948 tokens={b948_tok['n_tokens']} xfers={b948_tok['n_xfers']}")

    # Was b948 funded by dafc?
    b948_from_dafc = B948 in recip_set
    b948_swept = B948 in collect_from_set
    b948_called = B948 in caller_set
    log(f"  b948 in nativeDist recip={b948_from_dafc} swept={b948_swept} called_dist={b948_called}")
    if b948_from_dafc:
        log(f"    received {recip_eth[B948]:.4f} ETH over {recip_n[B948]} drips from {dict(recip_from[B948])}")

    # horizon token from c915
    c915_launches = pons_by_dep.get(C915) or []
    horizon = c915_launches[0]["token"] if c915_launches else "0x9b2364357f0b"
    b948_traded_horizon = any(t["token"].startswith(horizon[:10]) or t["token"] == horizon for t in b948_tok["top"])
    log(f"  c915 pons tokens: {c915_launches}")
    log(f"  b948 traded horizon? {b948_traded_horizon}")

    # Tokens b948 traded whose creator received dafc drip OR swept to dafc
    # Need creators of b948 top tokens — look up via pons_by token
    token_to_dep = {p["token"]: p["deployer"] for p in pons}
    b948_affil = []
    for t in b948_tok["top"][:40]:
        dep = token_to_dep.get(t["token"])
        if not dep:
            continue
        flags = []
        if dep in recip_set:
            flags.append("dep_got_drip")
        if dep in collect_from_set:
            flags.append("dep_swept")
        if dep in caller_set:
            flags.append("dep_distributed")
        if dep == C915:
            flags.append("c915")
        if flags:
            b948_affil.append({**t, "deployer": dep, "flags": flags})
    log(f"  b948 tokens affiliated to dafc graph: {len(b948_affil)}")

    log("\n== sample operator wallets (top callers / sinks / sweepers) ==")
    top_callers = sorted(caller_n, key=lambda x: -caller_eth[x])[:12]
    top_sinks = sorted(collect_to_eth, key=lambda x: -collect_to_eth[x])[:12]
    top_sweepers = sorted(collect_from_eth, key=lambda x: -collect_from_eth[x])[:12]
    log("  top nativeDist callers:")
    for c in top_callers:
        log(f"    {c}  n={caller_n[c]} eth={caller_eth[c]:.3f} recips={caller_recips[c]} pons={len(pons_by_dep.get(c) or [])}")
    log("  top collectNative sinks:")
    for c in top_sinks:
        log(f"    {c}  eth={collect_to_eth[c]:.3f} pons={len(pons_by_dep.get(c) or [])}")
    log("  top sweepers:")
    for c in top_sweepers[:8]:
        log(f"    {c}  eth={collect_from_eth[c]:.3f} pons={len(pons_by_dep.get(c) or [])} recip={c in recip_set}")

    # Relays: recipient of nativeDist who later funded a deployer (native out to a pons deployer)
    # For top 30 recipients by eth, check if they funded a deployer.
    log("\n== relay check: top dripped wallets that later fund a deployer ==")
    top_recip = [x for x, _ in recip_n.most_common(40)]
    # also high-eth
    top_recip_eth = sorted(recip_eth, key=lambda x: -recip_eth[x])[:40]
    relay_candidates = list(dict.fromkeys(top_recip + top_recip_eth))
    relays = []
    for addr in relay_candidates[:25]:
        if addr in INFRA or addr in pons_by_dep:
            # itself a deployer — not a relay, it's a funded deployer
            if addr in pons_by_dep:
                continue
        try:
            p = profile_eoa(addr, max_tx_pages=8)
        except Exception as e:
            log(f"    skip {addr[:10]} {e}")
            continue
        funded_deps = []
        for o in p.get("native_out_top") or []:
            if o["to"] in pons_by_dep:
                funded_deps.append(o)
        if funded_deps or (p.get("methods") and any(m == "launchToken" or m[0] == "launchToken" for m in p.get("methods") or [])):
            relays.append(
                {
                    "addr": addr,
                    "drip_eth": recip_eth[addr],
                    "drip_n": recip_n[addr],
                    "first": p.get("first_tx"),
                    "methods": p.get("methods")[:6],
                    "funded_deps": funded_deps[:6],
                    "is_deployer": addr in pons_by_dep,
                }
            )
        time.sleep(0.05)
    log(f"  relay-like among top drips: {len(relays)}")
    for r in relays[:10]:
        log(f"    {r['addr']} drip={r['drip_eth']:.3f} funded={[(x['to'][:10], x['eth']) for x in r['funded_deps']]}")

    log("\n== Base 79fc (same bytecode, same creator) ==")
    base_txs = []
    for it in bs_pages(BASE_BS, f"/addresses/{X79}/transactions", max_pages=20):
        base_txs.append(
            {
                "ts": it.get("timestamp"),
                "from": a(it.get("from")),
                "method": it.get("method"),
                "eth": wei_eth(it.get("value")),
                "hash": it.get("hash"),
            }
        )
    base_callers = Counter(t["from"] for t in base_txs)
    log(f"  base txs fetched {len(base_txs)} unique callers {len(base_callers)}")
    log(f"  base methods {Counter(t['method'] for t in base_txs).most_common(8)}")
    log(f"  base top callers {base_callers.most_common(8)}")

    # Decode a few base nativeDist to compare drip size
    base_decoded = []
    for t in base_txs[:15]:
        if (t.get("method") or "").endswith("b1902e28") or t.get("method") == "0xb1902e28":
            tx = rpc(BASE_RPC, "eth_getTransactionByHash", [t["hash"]])
            d = decode_call(tx.get("input") or "0x")
            d["from"] = (tx.get("from") or "").lower()
            d["value_eth"] = wei_eth(tx.get("value"))
            d["n_recip"] = len(d.get("recipients") or [])
            base_decoded.append(d)
    if base_decoded:
        log(f"  base nativeDist sample n_recip={[d['n_recip'] for d in base_decoded]} values={[round(d['value_eth'],3) for d in base_decoded]}")

    log("\n== Arkham (2 addresses only: contract deployer + c915 funder) ==")
    arkham = {}
    for label, addr in [("creator", CREATOR), ("c915_funder", first_from)]:
        if not addr:
            continue
        info = arkham_intel(addr)
        if not info:
            continue
        arkham[label] = {
            "addr": addr,
            "entity": (info.get("arkhamEntity") or {}).get("name") if isinstance(info.get("arkhamEntity"), dict) else info.get("arkhamEntity"),
            "label": info.get("arkhamLabel") or info.get("populatedTags"),
            "twitter": (info.get("arkhamEntity") or {}).get("twitter") if isinstance(info.get("arkhamEntity"), dict) else None,
            "keys": list(info)[:20],
        }
        log(f"  arkham {label}: entity={arkham[label]['entity']} label={arkham[label]['label']}")

    # Time span
    ts_all = [parse_ts(t["ts"]) for t in dafc_txs if t.get("ts")]
    ts_all = [t for t in ts_all if t]

    # Deployer sweep examples: top 15 sweepers that are pons deployers
    sweeper_deps = []
    for addr in dep_also_sweeper[:20]:
        launches = pons_by_dep[addr]
        sweeper_deps.append(
            {
                "addr": addr,
                "swept_eth": collect_from_eth[addr],
                "n_collect": sum(1 for d in collects if d["from"] == addr),
                "n_pons": len(launches),
                "tokens": [x["token"] for x in launches[:4]],
                "got_drip": addr in recip_set,
                "drip_eth": recip_eth.get(addr, 0),
            }
        )

    funded_deps = []
    for addr in dep_also_recip[:20]:
        funded_deps.append(
            {
                "addr": addr,
                "drip_eth": recip_eth[addr],
                "drip_n": recip_n[addr],
                "from": recip_from[addr].most_common(3),
                "n_pons": len(pons_by_dep[addr]),
                "swept": collect_from_eth.get(addr, 0),
            }
        )

    out = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "contract": {
            "rh": DAFC,
            "base": X79,
            "same_bytecode": same_code,
            "code_bytes": (len(code_dafc) - 2) // 2,
            "deployer": CREATOR,
            "created_block": created_block,
            "abi": {
                "stealthDistribute": "0x2ddb54af stealthDistribute(address,address[],uint256[])",
                "nativeDistribute": "0xb1902e28 payable address[]+uint256[] (native batch)",
                "collectNative": "0xa2a1cf85 collectNative(address)",
                "collect": "0xa12ef25e collect(address,address)",
            },
        },
        "dafc_activity": {
            "n_txs": len(dafc_txs),
            "methods": by_sel.most_common(),
            "first_ts": min(ts_all).isoformat() if ts_all else None,
            "last_ts": max(ts_all).isoformat() if ts_all else None,
            "native_dist_txs": len(native_dist),
            "stealth_txs": len(stealth),
            "collect_txs": len(collects),
            "unique_recipients": len(recip_n),
            "unique_callers": len(caller_n),
            "unique_sweepers": len(collect_from_eth),
            "unique_sinks": len(collect_to_eth),
            "total_native_dist_eth": sum(d.get("value_eth") or 0 for d in native_dist),
            "total_collect_eth": sum(d.get("value_eth") or 0 for d in collects),
        },
        "top_callers": [
            {
                "addr": c,
                "n": caller_n[c],
                "eth": caller_eth[c],
                "recips": caller_recips[c],
                "pons": len(pons_by_dep.get(c) or []),
                "is_instant": c in instant,
                "is_oneoff": ONEOFF.get(c),
            }
            for c in top_callers
        ],
        "top_sinks": [
            {
                "addr": c,
                "eth": collect_to_eth[c],
                "pons": len(pons_by_dep.get(c) or []),
                "is_instant": c in instant,
            }
            for c in top_sinks
        ],
        "top_sweepers": [
            {
                "addr": c,
                "eth": collect_from_eth[c],
                "pons": len(pons_by_dep.get(c) or []),
                "got_drip": c in recip_set,
            }
            for c in top_sweepers
        ],
        "deployer_overlap": {
            "pons_launches_in_window": len(pons),
            "pons_deployers": len(pons_by_dep),
            "deployers_received_drip": len(dep_also_recip),
            "deployers_swept_into_dafc": len(dep_also_sweeper),
            "deployers_called_native_dist": len(dep_also_caller),
            "funded_deps_sample": funded_deps,
            "sweeper_deps_sample": sweeper_deps,
        },
        "desk_overlap": {"instant": instant_hits, "oneoff_ring": oneoff_hits},
        "c915": c915_p,
        "c915_funder": abb2_p,
        "b948": {
            **b948_p,
            "tokens": b948_tok,
            "got_dafc_drip": b948_from_dafc,
            "drip_eth": recip_eth.get(B948, 0),
            "drip_n": recip_n.get(B948, 0),
            "drip_from": recip_from.get(B948, Counter()).most_common(5),
            "swept": b948_swept,
            "called_dist": b948_called,
            "affiliated_tokens": b948_affil[:20],
        },
        "creator_eoa": creator_p,
        "relays": relays,
        "base_79fc": {
            "n_txs_fetched": len(base_txs),
            "callers": base_callers.most_common(12),
            "methods": Counter(t["method"] for t in base_txs).most_common(),
            "native_dist_sample": [
                {"from": d["from"], "eth": d["value_eth"], "n_recip": d["n_recip"]}
                for d in base_decoded
            ],
        },
        "arkham": arkham,
        "seeds": SEEDS,
    }
    dest = OUT / "dafc_trace.json"
    dest.write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {dest}")


if __name__ == "__main__":
    main()
