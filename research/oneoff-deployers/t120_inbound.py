#!/usr/bin/env python3
"""T−120s native+internal ETH ins (≥0.2) to every 884f-token creator before launchToken.

Do not use first_in. Infra (Uniswap / Relay / 425ef598 / WETH / Pons) is recorded as an
unwrap path; the wrapping tx.from is the initiator we cluster on.
"""
from __future__ import annotations

import json
import time
import urllib.parse
import urllib.request
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
OUT.mkdir(parents=True, exist_ok=True)

BS = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-oneoff-t120/1.0"
MIN_ETH = 0.2
WINDOW_S = 120

PONS_FACTORY = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
INFRA = {
    PONS_FACTORY,
    "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0",
    "0x23f8209572b4a1c2ad88a42749e830791fb027f1",
    "0x8366a39cc670b4001a1121b8f6a443a643e40951",
    "0x58daec3116aae6d93017baaea7749052e8a04fa7",
    "0x000000e200088d55c39a11f609e5f667729ad49b",
    "0x736d76699c26d0d966744cae304c000d471f7f35",
    "0x0000000000000000000000000000000000000000",
    "0x0bd7d308f8e1639fab988df18a8011f41eacad73",  # WETH
    "0xcaf681a66d020601342297493863e78c959e5cb2",  # Uniswap
    "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f",  # RelayRouterV3
    "0x425ef5986d221d99a39b98b31ff6e10f66148cf5",  # Uniswap buy wrapper
}

NAMED = {
    "0x8e5461994384861a7d2ff6c0984a1c07dd01cc99": "8e54",
    "0xb2bf4baebad8930945c98c4e6033117bfb20937a": "b2bf",
    "0xe12b56419f23f571810c1f30709d3e66fbf893fe": "e12b",
    "0x93a7b03eb0eb95db7cf24babbdd87a43dfb8e74b": "93a7",
    "0xf30029412c43db46c5b31bef9067c6a1014e5256": "f300",
    "0x884f5129095116f0367dfa41af1c495e6b0bbdc2": "884f",
    "0x1556782f1e08f7fc201727fae3e1fe9e16a15ec0": "155678",
    "0xbb99ae1d46bcb625c45d77fd1e5fefe4fb4a6cb0": "bb99",
    "0x9da04aa57909dbac4bf32a76c2c314787a5d67e9": "9da04",
    "0x301d858c7c949d60ac5738dc9d1ff02223fc8e11": "301d",
    "0xccfd5ed243397b69f1a00c18855c576a09473cb8": "ccfd",
    "0x141e08294d45fb707feb6b055ab09492fe5be89a": "141e",
    "0x827565437514cdbbbae5de7359b52730970a9d8f": "8275",
    "0x3a109cec73722f374e90ee9578e5bd6cf3b4bd14": "3a10",
}

SHUFFLE_93A7 = {
    "0x64cafd2d30cbb49a6c127b7272c52a227c3c4895",
    "0xb8b1f7d124bc447d76b7ee8b8aa9567716710eb4",
    "0xa71e90d26ef8466930c895c392d64dd8cb08f92b",
    "0x94bc49337540bca0ac231a83813ce43bd7e344d9",
    "0xb47e9600c7a9b6131d17e4bbcce8708e49118326",
    "0x812f8ad8b90cd895d97c5b497725e5c2e1647b33",
    "0xd57dda950ddb4cfc133f5fd2fb22b35f9459e7ed",
    "0x04cc97cbd946fcf708ef79a028602fc99af45c44",
    "0x5635cd67458cf53307ad60fe63cf8a54c08e4b5b",
    "0xceae8b97ba47734a4f441c7ec2ecd6e768f03ae9",
    "0x8528a6108669566f7a377944fccbc0adb1fda098",
    "0xc47d41a3a0fb89afac6f7ea02166ea511e1a9a9d",
}


def log(msg: str) -> None:
    print(msg, flush=True)


