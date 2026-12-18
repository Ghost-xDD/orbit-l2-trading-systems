#!/usr/bin/env python3
"""Read-only: C75F9 hopper-bag forward hit rate after re-arm.

Does not arm, paste, or retune pulse.
"""
from __future__ import annotations

import json
import os
import time
import urllib.parse
import urllib.request
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor, as_completed
from datetime import datetime, timezone, timedelta
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = HERE / "out" / "hopper-inventory"
OUT.mkdir(parents=True, exist_ok=True)

BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-hopper-inventory/1.0"
PONS = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
CAF = "0xcaf681a66d020601342297493863e78c959e5cb2"
WETH = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
EIS = "0x04e45aaf"
C75 = "0xc75f9de181e6cb4bd89aa657f28141364309d013"

HOPPERS = {
    "fc317": "0xfc317aeefbe923cc48f687217b8d16fd0988b995",
    "AD5330": "0xad5330c020a8688a3ac7f84c8e93b08f25affd84",
    "6017da": "0x6017da2d3a521df6e16664058d7d73581b28a1c1",
    "D9c3dD": "0xd9c3ddd1b4f6b8ac252f280786bdbc3bca4a2778",
    "b587": "0xb5874b2b8eca702450c1eb878a5dc79d7f181a77",
}
HOPPER_BY_ADDR = {v: k for k, v in HOPPERS.items()}

AGE_MIN_H = 16.0 * 24
AGE_MAX_H = 20.0 * 24
REARM_ETH = 3.5
FAT_ETH = 3.0
WINDOWS_H = (12, 24)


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


def http_bs(path, params=None, retries=8):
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


def parse_ts(s: str | None) -> datetime | None:
    if not s:
        return None
    return datetime.fromisoformat(s.replace("Z", "+00:00"))


def wei_eth(v) -> float:
    try:
        if isinstance(v, str) and v.startswith("0x"):
            return int(v, 16) / 1e18
        return int(str(v or 0), 0) / 1e18
    except Exception:
        return 0.0


def decode_eis_token(inp: str) -> str | None:
    h = (inp or "").lower().replace("0x", "")
    if len(h) < 8 + 64 * 7 or not h.startswith(EIS[2:]):
        return None
    body = h[8:]
    token_in = "0x" + body[24:64]
    token_out = "0x" + body[64 + 24 : 128]
    return token_out if token_in == WETH else token_in


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or "").lower()
    return (x or "").lower()


def bs_pages(path: str, max_pages: int = 16) -> list[dict]:
    items = []
    params = {"filter": "to"} if "transactions" in path else None
    # caller sets filter via path query if needed
    params = None
    for n in range(max_pages):
        data = http_bs(path, params) or {}
        batch = data.get("items") or []
        items.extend(batch)
        nxt = data.get("next_page_params")
        if not nxt or not batch:
            break
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.12)
    return items


def load_hopper_launches() -> dict[str, list[dict]]:
    cache = HERE / "out" / "funding-cluster" / "pons_launches_24d.json"
    wrap = json.loads(cache.read_text())
    bags: dict[str, list[dict]] = {lab: [] for lab in HOPPERS}
    for e in wrap["events"]:
        lab = HOPPER_BY_ADDR.get((e.get("deployer") or "").lower())
        if not lab:
            continue
        bags[lab].append(
            {
                "token": (e["token"] or "").lower(),
                "tx": e.get("tx"),
                "block": e.get("block"),
                "deployer": (e.get("deployer") or "").lower(),
                "lab": lab,
            }
        )
    for lab, rows in bags.items():
        rows.sort(key=lambda r: r["block"] or 0)
        log(f"  bag {lab}: {len(rows)} launches")
    return bags


def block_times(blocks: list[int]) -> dict[int, datetime]:
    cache_path = OUT / "block_times.json"
    cached = {}
    if cache_path.exists():
        raw = json.loads(cache_path.read_text())
        cached = {int(k): parse_ts(v) for k, v in raw.items()}
    need = [b for b in sorted(set(blocks)) if b and b not in cached]
    log(f"=== block times need={len(need)} cached={len(cached)} ===")
    for i in range(0, len(need), 40):
        chunk = need[i : i + 40]
        recs = rpc_batch([("eth_getBlockByNumber", [hex(b), False]) for b in chunk])
        for b, rec in zip(chunk, recs):
            blk = rec.get("result") or {}
            ts = blk.get("timestamp")
            if ts:
                cached[b] = datetime.fromtimestamp(int(ts, 16), tz=timezone.utc)
        time.sleep(0.04)
        log(f"  blocks {i}-{i+len(chunk)} / {len(need)}")
    cache_path.write_text(
        json.dumps({str(k): v.isoformat() for k, v in cached.items() if v}, indent=2)
    )
    return cached


