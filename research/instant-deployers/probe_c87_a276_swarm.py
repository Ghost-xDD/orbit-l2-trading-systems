#!/usr/bin/env python3
"""Trace c87E / a276 sniper swarm across Robinhood + Arbitrum (+ LiFi)."""
from __future__ import annotations

import json
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out" / "c87-a276"
OUT.mkdir(parents=True, exist_ok=True)

C87 = "0xc87e1595621f451f4e4f6e224f12d738a8a3c57f"
A276 = "0xa27681a915346a6390c9eadc2e88767176976cb0"
SEEDS = [C87, A276]

CHAINS = {
    "robinhood": "https://robinhoodchain.blockscout.com/api/v2",
    "arbitrum": "https://arbitrum.blockscout.com/api/v2",
}

UA = "degen-c87-a276/1.0"

INFRA = {
    "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0": "instant-launcher",
    "0x23f8209572b4a1c2ad88a42749e830791fb027f1": "instant-strategy",
    "0xca11bde05977b3631167028862be2a173976ca11": "multicall3",
    "0x8876789976decbfcbbbe364623c63652db8c0904": "universal-router",
    "0x000000000022d473030f116ddee9f6b43ac78ba3": "permit2",
    "0xb477751b76cf82d00a686a1232f5fcd772414af3": "lifi-diamond-rh",
    "0x8eabb4e117fb70b346592e013855f6d825f50af1": "lifi-permit2proxy-rh",
    "0x1231deb6f5749ef6ce6943a275a1d3e7486f4eae": "lifi-diamond",
    "0x4cd00e387622c35bddb9b4c962c136462338bc31": "relay-depository",
    "0xf70da97812cb96acdf810712aa562db8dfa3dbef": "relay-solver-f70d",
    "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb": "pons-v1",
    "0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e": "pons-v2",
    "0xcaf681a66d020601342297493863e78c959e5cb2": "uni-v3-caf681",
    "0x0bd7d308f8e1639fab988df18a8011f41eacad73": "weth-rh",
    "0x82af49447d8a07e3bd95bd0d56f35241523fbab1": "weth-arb",
    "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee": "native",
    "0x0000000000000000000000000000000000000000": "zero",
    "0x1111111254eeb25477b68fb85ed929f73a960582": "1inch-v5",
    "0x111111125421ca6dc452d289314280a0f8842a65": "1inch-v6",
    "0x6131b5fae19ea4f9d964eac0408e4408b66337b5": "kyber",
    "0x3fc91a3afd70395cd496c647d5a6cc9d4b2b7fad": "uniswap-ur",
    "0x68b3465833fb72a70ecdf485e0e4c7bd8665fc45": "uniswap-sw02",
    "0xdef171fe48cf0115b1d80b88dc8eab59176fee57": "paraswap",
    "0x0000000000a84d1a9b0063e604013b8d4ca208eb": "unknown-zero-prefix",
}

BRIDGE_HINTS = ("lifi", "relay", "socket", "across", "stargate", "hop protocol", "celer", "layerzero", "bungee", "jumper", "debridge", "symbiosis")
SWAP_HINTS = ("swap", "router", "exactinput", "exactoutput", "uniswap", "kyber", "1inch", "paraswap", "launch", "buy", "sell")


def log(msg: str) -> None:
    print(msg, flush=True)


def http_json(url: str, retries: int = 8):
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA, "Accept": "application/json"})
            with urllib.request.urlopen(req, timeout=40) as resp:
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            last = e
            time.sleep(float(e.headers.get("Retry-After") or (1.4 * (i + 1))))
        except Exception as e:
            last = e
            time.sleep(0.8 * (i + 1))
    raise RuntimeError(f"HTTP {url}: {last}")


def pages(base: str, path: str, max_pages: int, extra: dict | None = None):
    params = dict(extra or {})
    for _ in range(max_pages):
        q = f"?{urllib.parse.urlencode(params)}" if params else ""
        data = http_json(f"{base}{path}{q}") or {}
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        if not nxt or not items:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)


def wei_eth(v) -> float:
    try:
        return int(str(v or 0), 0) / 1e18
    except Exception:
        return 0.0


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or x.get("address") or "").lower()
    return (x or "").lower()


def method_of(it: dict) -> str:
    dec = it.get("decoded_input") or {}
    if isinstance(dec, dict):
        m = dec.get("method_call") or dec.get("method_id") or ""
        if m:
            return str(m)[:120]
    m = it.get("method")
    if isinstance(m, str):
        return m[:120]
    return ""


