#!/usr/bin/env python3
"""Origin hop for f4d15 / a230 industrial V3 swarm.

Native + internal only. First inbound ≥3 ETH, then hop funders until a
known desk label, bridge, or dead end. Does not page minion ERC-20 tape.

Usage:
    python3 origin_hop_f4d15.py
"""
from __future__ import annotations

import json
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out" / "f4d15-a230"
OUT.mkdir(parents=True, exist_ok=True)
CLUSTER = HERE / "out" / "funding-cluster" / "cluster.json"
ROSTER = HERE / "cluster-watch" / "roster.json"

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-f4d15-origin/1.0"

MIN_ETH = 3.0
AUG12 = datetime.fromisoformat("2026-08-12T00:00:00+00:00")

F4D15 = "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d"
A230 = "0xa230986051d42d7db1a83a163692e82a9b16245e"
HOPPER_310 = "0x31049544eddbef8502419e232ef58b27a02487ff"
HOPPER_0826 = "0x0826cb9a5073c78c9db82a7aa53b0f5395aa4043"
SEED_777A = "0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff"
P619B = "0x619b26184ea96b3df7b2da39e36f345876bf03f4"

INFRA = {
    "0xcaf681a66d020601342297493863e78c959e5cb2",
    "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb",
    "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0",
    "0x23f8209572b4a1c2ad88a42749e830791fb027f1",
    "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f",
    "0x8366a39cc670b4001a1121b8f6a443a643e40951",
    "0x58daec3116aae6d93017baaea7749052e8a04fa7",
    "0x000000e200088d55c39a11f609e5f667729ad49b",
    "0x736d76699c26d0d966744cae304c000d471f7f35",
    "0x0000000000000000000000000000000000000000",
    "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
}

PACK_UNSTARRED = [
    "0x22be5d36eba50fb2dcd62f883c35c11df4997daa",
    "0xfecb1f8e31d2133fa7d2d5b0969d469646fddfe0",
    "0x6c35261f6e0a6208ff057ceae415037e79a1f0bb",
    "0x5c10b6d86cbfe7598a3091724974329ec2f41413",
]

BRIDGE_HINTS = ("lifi", "relay", "socket", "across", "stargate", "hop protocol", "celer", "layerzero", "bungee")


def log(msg: str) -> None:
    print(msg, flush=True)


def http_json(url: str, retries: int = 8):
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA, "Accept": "application/json"})
            with urllib.request.urlopen(req, timeout=45) as resp:
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            last = e
            time.sleep(float(e.headers.get("Retry-After") or (1.5 * (i + 1))))
        except Exception as e:
            last = e
            time.sleep(1.5 * (i + 1))
    raise last


def pages(path: str, max_pages: int, extra: dict | None = None):
    params = dict(extra or {})
    for _ in range(max_pages):
        q = f"?{urllib.parse.urlencode(params)}" if params else ""
        data = http_json(f"{BLOCKSCOUT}{path}{q}") or {}
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        if not nxt or not items:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)


def wei_eth(v) -> float:
    try:
        return int(str(v or 0), 0) / 1e18
    except Exception:
        return 0.0


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or x.get("address") or "").lower()
    return (x or "").lower()


def parse_ts(ts) -> datetime | None:
    if not ts:
        return None
    if isinstance(ts, datetime):
        return ts
    return datetime.fromisoformat(str(ts).replace("Z", "+00:00"))