def http(path: str, params=None, retries: int = 6):
    last = None
    for i in range(retries):
        try:
            q = f"?{urllib.parse.urlencode(params)}" if params else ""
            req = urllib.request.Request(
                f"{BS}{path}{q}",
                headers={"User-Agent": UA, "Accept": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=45) as resp:
                return json.loads(resp.read())
        except Exception as e:
            last = e
            time.sleep(0.8 * (i + 1))
    raise RuntimeError(last)


def wei_eth(v) -> float:
    try:
        return int(str(v)) / 1e18
    except Exception:
        return 0.0


def parse_ts(ts) -> float | None:
    if ts is None:
        return None
    if isinstance(ts, (int, float)):
        return float(ts)
    s = str(ts).replace("Z", "+00:00")
    try:
        return datetime.fromisoformat(s).timestamp()
    except Exception:
        return None


def label(addr: str) -> str:
    a = (addr or "").lower()
    if a in NAMED:
        return NAMED[a]
    if a in INFRA:
        return "infra"
    if a in SHUFFLE_93A7:
        return "shuffle93a7"
    return a[:10]


TX_CACHE: dict[str, dict] = {}


def wrap_tx(txh: str) -> dict:
    txh = (txh or "").lower()
    if not txh:
        return {}
    if txh in TX_CACHE:
        return TX_CACHE[txh]
    try:
        tx = http(f"/transactions/{txh}")
        rec = {
            "from": ((tx.get("from") or {}).get("hash") or "").lower(),
            "to": ((tx.get("to") or {}).get("hash") or "").lower() if tx.get("to") else "",
            "method": tx.get("method"),
            "value_eth": round(wei_eth(tx.get("value")), 6),
        }
    except Exception as e:
        rec = {"error": str(e)}
    TX_CACHE[txh] = rec
    time.sleep(0.04)
    return rec


def pages_until(path: str, stop_ts: float, max_pages: int):
    params = None
    n = 0
    for _ in range(max_pages):
        data = http(path, params)
        items = data.get("items") or []
        if not items:
            return
        for it in items:
            n += 1
            ts = parse_ts(it.get("timestamp"))
            yield it, ts
            if ts is not None and ts < stop_ts:
                # still yield this one (caller filters) then stop after page
                pass
        oldest = parse_ts(items[-1].get("timestamp"))
        if oldest is not None and oldest < stop_ts:
            return
        nxt = data.get("next_page_params")
        if not nxt:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.1)


def collect_ins(addr: str, t0: float, t1: float, max_pages: int = 12) -> list[dict]:
    addr = addr.lower()
    stop = t0 - 30
    rows = []

    def consider(frm: str, eth: float, ts: float | None, txh: str, kind: str, method: str):
        if not frm or frm == addr or eth < MIN_ETH or ts is None:
            return
        if ts < t0 or ts > t1:
            return
        initiator = frm
        wrap = None
        if frm in INFRA:
            wrap = wrap_tx(txh)
            initiator = wrap.get("from") or frm
        rows.append(
            {
                "from": frm,
                "initiator": initiator,
                "eth": round(eth, 6),
                "ts": datetime.fromtimestamp(ts, tz=timezone.utc).isoformat(),
                "tx": txh,
                "kind": kind,
                "method": method,
                "from_label": label(frm),
                "initiator_label": label(initiator),
                "infra_from": frm in INFRA,
                "wrap": wrap,
            }
        )

    for it, ts in pages_until(f"/addresses/{addr}/transactions", stop, max_pages):
        st = (it.get("status") or "").lower()
        if st and st not in ("ok", "success", "1"):
            continue
        to = ((it.get("to") or {}).get("hash") or "").lower() if it.get("to") else ""
        if to != addr:
            continue
        frm = ((it.get("from") or {}).get("hash") or "").lower()
        consider(frm, wei_eth(it.get("value")), ts, (it.get("hash") or "").lower(), "native", it.get("method") or "")

    for it, ts in pages_until(f"/addresses/{addr}/internal-transactions", stop, max_pages):
        to = ((it.get("to") or {}).get("hash") or "").lower()
        if to != addr:
            continue
        frm = ((it.get("from") or {}).get("hash") or "").lower()
        txh = (it.get("transaction_hash") or it.get("hash") or "").lower()
        consider(frm, wei_eth(it.get("value")), ts, txh, "internal", it.get("type") or "internal")

    rows.sort(key=lambda r: r["ts"])
    return rows