def fetch_c75_txs() -> list[dict]:
    cache = OUT / "c75_txs.json"
    if cache.exists() and (time.time() - cache.stat().st_mtime) < 600:
        rows = json.loads(cache.read_text())
        log(f"=== c75 txs cached {len(rows)} ===")
        return rows
    log("=== c75 from+to txs ===")
    rows = []
    for filt in ("from", "to"):
        params = {"filter": filt}
        for _ in range(20):
            data = http_bs(f"/addresses/{C75}/transactions", params) or {}
            batch = data.get("items") or []
            rows.extend(batch)
            nxt = data.get("next_page_params")
            if not nxt or not batch:
                break
            params = {k: v for k, v in nxt.items() if v is not None}
            time.sleep(0.12)
        log(f"  filter={filt} total_rows={len(rows)}")
    # unique by hash
    by_h = {}
    for it in rows:
        h = (it.get("hash") or "").lower()
        if h:
            by_h[h] = it
    out = list(by_h.values())
    cache.write_text(json.dumps(out))
    return out


def classify_c75(txs: list[dict]) -> tuple[list[dict], list[dict]]:
    rearms = []
    prints = []
    for it in txs:
        ts = it.get("timestamp")
        h = (it.get("hash") or "").lower()
        eth = wei_eth(it.get("value"))
        frm = addr_of(it.get("from"))
        to = addr_of(it.get("to"))
        meth = it.get("method") or ""
        if to == C75 and eth >= REARM_ETH:
            rearms.append(
                {
                    "ts": ts,
                    "eth": round(eth, 6),
                    "from": frm,
                    "lab": HOPPER_BY_ADDR.get(frm, frm[:10]),
                    "hash": h,
                }
            )
        if frm == C75 and meth == "exactInputSingle" and eth >= FAT_ETH:
            tok = decode_eis_token(it.get("raw_input") or "")
            prints.append(
                {
                    "ts": ts,
                    "eth": round(eth, 6),
                    "token": tok,
                    "hash": h,
                }
            )
    rearms.sort(key=lambda r: r["ts"] or "")
    prints.sort(key=lambda r: r["ts"] or "")
    log(f"  rearms={len(rearms)} fat_eis={len(prints)}")
    for r in rearms:
        log(f"    rearm {r['ts']} {r['eth']:.2f} {r['lab']}")
    return rearms, prints


def attach_print_deployers(prints: list[dict], bags: dict[str, list[dict]]) -> list[dict]:
    tok_lab = {}
    for lab, rows in bags.items():
        for r in rows:
            tok_lab[r["token"]] = lab
    # also join print_deployers.json for unlabeled
    pd_path = HERE / "out" / "leader-pick" / "print_deployers.json"
    extra = {}
    if pd_path.exists():
        for row in json.loads(pd_path.read_text()):
            if row.get("leader") != "c75f9":
                continue
            extra[(row.get("token") or "").lower()] = {
                "deployer": (row.get("deployer") or "") or None,
                "lab": row.get("lab"),
                "launch_block": row.get("block"),
            }
    for p in prints:
        tok = p.get("token") or ""
        p["hopper"] = tok_lab.get(tok)
        meta = extra.get(tok) or {}
        p["deployer"] = meta.get("deployer")
        p["deployer_lab"] = p["hopper"] or meta.get("lab")
        p["launch_block"] = meta.get("launch_block")
    return prints


def age_hours(launch_ts: datetime | None, at: datetime | None) -> float | None:
    if not launch_ts or not at:
        return None
    return (at - launch_ts).total_seconds() / 3600.0


def in_age_band(h: float | None, lo=AGE_MIN_H, hi=AGE_MAX_H) -> bool:
    return h is not None and lo <= h <= hi