def load_labels() -> dict[str, str]:
    labels = {
        "0x8afa869e6fc12a9b93d672cf0b06c87415cac421": "sleeper-spinner-8afa",
        "0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6": "industrial-treasury-7e35",
        "0x5432c5b33248a2e35b805c2d920d93ed63e68124": "working-cap-5432",
        "0x24f81fed941938f320cdd3aaf5e9301f1665654b": "relay-24f81",
        "0x0eaced04ec017ea0d9985b6bcd16657b5b2dac78": "relay-0eaced",
        "0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff": "roster-seed-777a",
        "0xa8855064d7701171dfd50e84752fc0fa226bf5d1": "industrial-sender-a88550",
        "0x619b26184ea96b3df7b2da39e36f345876bf03f4": "industrial-v3-619b",
        "0xecb429d40bde67bac0f3c8806e5a0f402134eb72": "sleeper-spray-ecb429",
        "0x4e75fa856209c84abf47f5afbb2d4e06dc75dad8": "selector-4e75",
        "0xf49356718ece3cc8cd6fee3d0ba93385d96dc707": "selector-f49356",
        "0x7537f316cbe6157e4cdaf869b7a2992291253999": "sleeper-instant-7537",
        "0x3a92eb68ba58822d6be5d09ca5727fa7796c9823": "sleeper-instant-3a92eb",
        "0x8569b6806ac5e569a2cbeba2ef20c99915747279": "sleeper-v3-8569",
        "0xc75fd95b5114f9418fee055ed8a3b3854173ddf0": "sleeper-v3-c75f",
        "0x7f29800f4e1548446ad19159e47b0be5adac1adf": "sleeper-v3-7f29",
        "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d": "v3-leader-f4d15",
        "0xa230986051d42d7db1a83a163692e82a9b16245e": "dispatcher-a230",
        "0x737bf3d03268c1792d1445329525e05804c5bee7": "minion-737bf3",
        "0x31049544eddbef8502419e232ef58b27a02487ff": "hopper-31049544",
        "0x0826cb9a5073c78c9db82a7aa53b0f5395aa4043": "hopper-0826cb9a",
        "0xe8733123d7fe7d10d189f7ba3431818ef3bc50e3": "sleeper-hopper-e873",
        "0xfc00aa3b6185e0627543e54de6ec3c5aa57c192e": "working-cap-fc00",
        "0xb9206df0eea45f14d7851f16637a74b8e5443513": "working-cap-b920",
        "0xf2081e1d5e657d63f913f2dfea597a348d4ac239": "pumper-f208",
        "0x20e8b9f2b1567e15efef20a810b4e9ee921fce79": "pump-shuttle-20e8",
        "0xf017": "prefix",
    }
    if ROSTER.exists():
        roster = json.loads(ROSTER.read_text())
        for group, default in (("hubs", "roster-hub"), ("seeds", "roster-seed"), ("siblings", "roster-sibling")):
            for row in roster.get(group) or []:
                a = (row.get("address") or "").lower()
                if a and a not in labels:
                    labels[a] = row.get("role") or default
    return labels


def label_of(addr: str, labels: dict[str, str]) -> str:
    a = addr.lower()
    if a in labels:
        return labels[a]
    if a in INFRA:
        return "infra"
    return ""


def classify_stop(addr: str, info: dict, labels: dict[str, str]) -> str | None:
    a = addr.lower()
    lab = label_of(a, labels)
    if lab and not lab.startswith(("v3-leader", "dispatcher", "hopper-", "minion-")):
        return f"known:{lab}"
    name = (info.get("name") or "").lower()
    if any(h in name for h in BRIDGE_HINTS):
        return f"bridge:{info.get('name')}"
    if info.get("is_contract") and name:
        if any(x in name for x in ("exchange", "hot wallet", "binance", "coinbase", "kraken", "okx", "bybit")):
            return f"cex:{info.get('name')}"
    return None


def addr_info(addr: str) -> dict:
    info = http_json(f"{BLOCKSCOUT}/addresses/{addr}") or {}
    return {
        "address": addr.lower(),
        "is_contract": info.get("is_contract"),
        "name": info.get("name") or info.get("ens_domain_name"),
        "balance_eth": round(wei_eth(info.get("coin_balance") or 0), 6),
        "tx_count": info.get("transactions_count") or info.get("tx_count") or 0,
        "creation_tx_hash": info.get("creation_tx_hash"),
    }


def row_from_tx(it: dict, self_addr: str, kind: str) -> dict | None:
    self_addr = self_addr.lower()
    frm = addr_of(it.get("from"))
    to = addr_of(it.get("to"))
    val = wei_eth(it.get("value"))
    ts = it.get("timestamp")
    status = it.get("status")
    if status not in (None, "ok", "success", 1, "1"):
        if str(status).lower() in ("error", "failed", "0"):
            return None
    if val < 0.001:
        return None
    direction = "in" if to == self_addr and frm != self_addr else "out" if frm == self_addr and to != self_addr else "self"
    if direction == "self":
        return None
    method = ""
    dec = it.get("decoded_input") or {}
    if isinstance(dec, dict):
        method = dec.get("method_call") or dec.get("method_id") or ""
    if not method:
        method = (it.get("method") or "") if isinstance(it.get("method"), str) else ""
    return {
        "kind": kind,
        "direction": direction,
        "counterparty": frm if direction == "in" else to,
        "eth": round(val, 6),
        "ts": ts,
        "hash": it.get("hash") or it.get("transaction_hash"),
        "method": method[:80],
        "to_contract": bool((it.get("to") or {}).get("is_contract")) if isinstance(it.get("to"), dict) else False,
    }


def collect_native(addr: str, filt: str, max_pages: int, min_eth: float, stop_before: datetime | None = None) -> tuple[list[dict], bool]:
    """Newest-first. Returns (rows, exhausted)."""
    rows = []
    n = 0
    exhausted = True
    for it in pages(f"/addresses/{addr}/transactions", max_pages, {"filter": filt}):
        n += 1
        ts = parse_ts(it.get("timestamp"))
        if stop_before and ts and ts < stop_before:
            continue
        row = row_from_tx(it, addr, "native")
        if row and row["eth"] >= min_eth:
            rows.append(row)
        nxt_would = True
    # detect truncation: if we used all pages, not exhausted
    # pages() doesn't tell us; approximate via count
    if n >= max_pages * 50:
        exhausted = False
    return rows, exhausted


