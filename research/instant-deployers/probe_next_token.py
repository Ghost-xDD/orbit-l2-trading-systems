#!/usr/bin/env python3
"""Read-only: other next-token tells + incremental ≥3 EIS leader census.

Does not arm, paste, or retune pulse. Does not recount Remove / 476b.
"""
from __future__ import annotations

import json
import os
import time
import urllib.parse
import urllib.request
from collections import Counter, defaultdict
from datetime import datetime, timezone, timedelta
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = HERE / "out" / "next-token"
OUT.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-next-token/1.0"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
EIS = "0x04e45aaf"
SEL_4D = "0x4d819a2a"
C75 = "0xc75f9de181e6cb4bd89aa657f28141364309d013"

KNOWN = {
    "0xf4d15778275adc34a16890c08e6ae5d21d8ecf8d": "f4d15",
    "0x2b9d165a8b126690ef59390bee41ee44d8043b7e": "2b9d16",
    "0xf1d2479f96da5c77c3aae78a0d05f6e668e64e4b": "f1d247",
    "0xc75f9de181e6cb4bd89aa657f28141364309d013": "c75f9",
    "0xb8d1043ae923a0a440b22b062bd0599380810dc3": "b8d104",
    "0x7f29800f4e1548446ad19159e47b0be5adac1adf": "7f29",
    "0x8569b6806ac5e569a2cbeba2ef20c99915747279": "8569",
    "0xf86e4fd40d1ac96d1e7c9244f6ce0821da30702c": "f86e4fd4",
    "0x619b26184ea96b3df7b2da39e36f345876bf03f4": "619b",
    "0x29d043addfb3585702c57a180c617bcd629e0b5c": "29d043",
    "0x4e75fa856209c84abf47f5afbb2d4e06dc75dad8": "4e75",
    "0xf2081e1d5e657d63f913f2dfea597a348d4ac239": "f208",
    "0x086defa005905678c3ae01b08980998699910bfb": "086defa",
    "0x7b526324e372749ecf7f98baf454a843ca64cf63": "7b526324",
}

HOPPERS = {
    "0xfc317aeefbe923cc48f687217b8d16fd0988b995": "fc317",
    "0xad5330c020a8688a3ac7f84c8e93b08f25affd84": "AD5330",
    "0x6017da2d3a521df6e16664058d7d73581b28a1c1": "6017da",
    "0xd9c3ddd1b4f6b8ac252f280786bdbc3bca4a2778": "D9c3dD",
    "0xb5874b2b8eca702450c1eb878a5dc79d7f181a77": "b587",
    "0x60699635e6ec2b764ca67704cc4fb2c4bb3cd1d5": "60699635",
    "0x426177f69beecd9da403919ab9ea5902dea7a0ee": "426177f6",
}


def log(msg: str) -> None:
    print(msg, flush=True)


def load_rpc() -> str:
    for env_path in (ROOT / "pump" / ".env", ROOT / "core" / ".env"):
        if not env_path.exists():
            continue
        for line in env_path.read_text().splitlines():
            if line.startswith("ALCHEMY_RPC="):
                v = line.split("=", 1)[1].strip().strip('"').strip("'")
                if v and "REPLACE" not in v:
                    return v
    return os.environ.get("PUBLIC_RPC") or "https://rpc.mainnet.chain.robinhood.com"


RPC = load_rpc()


def rpc(method, params, retries=8):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                RPC, data=body, headers={"Content-Type": "application/json", "User-Agent": UA}, method="POST"
            )
            with urllib.request.urlopen(req, timeout=90) as resp:
                data = json.loads(resp.read())
            if data.get("error"):
                raise RuntimeError(data["error"])
            return data.get("result")
        except Exception as e:
            last = e
            time.sleep((1.6 if getattr(e, "code", None) == 429 else 0.35) * (i + 1))
    raise RuntimeError(last)


def rpc_batch(calls, retries=6):
    payload = [{"jsonrpc": "2.0", "id": i, "method": m, "params": p} for i, (m, p) in enumerate(calls)]
    body = json.dumps(payload).encode()
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(
                RPC, data=body, headers={"Content-Type": "application/json", "User-Agent": UA}, method="POST"
            )
            with urllib.request.urlopen(req, timeout=120) as resp:
                data = json.loads(resp.read())
            by_id = {row.get("id"): row for row in data}
            return [by_id.get(i, {}) for i in range(len(calls))]
        except Exception as e:
            last = e
            time.sleep(0.5 * (i + 1))
    raise RuntimeError(last)


def http_bs(path, params=None, retries=6):
    last = None
    for i in range(retries):
        try:
            q = f"?{urllib.parse.urlencode(params)}" if params else ""
            req = urllib.request.Request(
                f"{BLOCKSCOUT}{path}{q}",
                headers={"User-Agent": UA, "Accept": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=45) as resp:
                return json.loads(resp.read())
        except Exception as e:
            last = e
            time.sleep(1.0 * (i + 1))
    raise last


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or "").lower()
    return (x or "").lower()