def measure(bags, rearms, prints, btimes):
    now = datetime.now(timezone.utc)
    print_by_tok = {}
    for p in prints:
        tok = p.get("token")
        if tok and tok not in print_by_tok:
            print_by_tok[tok] = p

    # enrich launches
    launches = []
    for lab, rows in bags.items():
        for r in rows:
            ts = btimes.get(r["block"])
            rec = dict(r)
            rec["launch_ts"] = ts.isoformat() if ts else None
            rec["printed"] = print_by_tok.get(r["token"])
            launches.append(rec)

    # per-rearm forward
    rearm_rows = []
    for i, r in enumerate(rearms):
        rts = parse_ts(r["ts"])
        hopper = r["lab"] if r["lab"] in HOPPERS else None
        bag = bags.get(hopper, []) if hopper else []
        cands = []
        for row in bag:
            lts = btimes.get(row["block"])
            age_h = age_hours(lts, rts)
            prior = print_by_tok.get(row["token"])
            prior_before = bool(prior and parse_ts(prior["ts"]) and rts and parse_ts(prior["ts"]) < rts)
            rec = {
                "token": row["token"],
                "age_h": round(age_h, 3) if age_h is not None else None,
                "in_band": in_age_band(age_h),
                "prior_fat": prior_before,
            }
            cands.append(rec)
        band = [c for c in cands if c["in_band"] and not c["prior_fat"]]
        hits = {}
        for hours in WINDOWS_H:
            n = 0
            hit_toks = []
            end = rts + timedelta(hours=hours) if rts else None
            for c in band:
                p = print_by_tok.get(c["token"])
                pts = parse_ts(p["ts"]) if p else None
                if p and pts and rts and rts <= pts <= end:
                    n += 1
                    hit_toks.append({"token": c["token"], "print_ts": p["ts"], "dt_h": round((pts - rts).total_seconds() / 3600, 3)})
            hits[str(hours)] = {"n": n, "rate": (n / len(band) if band else None), "hits": hit_toks}
        # first C75 print after this re-arm
        later = [p for p in prints if parse_ts(p["ts"]) and rts and parse_ts(p["ts"]) >= rts]
        first = later[0] if later else None
        next_rearm = rearms[i + 1] if i + 1 < len(rearms) else None
        next_ts = parse_ts(next_rearm["ts"]) if next_rearm else None
        until_next = []
        if first:
            until_next = [
                p
                for p in later
                if (not next_ts) or parse_ts(p["ts"]) < next_ts
            ]
        rearm_rows.append(
            {
                **r,
                "hopper": hopper,
                "bag_n": len(bag),
                "band_n": len(band),
                "band_age": {
                    "min": min((c["age_h"] for c in band if c["age_h"] is not None), default=None),
                    "max": max((c["age_h"] for c in band if c["age_h"] is not None), default=None),
                },
                "hits": hits,
                "first_print_after": {
                    "ts": first["ts"] if first else None,
                    "token": first.get("token") if first else None,
                    "hopper": first.get("hopper") if first else None,
                    "deployer_lab": first.get("deployer_lab") if first else None,
                    "same_hopper": bool(first and first.get("hopper") == hopper),
                    "dt_min": round((parse_ts(first["ts"]) - rts).total_seconds() / 60, 2)
                    if first and rts
                    else None,
                }
                if first
                else None,
                "prints_until_next_rearm": [
                    {
                        "ts": p["ts"],
                        "token": p.get("token"),
                        "hopper": p.get("hopper"),
                        "deployer_lab": p.get("deployer_lab"),
                    }
                    for p in until_next
                ],
            }
        )

    # causality: printed token of hopper H — was H's latest re-arm before the print?
    causality = []
    for p in prints:
        hop = p.get("hopper")
        pts = parse_ts(p["ts"])
        prior_rearms = [r for r in rearms if r["lab"] == hop and parse_ts(r["ts"]) and pts and parse_ts(r["ts"]) <= pts]
        any_rearm = [r for r in rearms if parse_ts(r["ts"]) and pts and parse_ts(r["ts"]) <= pts]
        last_h = prior_rearms[-1] if prior_rearms else None
        last_any = any_rearm[-1] if any_rearm else None
        causality.append(
            {
                "print_ts": p["ts"],
                "token": p.get("token"),
                "hopper": hop,
                "deployer_lab": p.get("deployer_lab"),
                "had_own_rearm_before": bool(last_h),
                "own_rearm_ts": last_h["ts"] if last_h else None,
                "dt_own_rearm_h": round((pts - parse_ts(last_h["ts"])).total_seconds() / 3600, 3)
                if last_h and pts
                else None,
                "last_any_rearm": last_any["lab"] if last_any else None,
                "last_any_rearm_ts": last_any["ts"] if last_any else None,
            }
        )

    # bag-level forward (union of that hopper's rearms; first re-arm)
    bag_summary = []
    for lab, rows in bags.items():
        first_rearm = next((r for r in rearms if r["lab"] == lab), None)
        rts = parse_ts(first_rearm["ts"]) if first_rearm else None
        printed_n = 0
        band_n = 0
        printed_in_24 = 0
        ages_printed = []
        ages_skip = []
        for row in rows:
            lts = btimes.get(row["block"])
            p = print_by_tok.get(row["token"])
            age_at_rearm = age_hours(lts, rts) if rts else None
            age_at_print = age_hours(lts, parse_ts(p["ts"])) if p else None
            in_band = in_age_band(age_at_rearm) if rts else in_age_band(age_at_print)
            if in_band or (p and in_age_band(age_at_print)):
                band_n += 1
            if p:
                printed_n += 1
                if age_at_print is not None:
                    ages_printed.append(age_at_print)
                if rts and parse_ts(p["ts"]) and parse_ts(p["ts"]) >= rts:
                    if (parse_ts(p["ts"]) - rts).total_seconds() <= 24 * 3600:
                        printed_in_24 += 1
            elif age_at_rearm is not None:
                ages_skip.append(age_at_rearm)
        bag_summary.append(
            {
                "hopper": lab,
                "launches": len(rows),
                "printed_ever": printed_n,
                "forward_all": printed_n / len(rows) if rows else None,
                "first_rearm": first_rearm["ts"] if first_rearm else None,
                "printed_in_24h_after_first_rearm": printed_in_24,
                "age_printed_h": {
                    "n": len(ages_printed),
                    "min": round(min(ages_printed), 2) if ages_printed else None,
                    "med": round(sorted(ages_printed)[len(ages_printed) // 2], 2) if ages_printed else None,
                    "max": round(max(ages_printed), 2) if ages_printed else None,
                },
                "age_skip_at_first_rearm_h": {
                    "n": len(ages_skip),
                    "min": round(min(ages_skip), 2) if ages_skip else None,
                    "med": round(sorted(ages_skip)[len(ages_skip) // 2], 2) if ages_skip else None,
                    "max": round(max(ages_skip), 2) if ages_skip else None,
                },
            }
        )

    named_prints = sum(1 for p in prints if p.get("hopper"))
    return {
        "generated": now.isoformat(),
        "c75": C75,
        "n_rearms": len(rearms),
        "n_prints": len(prints),
        "prints_from_named_hoppers": named_prints,
        "prints_other": len(prints) - named_prints,
        "bag_summary": bag_summary,
        "rearms": rearm_rows,
        "causality": causality,
        "launches": launches,
        "prints": prints,
    }


def token_meta(token: str) -> dict:
    info = http_bs(f"/tokens/{token}") or {}
    addr = http_bs(f"/addresses/{token}") or {}
    return {
        "token": token,
        "symbol": info.get("symbol") or addr.get("token") and (addr.get("token") or {}).get("symbol"),
        "name": info.get("name") or (addr.get("name")),
        "holders": info.get("holders") or info.get("holders_count"),
        "exchange_rate": info.get("exchange_rate"),
        "circulating_market_cap": info.get("circulating_market_cap"),
        "creation_tx": addr.get("creation_transaction_hash"),
    }


def first_erc20(token: str) -> dict:
    params = {
        "fromBlock": "0x0",
        "toBlock": "latest",
        "contractAddresses": [token],
        "category": ["erc20"],
        "order": "asc",
        "maxCount": "0x14",
        "withMetadata": True,
        "excludeZeroValue": False,
    }
    try:
        res = rpc("alchemy_getAssetTransfers", [params]) or {}
    except Exception as e:
        return {"token": token, "error": str(e)}
    xfers = res.get("transfers") or []
    out = []
    for x in xfers[:12]:
        val = x.get("value")
        out.append(
            {
                "ts": (x.get("metadata") or {}).get("blockTimestamp"),
                "from": (x.get("from") or "").lower(),
                "to": (x.get("to") or "").lower(),
                "value": val,
                "hash": x.get("hash"),
            }
        )
    return {"token": token, "n": len(xfers), "first": out}


def subset_pass(meas: dict) -> dict:
    """Symbols + early transfers for printed vs skipped siblings on named bags."""
    cache = OUT / "subset_meta.json"
    if cache.exists():
        log("=== subset meta cached ===")
        return json.loads(cache.read_text())
    printed = {p["token"] for p in meas["prints"] if p.get("token")}
    want = []
    for row in meas["launches"]:
        want.append(row["token"])
    want = list(dict.fromkeys(want))
    log(f"=== subset meta tokens={len(want)} ===")
    metas = {}
    with ThreadPoolExecutor(max_workers=6) as ex:
        futs = {ex.submit(token_meta, t): t for t in want}
        for i, fut in enumerate(as_completed(futs), 1):
            t = futs[fut]
            try:
                metas[t] = fut.result()
            except Exception as e:
                metas[t] = {"token": t, "error": str(e)}
            if i % 20 == 0:
                log(f"  meta {i}/{len(want)}")
    firsts = {}
    for i, t in enumerate(want, 1):
        firsts[t] = first_erc20(t)
        if i % 15 == 0:
            log(f"  xfer {i}/{len(want)}")
        time.sleep(0.03)
    rows = []
    for row in meas["launches"]:
        t = row["token"]
        p = row.get("printed")
        meta = metas.get(t) or {}
        fx = firsts.get(t) or {}
        rows.append(
            {
                "lab": row["lab"],
                "token": t,
                "launch_ts": row.get("launch_ts"),
                "printed": bool(p),
                "print_ts": p["ts"] if p else None,
                "symbol": meta.get("symbol"),
                "name": meta.get("name"),
                "holders": meta.get("holders"),
                "mc": meta.get("circulating_market_cap") or meta.get("exchange_rate"),
                "first_xfers": fx.get("first") or [],
            }
        )
    out = {"generated": datetime.now(timezone.utc).isoformat(), "rows": rows}
    cache.write_text(json.dumps(out, indent=2))
    return out


def summarize(meas: dict, subset: dict | None) -> None:
    log("\n======== BAG FORWARD ========")
    for b in meas["bag_summary"]:
        log(
            f"  {b['hopper']}: {b['printed_ever']}/{b['launches']} ever "
            f"({(b['forward_all'] or 0)*100:.1f}%)  "
            f"24h-after-first-rearm={b['printed_in_24h_after_first_rearm']}  "
            f"age_print={b['age_printed_h']} skip={b['age_skip_at_first_rearm_h']}"
        )
    log("\n======== REARM CLOCK ========")
    for r in meas["rearms"]:
        h12 = r["hits"]["12"]
        h24 = r["hits"]["24"]
        fp = r.get("first_print_after") or {}
        log(
            f"  {r['ts']} {r['lab']} {r['eth']:.2f}  bag={r['bag_n']} band16-20={r['band_n']}  "
            f"hit12={h12['n']}/{r['band_n'] or 0} hit24={h24['n']}/{r['band_n'] or 0}  "
            f"first_print={fp.get('deployer_lab')} same={fp.get('same_hopper')} +{fp.get('dt_min')}m  "
            f"until_next={len(r.get('prints_until_next_rearm') or [])}"
        )
        for p in r.get("prints_until_next_rearm") or []:
            log(f"      {p['ts']} {p.get('hopper') or p.get('deployer_lab')} {p['token']}")
    log("\n======== CAUSALITY (named-hopper prints) ========")
    named = [c for c in meas["causality"] if c.get("hopper")]
    own = sum(1 for c in named if c["had_own_rearm_before"])
    log(f"  named prints {len(named)}  own-rearm-before {own}/{len(named)}")
    other = [c for c in meas["causality"] if not c.get("hopper")]
    log(f"  other-deployer prints {len(other)}")
    for c in other:
        log(f"    {c['print_ts']} {c.get('deployer_lab')} last_rearm={c.get('last_any_rearm')}")
    if subset:
        log("\n======== TICKERS printed vs skip ========")
        by = defaultdict(lambda: {"printed": Counter(), "skip": Counter()})
        for row in subset["rows"]:
            key = "printed" if row["printed"] else "skip"
            by[row["lab"]][key][row.get("symbol") or "?"] += 1
        for lab, sides in by.items():
            log(f"  {lab} printed {sides['printed'].most_common()}  skip {sides['skip'].most_common(8)}")


def main():
    log("hopper inventory — C75F9 first, research only")
    bags = load_hopper_launches()
    blocks = [r["block"] for rows in bags.values() for r in rows]
    btimes = block_times(blocks)
    txs = fetch_c75_txs()
    rearms, prints = classify_c75(txs)
    prints = attach_print_deployers(prints, bags)
    # fill launch_block ages for prints
    for p in prints:
        if p.get("launch_block") and p.get("token"):
            pass
    meas = measure(bags, rearms, prints, btimes)
    (OUT / "summary.json").write_text(json.dumps({k: v for k, v in meas.items() if k != "launches"}, indent=2, default=str))
    (OUT / "launches.json").write_text(json.dumps(meas["launches"], indent=2, default=str))
    subset = subset_pass(meas)
    summarize(meas, subset)
    log(f"wrote {OUT / 'summary.json'}")


if __name__ == "__main__":
    main()
