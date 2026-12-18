#!/usr/bin/env python3
"""Coordination: Relay other-chain wallets, PartyFactory siblings, ONGR first buyers."""
from __future__ import annotations

import json
import time
import urllib.parse
import urllib.request
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out" / "bceee14c"
BLOCKSCOUT = "https://robinhoodchain.blockscout.com/api/v2"
RELAY = "https://api.relay.link"
UA = "degen-bceee-coord/1.0"
TARGET = "0xbceee14c42812f2b9d95fd3d42bc9bbfa5837427"
PARTY = "0x626c3d09b65bf5d1d40e0d5f25e19fa49783b3d4"
ONGR = "0x0817b4bae4d153126405c2995cb94afa5987bc48"
ODIN = "0x2c1f6272b41a5a23930bb3df21dac0c76c2db6f8"
TDIRTY = "0xaaa2a9ff3632b19bca22f175d53d73dc329cfb64"
SBTC = "0x98e50425dba3777e10bcf6de5baae068ae11bf89"
NINE = "0x9efdc1a8e6e94f16a228e44f3025e1f346ee0417"

INFRA = {
    TARGET,
    PARTY,
    "0x0000000000000000000000000000000000000000",
    "0x000000000000000000000000000000000000dead",
    "0x0bd7d308f8e1639fab988df18a8011f41eacad73",
    "0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc",
    "0xcaf681a66d020601342297493863e78c959e5cb2",
    "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb",
    "0x736d76699c26d0d966744cae304c000d471f7f35",
    "0xda4bcee76b29efec9697fcf663601c2042043968",
    "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f",
    "0x4cd00e387622c35bddb9b4c962c136462338bc31",
    "0x8876789976decbfcbbbe364623c63652db8c0904",
    "0x8366a39c3a2b0d0c1354852045ba873110484185",
    "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0",
    "0x2c52076b7a6500845bf55b290e0b1d18f3a89c52",
    "0x224bbe6b7a89e365db7f9d991e16f91440b433ce",
    NINE,
}


def log(msg: str) -> None:
    print(msg, flush=True)


def http(url, retries=6):
    last = None
    for i in range(retries):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA, "Accept": "application/json"})
            with urllib.request.urlopen(req, timeout=40) as resp:
                return json.loads(resp.read())
        except Exception as e:
            last = e
            time.sleep(1.0 * (i + 1))
    raise last


def bs(path, params=None):
    q = f"?{urllib.parse.urlencode(params)}" if params else ""
    return http(f"{BLOCKSCOUT}{path}{q}")


def addr_of(x) -> str:
    if isinstance(x, dict):
        return (x.get("hash") or "").lower()
    return (x or "").lower()


def pages(path, params, max_pages=15):
    items, cur = [], dict(params or {})
    for _ in range(max_pages):
        data = bs(path, cur) or {}
        batch = data.get("items") or []
        items.extend(batch)
        nxt = data.get("next_page_params")
        if not batch or not nxt:
            return items, True
        cur = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.08)
    return items, False