def collect_internal(addr: str, max_pages: int, min_eth: float) -> list[dict]:
    rows = []
    for it in pages(f"/addresses/{addr}/internal-transactions", max_pages):
        row = row_from_tx(it, addr, "internal")
        if row and row["eth"] >= min_eth:
            rows.append(row)
    return rows


def first_in(rows: list[dict]) -> dict | None:
    ins = [r for r in rows if r["direction"] == "in"]
    if not ins:
        return None
    return min(ins, key=lambda r: r.get("ts") or "9")


def summarize_addr(addr: str, labels: dict[str, str], max_pages: int = 80) -> dict:
    info = addr_info(addr)
    lab = label_of(addr, labels) or info.get("name") or ""
    log(f"\n== {addr[:10]}  txs={info['tx_count']}  bal={info['balance_eth']}  {lab}")
    native_in, exh_in = collect_native(addr, "to", max_pages, MIN_ETH)
    native_out, exh_out = collect_native(addr, "from", max_pages, MIN_ETH)
    internals = collect_internal(addr, min(40, max_pages), MIN_ETH)
    fat = native_in + native_out + internals
    fat.sort(key=lambda r: r.get("ts") or "")
    birth = first_in(fat)
    # also first inbound of any size ≥0.05 from native-in pages that we already have?
    # extra: smallest-ts inbound ≥0.05 using native to-filter at 0.05 for birth if no ≥3
    small_in, _ = collect_native(addr, "to", min(20, max_pages), 0.05) if not birth else ([], True)
    birth_any = birth or first_in(small_in)
    for r in fat:
        cp = r["counterparty"]
        r["cp_label"] = label_of(cp, labels)
    log(f"  fat native+internal ≥{MIN_ETH}: in={sum(1 for r in fat if r['direction']=='in')} out={sum(1 for r in fat if r['direction']=='out')}  pages_exh in={exh_in} out={exh_out}")
    if birth:
        log(f"  FIRST ≥{MIN_ETH} IN  {birth['ts']}  {birth['eth']} ETH from {birth['counterparty'][:10]}  {label_of(birth['counterparty'], labels)}  {birth['kind']}")
    elif birth_any:
        log(f"  no ≥{MIN_ETH} in; first ≥0.05 IN  {birth_any['ts']}  {birth_any['eth']} ETH from {birth_any['counterparty'][:10]}  {label_of(birth_any['counterparty'], labels)}")
    else:
        log("  no inbound ≥0.05 found in pages")
    # print chronological fat
    for r in fat:
        arrow = "<-" if r["direction"] == "in" else "->"
        labc = r.get("cp_label") or ""
        log(f"    {r['ts']}  {arrow} {r['eth']:8.3f}  {r['counterparty'][:10]}  {labc}  {r['kind']}")
    return {
        "info": info,
        "label": lab,
        "fat": fat,
        "first_ge3_in": birth,
        "first_any_in": birth_any,
        "exhausted_in": exh_in,
        "exhausted_out": exh_out,
    }


def hop_chain(
    start: str,
    labels: dict[str, str],
    seen: set[str],
    cache: dict[str, dict],
    depth: int = 0,
    max_depth: int = 8,
) -> list[dict]:
    if depth > max_depth or start.lower() in seen:
        return []
    seen.add(start.lower())
    if start.lower() in cache:
        summary = cache[start.lower()]
        info = summary["info"]
        birth = summary.get("first_ge3_in") or summary.get("first_any_in")
        used_small = summary.get("first_ge3_in") is None
    else:
        info = addr_info(start)
        stop = classify_stop(start, info, labels)
        native_in, _ = collect_native(start, "to", 80, MIN_ETH)
        internals = collect_internal(start, 40, MIN_ETH)
        fat_in = [r for r in native_in + internals if r["direction"] == "in"]
        birth = first_in(fat_in)
        used_small = False
        if not birth:
            small_in, _ = collect_native(start, "to", 40, 0.05)
            birth = first_in(small_in)
            used_small = True
        cache[start.lower()] = {"info": info, "first_ge3_in": None if used_small else birth, "first_any_in": birth}
    stop = classify_stop(start, info, labels)
    node = {
        "address": start.lower(),
        "info": info,
        "label": label_of(start, labels),
        "stop": stop,
        "depth": depth,
        "used_small": used_small if start.lower() in cache else False,
        "first_in": birth if start.lower() in cache else None,
    }
    # fix first_in after cache path
    if start.lower() in cache:
        node["first_in"] = birth
        node["used_small"] = used_small
    log(f"  hop[{depth}] {start[:10]}  bal={info['balance_eth']}  {node['label']}  stop={stop}")
    if stop and depth > 0:
        return [node]
    if not birth:
        node["dead"] = "no inbound"
        return [node]
    cp = birth["counterparty"]
    log(f"  hop[{depth}] first-in {birth['eth']} from {cp[:10]} {label_of(cp, labels)} @ {birth['ts']}")
    if cp in INFRA:
        node["dead"] = "infra counterparty"
        return [node]
    rest = hop_chain(cp, labels, seen, cache, depth + 1, max_depth)
    return [node] + rest