def wei_eth(v) -> float:
    try:
        if isinstance(v, str) and v.startswith("0x"):
            return int(v, 16) / 1e18
        return int(str(v or 0), 0) / 1e18
    except Exception:
        return 0.0


def parse_ts(s):
    if not s:
        return None
    return datetime.fromisoformat(s.replace("Z", "+00:00"))


def decode_eis(inp: str) -> dict | None:
    h = (inp or "").lower().replace("0x", "")
    idx = h.find(EIS[2:])
    if idx < 0:
        return None
    body = h[idx + 8 :]
    if len(body) < 64 * 7:
        return None
    token_in = "0x" + body[24:64]
    token_out = "0x" + body[64 + 24 : 128]
    amount_in = int(body[64 * 4 : 64 * 5], 16)
    return {
        "token_in": token_in,
        "token_out": token_out,
        "token": token_out if token_in == WETH else token_in,
        "amount_in": amount_in,
        "eth_in": amount_in / 1e18 if token_in == WETH else None,
        "buy": token_in == WETH,
    }


def addrs_in_calldata(inp: str) -> list[str]:
    h = (inp or "").lower().replace("0x", "")
    if len(h) < 8:
        return []
    body = h[8:]
    out = []
    for i in range(0, len(body) - 63, 64):
        a = "0x" + body[i + 24 : i + 64]
        if a != "0x" + "0" * 40:
            out.append(a)
    return out


def leftover_clock():
    """C75 native outs → next fat EIS deployer."""
    log("=== leftover dest → next print ===")
    txs = json.loads((HERE / "out" / "hopper-inventory" / "c75_txs.json").read_text())
    pd = json.loads((HERE / "out" / "leader-pick" / "print_deployers.json").read_text())
    tok_dep = {}
    for r in pd:
        if r.get("leader") == "c75f9" and r.get("token") and r.get("deployer"):
            tok_dep[r["token"].lower()] = r["deployer"].lower()
    froms = [t for t in txs if addr_of(t.get("from")) == C75]
    froms.sort(key=lambda x: x.get("timestamp") or "")
    outs = []
    prints = []
    for it in froms:
        eth = wei_eth(it.get("value"))
        to = addr_of(it.get("to"))
        meth = it.get("method") or ""
        raw = it.get("raw_input") or ""
        if eth >= 1.0 and to not in {CAF, C75} and meth in ("", None, "transfer"):
            outs.append({"ts": it.get("timestamp"), "eth": round(eth, 4), "to": to, "lab": HOPPERS.get(to, to[:10])})
        if meth == "exactInputSingle" and eth >= 3:
            eis = decode_eis(raw) or {}
            tok = eis.get("token")
            prints.append(
                {
                    "ts": it.get("timestamp"),
                    "eth": round(eth, 4),
                    "token": tok,
                    "deployer": tok_dep.get(tok or ""),
                }
            )
    rows = []
    for o in outs:
        ots = parse_ts(o["ts"])
        nxt = next((p for p in prints if parse_ts(p["ts"]) and ots and parse_ts(p["ts"]) > ots), None)
        match = bool(nxt and nxt.get("deployer") and nxt["deployer"] == o["to"])
        dt = None
        if nxt and ots:
            dt = round((parse_ts(nxt["ts"]) - ots).total_seconds() / 60, 2)
        rows.append({**o, "next_print": nxt, "dest_is_next_deployer": match, "dt_min": dt})
        log(
            f"  {o['ts']} {o['eth']:.2f} → {o['lab']:10}  next={((nxt or {}).get('deployer') or '')[:10]} "
            f"match={match} +{dt}m"
        )
    n = len(rows)
    hits = sum(1 for r in rows if r["dest_is_next_deployer"])
    # first leftover to a dest (not repeat bank)
    firsts = []
    seen = set()
    for r in rows:
        if r["to"] in seen:
            continue
        seen.add(r["to"])
        firsts.append(r)
    fh = sum(1 for r in firsts if r["dest_is_next_deployer"])
    log(f"  all leftover≥1: {hits}/{n} dest==next deployer")
    log(f"  first leftover to each dest: {fh}/{len(firsts)}")
    return {"all": rows, "hit_all": hits, "n_all": n, "firsts": firsts, "hit_firsts": fh}