def parse_ts(ts) -> str:
    return str(ts or "")


def short(a: str) -> str:
    a = (a or "").lower()
    if not a:
        return ""
    lab = INFRA.get(a)
    if lab:
        return lab
    return a[:10]


def addr_info(base: str, addr: str) -> dict:
    info = http_json(f"{base}/addresses/{addr}") or {}
    name = info.get("name") or info.get("ens_domain_name")
    return {
        "address": addr.lower(),
        "is_contract": info.get("is_contract"),
        "name": name,
        "balance_eth": round(wei_eth(info.get("coin_balance") or 0), 8),
        "has_token_transfers": info.get("has_token_transfers"),
        "has_tokens": info.get("has_tokens"),
        "creation_tx": info.get("creation_transaction_hash") or info.get("creation_tx_hash"),
        "creator": addr_of(info.get("creator_address_hash") or info.get("creator")),
    }


def row_tx(it: dict, self_addr: str, kind: str) -> dict | None:
    self_addr = self_addr.lower()
    frm = addr_of(it.get("from"))
    to = addr_of(it.get("to"))
    val = wei_eth(it.get("value"))
    status = it.get("status")
    if str(status).lower() in ("error", "failed", "0"):
        return None
    if to == self_addr and frm != self_addr:
        direction = "in"
        cp = frm
    elif frm == self_addr and to != self_addr:
        direction = "out"
        cp = to
    else:
        return None
    return {
        "kind": kind,
        "direction": direction,
        "counterparty": cp,
        "eth": round(val, 8),
        "ts": parse_ts(it.get("timestamp")),
        "hash": it.get("hash") or it.get("transaction_hash"),
        "method": method_of(it),
        "to_is_contract": bool((it.get("to") or {}).get("is_contract")) if isinstance(it.get("to"), dict) else None,
        "from_is_contract": bool((it.get("from") or {}).get("is_contract")) if isinstance(it.get("from"), dict) else None,
        "block": it.get("block_number") or it.get("block"),
        "cp_name": ((it.get("to") if direction == "out" else it.get("from")) or {}).get("name")
        if isinstance((it.get("to") if direction == "out" else it.get("from")), dict)
        else None,
    }


def collect_txs(base: str, addr: str, max_pages: int) -> list[dict]:
    rows = []
    seen = set()
    for filt in (None, "to", "from"):
        extra = {"filter": filt} if filt else {}
        for it in pages(base, f"/addresses/{addr}/transactions", max_pages, extra):
            row = row_tx(it, addr, "native")
            if not row:
                continue
            key = (row["hash"], row["direction"], row["counterparty"], row["eth"])
            if key in seen:
                continue
            seen.add(key)
            rows.append(row)
    rows.sort(key=lambda r: r["ts"] or "", reverse=True)
    return rows


def collect_internal(base: str, addr: str, max_pages: int) -> list[dict]:
    rows = []
    seen = set()
    for it in pages(base, f"/addresses/{addr}/internal-transactions", max_pages):
        row = row_tx(it, addr, "internal")
        if not row:
            continue
        key = (row["hash"], row["direction"], row["counterparty"], row["eth"])
        if key in seen:
            continue
        seen.add(key)
        rows.append(row)
    rows.sort(key=lambda r: r["ts"] or "", reverse=True)
    return rows


def collect_tokens(base: str, addr: str, max_pages: int) -> list[dict]:
    rows = []
    for it in pages(base, f"/addresses/{addr}/token-transfers", max_pages):
        frm = addr_of(it.get("from"))
        to = addr_of(it.get("to"))
        token = it.get("token") or {}
        taddr = addr_of(token.get("address") or token.get("address_hash") or it.get("token_address"))
        total = it.get("total") or {}
        value = total.get("value") if isinstance(total, dict) else it.get("value")
        dec = int(token.get("decimals") or total.get("decimals") or 18)
        try:
            amt = int(str(value or 0), 0) / (10 ** dec)
        except Exception:
            amt = 0.0
        direction = "in" if to == addr.lower() else "out" if frm == addr.lower() else "other"
        rows.append(
            {
                "direction": direction,
                "counterparty": frm if direction == "in" else to,
                "token": taddr,
                "symbol": token.get("symbol"),
                "name": token.get("name"),
                "amount": amt,
                "ts": parse_ts(it.get("timestamp")),
                "hash": it.get("tx_hash") or it.get("transaction_hash") or it.get("hash"),
                "method": method_of(it),
                "block": it.get("block_number") or it.get("block"),
                "type": it.get("type") or token.get("type"),
            }
        )
    rows.sort(key=lambda r: r["ts"] or "", reverse=True)
    return rows