def cluster_pack_check() -> dict:
    if not CLUSTER.exists():
        return {"error": "no cluster.json"}
    data = json.loads(CLUSTER.read_text())
    funders = []
    blob = (data.get("profiles") or {}).get(SEED_777A)
    if isinstance(blob, dict):
        funders = [f.get("address", "").lower() for f in (blob.get("funding") or {}).get("funders") or []]
    counterparts = [
        x.get("address", "").lower()
        for x in (data.get("arkham_counterparties") or {}).get(SEED_777A) or []
        if isinstance(x, dict)
    ]
    hits = {}
    for a in PACK_UNSTARRED:
        hits[a] = {
            "in_777a_funders": a in funders,
            "in_777a_counterparts": a in counterparts,
        }
    return {"funders_n": len(funders), "counterparts_n": len(counterparts), "unstarred": hits}


def main() -> None:
    labels = load_labels()
    pack = cluster_pack_check()
    log("== unstarred 0.50 pack vs 777a cluster ==")
    log(json.dumps(pack, indent=2))

    targets = {
        "f4d15": F4D15,
        "a230": A230,
        "31049544": HOPPER_310,
        "0826cb9a": HOPPER_0826,
        "777a": SEED_777A,
    }
    summaries = {}
    for name, addr in targets.items():
        max_pages = 120 if name == "777a" else 80
        summaries[name] = summarize_addr(addr, labels, max_pages=max_pages)

    cache = {v.lower(): summaries[k] for k, v in targets.items()}
    log("\n== hop chain A: f4d15 first-fund ==")
    chain_f = hop_chain(F4D15, labels, set(), cache)
    log("\n== hop chain B: a230 first-fund ==")
    chain_a = hop_chain(A230, labels, set(), cache)
    log("\n== hop chain hopper 31049544 ==")
    chain_310 = hop_chain(HOPPER_310, labels, set(), cache)
    log("\n== hop chain hopper 0826cb9a ==")
    chain_0826 = hop_chain(HOPPER_0826, labels, set(), cache)

    log("\n== C: 777a outs ≥3 ETH since Aug 12 ==")
    fat777 = summaries["777a"]["fat"]
    outs = [
        r
        for r in fat777
        if r["direction"] == "out"
        and parse_ts(r["ts"])
        and parse_ts(r["ts"]) >= AUG12
        and r["counterparty"] not in INFRA
    ]
    for r in outs:
        log(f"  {r['ts']}  -> {r['eth']:8.3f}  {r['counterparty']}  {r.get('cp_label') or ''}")
    if not outs:
        log("  none in paged fat set")

    log("\n== E-lite: 619b fat ≥3 involving a230 / 777a / f4d15 / pack ==")
    watch = {A230, SEED_777A, F4D15, HOPPER_310, HOPPER_0826}
    s619 = summarize_addr(P619B, labels, max_pages=40)
    hits = [r for r in s619["fat"] if r["counterparty"] in watch]
    if hits:
        for r in hits:
            log(f"  HIT {r['ts']} {r['direction']} {r['eth']} {r['counterparty'][:10]} {r.get('cp_label')}")
    else:
        log("  no ≥3 ETH edge from 619b to a230/777a/f4d15/310/0826 in paged set")

    out = {
        "as_of": datetime.now(timezone.utc).isoformat(),
        "pack_check": pack,
        "summaries": {
            k: {
                "info": v["info"],
                "label": v["label"],
                "first_ge3_in": v["first_ge3_in"],
                "first_any_in": v["first_any_in"],
                "fat": v["fat"],
                "exhausted_in": v["exhausted_in"],
                "exhausted_out": v["exhausted_out"],
            }
            for k, v in summaries.items()
        },
        "chains": {
            "f4d15": chain_f,
            "a230": chain_a,
            "31049544": chain_310,
            "0826cb9a": chain_0826,
        },
        "619b_hits": hits,
    }
    path = OUT / "origin_hop.json"
    path.write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