def main():
    out = {"generated": datetime.now(timezone.utc).isoformat()}

    # Relay intents
    log("=== Relay requests ===")
    relay = {"by_user": None, "err": None}
    try:
        relay["by_user"] = http(f"{RELAY}/requests/v2?user={TARGET}&limit=50")
    except Exception as e:
        relay["err"] = str(e)
        log(f"  relay err {e}")
    reqs = []
    blob = relay.get("by_user")
    if isinstance(blob, dict):
        reqs = blob.get("requests") or blob.get("data") or []
        if not reqs and "requests" not in blob:
            log(f"  relay keys {list(blob.keys())[:20]}")
            # maybe the list is the blob
            if isinstance(blob.get("items"), list):
                reqs = blob["items"]
    elif isinstance(blob, list):
        reqs = blob
    log(f"  n={len(reqs)}")
    counterparts = []
    for r in reqs[:30]:
        user = (r.get("user") or r.get("data", {}).get("user") or "").lower()
        recip = (r.get("recipient") or r.get("data", {}).get("recipient") or "").lower()
        origin = r.get("originChainId") or (r.get("data") or {}).get("inTxs", [{}])
        data = r.get("data") or {}
        in_txs = data.get("inTxs") or r.get("inTxs") or []
        out_txs = data.get("outTxs") or r.get("outTxs") or []
        row = {
            "created": r.get("createdAt") or data.get("createdAt"),
            "user": user,
            "recipient": recip,
            "origin": r.get("originChainId") or data.get("inTxs", [{}])[0].get("chainId") if in_txs else None,
            "dest": r.get("destinationChainId"),
            "in": [
                {
                    "chain": t.get("chainId"),
                    "from": (t.get("from") or "").lower(),
                    "to": (t.get("to") or "").lower(),
                    "hash": t.get("hash"),
                    "amt": t.get("amount"),
                }
                for t in in_txs[:2]
            ],
            "out": [
                {
                    "chain": t.get("chainId"),
                    "from": (t.get("from") or "").lower(),
                    "to": (t.get("to") or "").lower(),
                    "hash": t.get("hash"),
                    "amt": t.get("amount"),
                }
                for t in out_txs[:2]
            ],
        }
        counterparts.append(row)
        log(
            f"  {row['created']} user={user[:10] if user else '-'} recip={recip[:10] if recip else '-'} in={row['in']} out={row['out']}"
        )
    out["relay"] = counterparts

    # PartyFactory recent launches
    log("\n=== PartyFactory launches ===")
    pfrom, _ = pages(f"/addresses/{PARTY}/transactions", {"filter": "from"}, max_pages=1)
    # actually we want txs TO party with method launch
    pto, _ = pages(f"/addresses/{PARTY}/transactions", {"filter": "to"}, max_pages=12)
    launches = []
    creators = Counter()
    for it in pto:
        if (it.get("method") or "") != "launch":
            continue
        frm = addr_of(it.get("from"))
        creators[frm] += 1
        launches.append(
            {
                "ts": it.get("timestamp"),
                "from": frm,
                "hash": it.get("hash"),
                "eth": it.get("value"),
            }
        )
    log(f"  launch txs in sample={len(launches)} unique creators={len(creators)}")
    for a, n in creators.most_common(15):
        mark = " << TARGET" if a == TARGET else ""
        log(f"    {n:3} {a}{mark}")
    same_hour = [x for x in launches if (x.get("ts") or "") >= "2026-08-15T18:00"]
    log(f"  since 18:00Z n={len(same_hour)}")
    for x in same_hour[:20]:
        mark = " << TARGET" if x["from"] == TARGET else ""
        log(f"    {x['ts']} {x['from']}{mark}")
    out["party_creators"] = creators.most_common()
    out["party_launches_sample"] = launches[:40]

    # ONGR first buyers (paginate to oldest)
    log("\n=== ONGR early buyers ===")
    xfers, exh = pages(f"/tokens/{ONGR}/transfers", {}, max_pages=12)
    xfers_sorted = sorted(xfers, key=lambda x: x.get("timestamp") or "")
    log(f"  xfers={len(xfers)} exh={exh} first={xfers_sorted[0].get('timestamp') if xfers_sorted else None}")
    early = []
    buyers = Counter()
    for x in xfers_sorted:
        ts = x.get("timestamp") or ""
        to = addr_of(x.get("to"))
        frm = addr_of(x.get("from"))
        if to in INFRA:
            continue
        buyers[to] += 1
        if ts <= "2026-08-15T19:55:00.000000Z":
            early.append({"ts": ts, "from": frm, "to": to, "method": x.get("method")})
    log("  first 20 non-infra dests:")
    seen = []
    for r in early:
        if r["to"] not in seen:
            seen.append(r["to"])
        if len(seen) <= 20:
            log(f"    {r['ts']} -> {r['to']} via {r['method']}")
    log(f"  unique early dests (<=19:55)={len(seen)}")
    out["ongr_early"] = early[:40]
    out["ongr_early_unique"] = seen

    # Cross-token holder overlap: top holders of 4 tokens
    log("\n=== holder overlap ===")
    hold = {}
    for name, ta in [("ONGR", ONGR), ("Odin", ODIN), ("TDIRTY", TDIRTY), ("SBTC", SBTC)]:
        hs, _ = pages(f"/tokens/{ta}/holders", {}, max_pages=2)
        addrs = []
        for h in hs:
            a = addr_of(h.get("address"))
            if a and a not in INFRA:
                addrs.append(a)
        hold[name] = addrs
        log(f"  {name} top non-infra n={len(addrs)}")
    sets = {k: set(v) for k, v in hold.items()}
    pairs = [
        ("ONGR", "Odin"),
        ("ONGR", "TDIRTY"),
        ("ONGR", "SBTC"),
        ("Odin", "TDIRTY"),
        ("Odin", "SBTC"),
        ("TDIRTY", "SBTC"),
    ]
    overlap = {}
    for a, b in pairs:
        inter = sets[a] & sets[b]
        overlap[f"{a}x{b}"] = list(inter)
        log(f"  {a} ∩ {b} = {len(inter)} {list(inter)[:8]}")
    all4 = sets["ONGR"] & sets["Odin"] & sets["TDIRTY"] & sets["SBTC"]
    log(f"  all4 = {len(all4)} {list(all4)[:8]}")
    out["holder_overlap"] = overlap
    out["holder_all4"] = list(all4)

    # 9efdc callers (from)
    log("\n=== 9efdc1a8 recent from ===")
    nine_to, _ = pages(f"/addresses/{NINE}/transactions", {"filter": "to"}, max_pages=6)
    callers = Counter()
    methods = Counter()
    for it in nine_to:
        callers[addr_of(it.get("from"))] += 1
        methods[it.get("method") or ""] += 1
    log(f"  methods {methods.most_common(8)}")
    log(f"  unique callers {len(callers)}")
    for a, n in callers.most_common(12):
        mark = " << TARGET" if a == TARGET else ""
        log(f"    {n:3} {a}{mark}")
    out["nine_callers"] = callers.most_common(20)

    # Who created CRUMBS / Hoodbot / LEGO they traded
    log("\n=== traded-token creators ===")
    created = {}
    for name, ta in [
        ("CRUMBS", "0xe0d05ea83582f97599211e9a321449adcbe05573"),
        ("Hoodbot", "0x5d35f7c2b99fcf35de8ca47fd1c80e4ffe32ecde"),
        ("LEGO_f6", "0xf6ec54f30124acbeae70645220f42cdc44dd6e1c"),
        ("GENESIS", "0xc367486cc27a232218fc91bc93c63ac1ec8abc73"),
        ("TCAN", "0xd7020736a3b5e3ba7978b6bf922b42f8217db584"),
    ]:
        t = bs(f"/tokens/{ta}") or {}
        # token page sometimes has no creator; use first mint transfer
        xfers, _ = pages(f"/tokens/{ta}/transfers", {}, max_pages=1)
        first = None
        if xfers:
            oldest_page_is_newest = True
        created[name] = {
            "name": t.get("name"),
            "holders": t.get("holders_count"),
            "newest_xfer": (xfers[0].get("timestamp") if xfers else None),
        }
        log(f"  {name} {t.get('name')} holders={t.get('holders_count')}")
    out["traded"] = created

    path = OUT / "coord.json"
    path.write_text(json.dumps(out, indent=2, default=str))
    log(f"\nwrote {path}")


if __name__ == "__main__":
    main()