def main() -> None:
    src = OUT / "884f_tokens.json"
    data = json.loads(src.read_text())
    tokens = data.get("tokens") or []
    creators = []
    seen = set()
    for t in tokens:
        c = (t.get("creator") or "").lower()
        created = t.get("created")
        if not c or not created:
            continue
        creators.append(
            {
                "creator": c,
                "token": t.get("token"),
                "symbol": t.get("symbol"),
                "created": created,
                "created_iso": datetime.fromtimestamp(created, tz=timezone.utc).isoformat(),
            }
        )
        seen.add(c)
    log(f"884f tokens {len(tokens)} unique creators {len(seen)}")

    per = []
    from_counter = Counter()
    init_counter = Counter()
    from_eth = defaultdict(float)
    init_eth = defaultdict(float)
    creators_per_from = defaultdict(set)
    creators_per_init = defaultdict(set)

    for i, row in enumerate(creators):
        t1 = float(row["created"])
        t0 = t1 - WINDOW_S
        log(f"[{i+1}/{len(creators)}] {row['symbol']:12} {row['creator'][:10]} {row['created_iso']}")
        ins = collect_ins(row["creator"], t0, t1)
        eth_sum = round(sum(x["eth"] for x in ins), 6)
        sources = Counter(x["initiator"] for x in ins)
        log(f"    ins={len(ins)} eth={eth_sum} sources={sources.most_common(5)}")
        rec = {
            **row,
            "n_ins": len(ins),
            "eth_in": eth_sum,
            "ins": ins,
            "sources": [{"address": a, "label": label(a), "n": n} for a, n in sources.most_common()],
        }
        per.append(rec)
        for x in ins:
            from_counter[x["from"]] += 1
            init_counter[x["initiator"]] += 1
            from_eth[x["from"]] += x["eth"]
            init_eth[x["initiator"]] += x["eth"]
            creators_per_from[x["from"]].add(row["creator"])
            creators_per_init[x["initiator"]].add(row["creator"])

    def cluster(counter: Counter, eth_map, creator_map):
        rows = []
        for addr, n in counter.most_common():
            rows.append(
                {
                    "address": addr,
                    "label": label(addr),
                    "n_ins": n,
                    "eth": round(eth_map[addr], 6),
                    "n_creators": len(creator_map[addr]),
                    "creators": sorted(creator_map[addr]),
                    "named": addr in NAMED,
                    "shuffle93a7": addr in SHUFFLE_93A7,
                    "infra": addr in INFRA,
                }
            )
        return rows

    snapshot = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "min_eth": MIN_ETH,
        "window_s": WINDOW_S,
        "n_tokens": len(creators),
        "n_creators": len(seen),
        "n_with_ins": sum(1 for r in per if r["n_ins"]),
        "n_zero_ins": sum(1 for r in per if not r["n_ins"]),
        "cluster_raw_from": cluster(from_counter, from_eth, creators_per_from),
        "cluster_initiator": cluster(init_counter, init_eth, creators_per_init),
        "per_token": per,
    }
    dest = OUT / "t120_inbound.json"
    dest.write_text(json.dumps(snapshot, indent=2, default=str) + "\n")
    log(f"\nwrote {dest}")
    log("\n== INITIATOR CLUSTER ==")
    for r in snapshot["cluster_initiator"][:25]:
        log(f"  {r['label']:12} n={r['n_ins']:3d} creators={r['n_creators']:2d} eth={r['eth']:7.3f}  {r['address']}")
    log(f"\ncreators with zero ≥{MIN_ETH} in-window ins: {snapshot['n_zero_ins']}/{snapshot['n_tokens']}")


if __name__ == "__main__":
    main()