def summarize_cps(rows: list[dict], min_eth: float = 0.0) -> list[dict]:
    agg: dict[str, dict] = {}
    for r in rows:
        if r.get("eth", 0) < min_eth and r.get("kind") in ("native", "internal"):
            continue
        cp = r["counterparty"]
        d = agg.setdefault(
            cp,
            {
                "counterparty": cp,
                "label": INFRA.get(cp) or r.get("cp_name") or "",
                "in_eth": 0.0,
                "out_eth": 0.0,
                "n_in": 0,
                "n_out": 0,
                "methods": Counter(),
                "first_ts": r["ts"],
                "last_ts": r["ts"],
            },
        )
        if r["direction"] == "in":
            d["in_eth"] += r.get("eth") or 0
            d["n_in"] += 1
        else:
            d["out_eth"] += r.get("eth") or 0
            d["n_out"] += 1
        if r.get("method"):
            d["methods"][r["method"]] += 1
        if r["ts"] and (not d["first_ts"] or r["ts"] < d["first_ts"]):
            d["first_ts"] = r["ts"]
        if r["ts"] and r["ts"] > d["last_ts"]:
            d["last_ts"] = r["ts"]
    out = []
    for d in agg.values():
        d["in_eth"] = round(d["in_eth"], 6)
        d["out_eth"] = round(d["out_eth"], 6)
        d["methods"] = d["methods"].most_common(6)
        out.append(d)
    out.sort(key=lambda x: x["in_eth"] + x["out_eth"], reverse=True)
    return out


def first_non_infra_in(rows: list[dict], min_eth: float = 0.01) -> list[dict]:
    ins = [r for r in rows if r["direction"] == "in" and (r.get("eth") or 0) >= min_eth]
    ins.sort(key=lambda r: r["ts"] or "")
    out = []
    for r in ins:
        if r["counterparty"] in INFRA:
            continue
        out.append(r)
        if len(out) >= 12:
            break
    return out


def hop_walk(chain: str, base: str, seed: str, depth: int = 3, min_eth: float = 0.05) -> list[dict]:
    """Walk first sizable inbound native/internal funders."""
    hops = []
    seen = {seed.lower()}
    frontier = [seed.lower()]
    for d in range(depth):
        nxt = []
        for addr in frontier:
            info = addr_info(base, addr)
            native = collect_txs(base, addr, 6)
            internal = collect_internal(base, addr, 4)
            rows = native + internal
            firsts = first_non_infra_in(rows, min_eth)
            hop = {
                "depth": d,
                "address": addr,
                "chain": chain,
                "info": info,
                "first_funders": firsts[:8],
                "top_cps": summarize_cps(rows, min_eth=0.01)[:12],
            }
            hops.append(hop)
            for f in firsts[:4]:
                cp = f["counterparty"]
                if cp and cp not in seen and cp not in INFRA:
                    seen.add(cp)
                    nxt.append(cp)
        frontier = nxt
        if not frontier:
            break
    return hops


def token_overlap(t87: list[dict], t276: list[dict]) -> dict:
    def buys(rows):
        s = set()
        for r in rows:
            if r["direction"] == "in" and r.get("token") and r["token"] not in INFRA:
                if (r.get("symbol") or "").upper() in ("WETH", "ETH", "USDC", "USDT", "DAI"):
                    continue
                s.add(r["token"])
        return s

    b87, b276 = buys(t87), buys(t276)
    both = sorted(b87 & b276)
    return {
        "c87_unique_tokens": len(b87),
        "a276_unique_tokens": len(b276),
        "shared": len(both),
        "shared_tokens": both[:40],
        "c87_only": len(b87 - b276),
        "a276_only": len(b276 - b87),
    }


def lifi_hits(rows: list[dict]) -> list[dict]:
    out = []
    for r in rows:
        lab = INFRA.get(r.get("counterparty") or "") or (r.get("cp_name") or "")
        method = (r.get("method") or "").lower()
        name = str(lab).lower()
        if "lifi" in name or "relay" in name or "jumper" in name or "lifi" in method or "relay" in method:
            out.append(r)
            continue
        if any(h in name for h in BRIDGE_HINTS) or any(h in method for h in BRIDGE_HINTS):
            out.append(r)
    return out