def decode_4d_and_probes():
    log("=== C75 0x4d819a2a + afternoon pre-print multicalls ===")
    txs = json.loads((HERE / "out" / "hopper-inventory" / "c75_txs.json").read_text())
    froms = [t for t in txs if addr_of(t.get("from")) == C75]
    want = []
    for it in froms:
        meth = it.get("method") or ""
        ts = it.get("timestamp") or ""
        if meth == "0x4d819a2a" or (ts >= "2026-08-15T12:45" and ts <= "2026-08-15T13:20"):
            if it.get("hash"):
                want.append(it)
    hashes = [it["hash"] for it in want]
    recs = {}
    for i in range(0, len(hashes), 20):
        chunk = hashes[i : i + 20]
        rows = rpc_batch([("eth_getTransactionByHash", [h]) for h in chunk])
        for h, row in zip(chunk, rows):
            recs[h.lower()] = (row or {}).get("result") or {}
        time.sleep(0.04)
    out = []
    for it in want:
        tx = recs.get((it.get("hash") or "").lower()) or {}
        inp = tx.get("input") or it.get("raw_input") or ""
        eis = decode_eis(inp)
        addrs = addrs_in_calldata(inp)[:10]
        row = {
            "ts": it.get("timestamp"),
            "method": it.get("method"),
            "eth": round(wei_eth(it.get("value") or tx.get("value")), 4),
            "to": addr_of(it.get("to") or tx.get("to")),
            "sel": (inp or "")[:10],
            "eis": eis,
            "addrs": addrs,
            "hash": it.get("hash"),
        }
        out.append(row)
        eiss = ""
        if eis:
            eiss = f" eis {eis['token'][:12]} buy={eis['buy']} eth_in={eis.get('eth_in')}"
        log(f"  {row['ts']} {row['method']} {row['eth']:.3f} to={row['to'][:12]} sel={row['sel']}{eiss} addrs={addrs[:5]}")
    (OUT / "c75_4d_probes.json").write_text(json.dumps(out, indent=2, default=str))
    return out


def token_preimage(tokens: list[str], print_ts: dict[str, str]):
    """ERC20 transfers in the 10 min before each print, excluding mint/476b/c75."""
    log(f"=== token preimage {len(tokens)} ===")
    skip = {
        "0x0000000000000000000000000000000000000000",
        "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb",
        "0x476b594d4e88a5e7c096809c9f389795523be251",
        C75,
        CAF,
    }
    rows = []
    for tok in tokens:
        pts = parse_ts(print_ts[tok])
        if not pts:
            continue
        start = pts - timedelta(minutes=10)
        params = {
            "fromBlock": "0x0",
            "toBlock": "latest",
            "contractAddresses": [tok],
            "category": ["erc20"],
            "order": "desc",
            "maxCount": "0x14",
            "withMetadata": True,
            "excludeZeroValue": False,
        }
        try:
            res = rpc("alchemy_getAssetTransfers", [params]) or {}
        except Exception as e:
            rows.append({"token": tok, "error": str(e)})
            continue
        pre = []
        for x in res.get("transfers") or []:
            ts = parse_ts((x.get("metadata") or {}).get("blockTimestamp"))
            if not ts or ts >= pts or ts < start:
                continue
            frm = (x.get("from") or "").lower()
            to = (x.get("to") or "").lower()
            if frm in skip and to in skip:
                continue
            if frm in skip and to == C75:
                continue
            pre.append(
                {
                    "ts": (x.get("metadata") or {}).get("blockTimestamp"),
                    "from": frm,
                    "to": to,
                    "value": x.get("value"),
                    "hash": x.get("hash"),
                }
            )
        rows.append({"token": tok, "print_ts": print_ts[tok], "pre": pre})
        log(f"  {tok[:12]} pre={len(pre)} {[(p['from'][:10], p['to'][:10], p['value']) for p in pre[:4]]}")
        time.sleep(0.05)
    (OUT / "token_preimage.json").write_text(json.dumps(rows, indent=2))
    return rows