def main():
    report = {"as_of": datetime.now(timezone.utc).isoformat(), "seeds": SEEDS, "chains": {}}
    hop_map = {}

    for chain, base in CHAINS.items():
        log(f"\n======== {chain} ========")
        chain_out = {}
        for addr in SEEDS:
            tag = addr[:10]
            log(f"\n--- {chain} {tag} ---")
            info = addr_info(base, addr)
            log(f"  bal={info['balance_eth']} contract={info['is_contract']} name={info['name']}")
            native = collect_txs(base, addr, 18)
            log(f"  native rows={len(native)}")
            internal = collect_internal(base, addr, 10)
            log(f"  internal rows={len(internal)}")
            tokens = collect_tokens(base, addr, 20)
            log(f"  token rows={len(tokens)}")
            cps = summarize_cps(native + internal, min_eth=0.0)
            firsts = first_non_infra_in(native + internal, min_eth=0.02)
            bridges = lifi_hits(native + internal)
            methods = Counter(r["method"] or "?" for r in native if r["direction"] == "out")
            log(f"  top methods: {methods.most_common(8)}")
            log(f"  first non-infra in:")
            for r in firsts[:8]:
                log(f"    {r['ts']} {r['eth']:.4f} from {short(r['counterparty'])} {r['method'][:40]}")
            log(f"  top cps:")
            for c in cps[:10]:
                log(
                    f"    {short(c['counterparty'])} in={c['in_eth']:.3f}({c['n_in']}) "
                    f"out={c['out_eth']:.3f}({c['n_out']}) {c['label']}"
                )
            log(f"  bridge/lifi hits={len(bridges)}")
            for r in bridges[:8]:
                log(f"    {r['ts']} {r['direction']} {r['eth']:.4f} {short(r['counterparty'])} {r['method'][:50]}")

            tok_sym = Counter(r.get("symbol") or r.get("token")[:10] for r in tokens if r["direction"] == "in")
            log(f"  top inbound tokens: {tok_sym.most_common(12)}")

            chain_out[addr] = {
                "info": info,
                "native": native,
                "internal": internal,
                "tokens": tokens[:2500],
                "cps": cps[:40],
                "first_funders": firsts,
                "bridges": bridges[:80],
                "out_methods": methods.most_common(20),
                "in_token_symbols": tok_sym.most_common(30),
            }

        ov = token_overlap(chain_out[C87]["tokens"], chain_out[A276]["tokens"])
        log(f"\n  token overlap {chain}: shared={ov['shared']} c87={ov['c87_unique_tokens']} a276={ov['a276_unique_tokens']}")
        chain_out["overlap"] = ov
        report["chains"][chain] = chain_out

    # hop walk on RH for both, then ARB first-funders
    for addr in SEEDS:
        log(f"\n===== hop walk RH {addr[:10]} =====")
        hops = hop_walk("robinhood", CHAINS["robinhood"], addr, depth=3, min_eth=0.05)
        hop_map[f"rh:{addr[:10]}"] = hops
        for h in hops:
            log(
                f"  d{h['depth']} {h['address'][:10]} bal={h['info']['balance_eth']} "
                f"name={h['info']['name']} contract={h['info']['is_contract']}"
            )
            for f in h["first_funders"][:4]:
                log(f"     <- {f['eth']:.3f} {short(f['counterparty'])} {f['ts']} {f['kind']}")

    for addr in SEEDS:
        log(f"\n===== hop walk ARB {addr[:10]} =====")
        hops = hop_walk("arbitrum", CHAINS["arbitrum"], addr, depth=3, min_eth=0.02)
        hop_map[f"arb:{addr[:10]}"] = hops
        for h in hops:
            log(
                f"  d{h['depth']} {h['address'][:10]} bal={h['info']['balance_eth']} "
                f"name={h['info']['name']} contract={h['info']['is_contract']}"
            )
            for f in h["first_funders"][:4]:
                log(f"     <- {f['eth']:.3f} {short(f['counterparty'])} {f['ts']} {f['kind']}")

    report["hops"] = hop_map

    slim = json.loads(json.dumps(report))
    # keep full native/internal in a second file; slim for reading
    (OUT / "full.json").write_text(json.dumps(slim, indent=2))
    log(f"\nwrote {OUT / 'full.json'}")


if __name__ == "__main__":
    main()