def census_increment():
    """≥3 ETH to caf681 since Aug 15 00:00Z. New senders vs Aug 14 snapshot."""
    log("=== census increment Aug 15 00:00Z → now ===")
    start = datetime(2026, 8, 15, 0, 0, tzinfo=timezone.utc)
    # Aug 14 00:00 = 35804561; +86400s * ~10 blk/s
    start_block = 35804561 + 864_000
    params = {
        "fromBlock": hex(start_block),
        "toBlock": "latest",
        "toAddress": CAF,
        "category": ["external"],
        "excludeZeroValue": True,
        "order": "desc",
        "maxCount": "0x3e8",
        "withMetadata": True,
    }
    fat = []
    scanned = 0
    page = 0
    cur = dict(params)
    while page < 500:
        page += 1
        res = rpc("alchemy_getAssetTransfers", [cur]) or {}
        batch = res.get("transfers") or []
        scanned += len(batch)
        if not batch:
            break
        last_ts = (batch[-1].get("metadata") or {}).get("blockTimestamp")
        n = 0
        for r in batch:
            eth = float(r.get("value") or 0)
            if eth < 3:
                continue
            n += 1
            fat.append(
                {
                    "from": (r.get("from") or "").lower(),
                    "eth": eth,
                    "hash": r.get("hash"),
                    "ts": (r.get("metadata") or {}).get("blockTimestamp"),
                    "block": r.get("blockNum"),
                }
            )
        if page % 15 == 0 or n:
            log(f"  page {page} scanned={scanned} ge3={len(fat)} oldest={last_ts}")
        dt = parse_ts(last_ts)
        if dt and dt < start:
            log("  hit Aug 15 00:00, stop")
            break
        key = res.get("pageKey")
        if not key:
            break
        cur = dict(params)
        cur["pageKey"] = key
        time.sleep(0.03)
        if page % 25 == 0:
            (OUT / "census_partial.json").write_text(json.dumps({"page": page, "n": len(fat), "fat": fat}))

    hashes = [r["hash"] for r in fat if r.get("hash")]
    for i in range(0, len(hashes), 25):
        chunk = hashes[i : i + 25]
        rows = rpc_batch([("eth_getTransactionByHash", [h]) for h in chunk])
        for h, row in zip(chunk, rows):
            tx = (row or {}).get("result") or {}
            inp = (tx.get("input") or "").lower()
            sel = inp[:10] if inp.startswith("0x") else ""
            for r in fat:
                if (r.get("hash") or "").lower() == h.lower():
                    r["selector"] = sel
                    r["is_eis"] = sel == EIS
        time.sleep(0.03)

    by = defaultdict(list)
    for r in fat:
        if (parse_ts(r.get("ts")) or start) >= start:
            by[r["from"]].append(r)
    senders = []
    for frm, txs in sorted(by.items(), key=lambda kv: (-sum(1 for t in kv[1] if t.get("is_eis")), -len(kv[1]))):
        eis = [t for t in txs if t.get("is_eis")]
        senders.append(
            {
                "from": frm,
                "lab": KNOWN.get(frm, ""),
                "n": len(txs),
                "n_eis": len(eis),
                "eth_min": round(min(t["eth"] for t in txs), 4),
                "eth_max": round(max(t["eth"] for t in txs), 4),
                "first": min(t.get("ts") or "" for t in txs),
                "last": max(t.get("ts") or "" for t in txs),
                "new": frm not in KNOWN,
            }
        )
    known_eis = [s for s in senders if s["lab"] and s["n_eis"]]
    new_eis = [s for s in senders if s["new"] and s["n_eis"] >= 2]
    oneshot = [s for s in senders if s["new"] and s["n_eis"] == 1]
    log(f"  senders={len(senders)} known_eis={len(known_eis)} new_repeat_eis={len(new_eis)} new_oneshot={len(oneshot)}")
    for s in senders:
        if s["n_eis"] >= 2 or s["lab"]:
            log(
                f"    {'NEW' if s['new'] else s['lab']:10} {s['from']} eis={s['n_eis']:3} "
                f"{s['eth_min']:.2f}-{s['eth_max']:.2f} {s['last']}"
            )
    out = {
        "as_of": datetime.now(timezone.utc).isoformat(),
        "pages": page,
        "scanned": scanned,
        "n_ge3": sum(len(v) for v in by.values()),
        "senders": senders,
        "new_repeat_eis": new_eis,
        "new_oneshot_n": len(oneshot),
    }
    (OUT / "census_aug15.json").write_text(json.dumps(out, indent=2))
    return out


def main():
    leftover = leftover_clock()
    probes = decode_4d_and_probes()
    # token preimage on a few afternoon + opener prints
    pd = json.loads((HERE / "out" / "leader-pick" / "print_deployers.json").read_text())
    c75 = [r for r in pd if r.get("leader") == "c75f9" and r.get("token") and r.get("ts")]
    sample = []
    for r in c75:
        ts = r["ts"]
        if ts.startswith("2026-08-15T12") or ts.startswith("2026-08-15T13") or ts.endswith("19:08:55.000Z") or ts.endswith("20:27:55.000Z"):
            sample.append(r)
    print_ts = {r["token"].lower(): r["ts"] for r in sample}
    pre = token_preimage(list(print_ts), print_ts)
    census = census_increment()
    summary = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "leftover": {
            "hit_all": leftover["hit_all"],
            "n_all": leftover["n_all"],
            "hit_firsts": leftover["hit_firsts"],
            "n_firsts": len(leftover["firsts"]),
        },
        "probes_n": len(probes),
        "preimage_n": len(pre),
        "census": {
            "senders": len(census["senders"]),
            "new_repeat_eis": len(census["new_repeat_eis"]),
            "new_oneshot": census["new_oneshot_n"],
        },
    }
    (OUT / "summary.json").write_text(json.dumps(summary, indent=2))
    log(f"wrote {OUT / 'summary.json'}")


if __name__ == "__main__":
    main()
