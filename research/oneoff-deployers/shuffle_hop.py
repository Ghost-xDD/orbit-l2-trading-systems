#!/usr/bin/env python3
"""One hop on 93a7/f300 shuffle counterparties: prior-token spray vs sell→ETH.

NEXORA T−120s reconstitution window on 93a7 is 19:22:36–19:23:04Z.
Previous desk token in the sample is CASHHIPPO (f300, 19:02:07Z).
"""
from __future__ import annotations

import json
import time
import urllib.parse
import urllib.request
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
OUT.mkdir(parents=True, exist_ok=True)

BS = "https://robinhoodchain.blockscout.com/api/v2"
UA = "degen-oneoff-shuffle/1.0"

NEXORA = "0x088fdfe447c296408323348af1f9722471474f2e"
CASHHIPPO = "0xc83b5347f1055ae2e6d14e81d549465430b558e9"
SPAWNER_93A7 = "0x93a7b03eb0eb95db7cf24babbdd87a43dfb8e74b"
SPAWNER_F300 = "0xf30029412c43db46c5b31bef9067c6a1014e5256"
CREATOR_BB99 = "0xbb99ae1d46bcb625c45d77fd1e5fefe4fb4a6cb0"

UNWRAP = {
    "0x425ef5986d221d99a39b98b31ff6e10f66148cf5": "buy_wrapper_425",
    "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f": "RelayRouterV3",
    "0xcaf681a66d020601342297493863e78c959e5cb2": "uniswap",
    "0x0bd7d308f8e1639fab988df18a8011f41eacad73": "WETH",
}

SHUFFLE = [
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
]

NEXORA_T0 = datetime.fromisoformat("2026-08-12T19:23:33+00:00").timestamp()
CASH_T0 = datetime.fromisoformat("2026-08-12T19:02:07+00:00").timestamp()
SHUFFLE_START = datetime.fromisoformat("2026-08-12T19:22:36+00:00").timestamp()
SHUFFLE_END = datetime.fromisoformat("2026-08-12T19:23:09+00:00").timestamp()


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
            time.sleep(0.7 * (i + 1))
    raise RuntimeError(last)


def pages(path: str, max_pages: int):
    params = None
    for _ in range(max_pages):
        data = http(path, params)
        items = data.get("items") or []
        yield from items
        nxt = data.get("next_page_params")
        if not nxt or not items:
            return
        params = {k: v for k, v in nxt.items() if v is not None}
        time.sleep(0.1)


def wei_eth(v) -> float:
    try:
        return int(str(v)) / 1e18
    except Exception:
        return 0.0


def parse_ts(ts) -> float | None:
    if not ts:
        return None
    return datetime.fromisoformat(str(ts).replace("Z", "+00:00")).timestamp()


def tok_amt(it: dict) -> float:
    tot = it.get("total")
    if isinstance(tot, dict):
        v = tot.get("value") or "0"
        dec = int(tot.get("decimals") or 18)
        try:
            return int(str(v)) / (10**dec)
        except Exception:
            return 0.0
    try:
        return int(str(it.get("value") or 0)) / 1e18
    except Exception:
        return 0.0


def token_touch(token: str, wallet: str, t0: float, t1: float, max_pages: int = 8) -> list[dict]:
    wallet = wallet.lower()
    rows = []
    for it in pages(f"/addresses/{wallet}/token-transfers", max_pages):
        ts = parse_ts(it.get("timestamp"))
        tok = ((it.get("token") or {}).get("address") or "").lower()
        if tok != token.lower():
            continue
        if ts is None or ts < t0 or ts > t1:
            if ts is not None and ts < t0:
                break
            continue
        frm = ((it.get("from") or {}).get("hash") or "").lower()
        to = ((it.get("to") or {}).get("hash") or "").lower()
        rows.append(
            {
                "ts": it.get("timestamp"),
                "from": frm,
                "to": to,
                "amt": round(tok_amt(it), 4),
                "tx": it.get("tx_hash") or it.get("transaction_hash"),
                "method": it.get("method"),
                "dir": "in" if to == wallet else "out",
            }
        )
    return rows


def eth_window(wallet: str, t0: float, t1: float, max_pages: int = 8) -> dict:
    wallet = wallet.lower()
    ins, outs, calls = [], [], Counter()
    stop = t0 - 20

    def ts_ok(ts):
        return ts is not None and t0 <= ts <= t1

    for it in pages(f"/addresses/{wallet}/transactions", max_pages):
        ts = parse_ts(it.get("timestamp"))
        if ts is not None and ts < stop:
            break
        st = (it.get("status") or "").lower()
        if st and st not in ("ok", "success", "1"):
            continue
        frm = ((it.get("from") or {}).get("hash") or "").lower()
        to = ((it.get("to") or {}).get("hash") or "").lower() if it.get("to") else ""
        eth = wei_eth(it.get("value"))
        method = it.get("method") or ""
        if to in UNWRAP:
            calls[UNWRAP[to]] += 1
        if not ts_ok(ts) or eth < 1e-9:
            continue
        rec = {
            "eth": round(eth, 6),
            "ts": it.get("timestamp"),
            "peer": to if frm == wallet else frm,
            "method": method,
            "kind": "native",
            "tx": it.get("hash"),
        }
        if frm == wallet:
            outs.append(rec)
        elif to == wallet:
            ins.append({**rec, "unwrap": UNWRAP.get(frm)})

    for it in pages(f"/addresses/{wallet}/internal-transactions", max_pages):
        ts = parse_ts(it.get("timestamp"))
        if ts is not None and ts < stop:
            break
        if not ts_ok(ts):
            continue
        eth = wei_eth(it.get("value"))
        if eth < 1e-9:
            continue
        frm = ((it.get("from") or {}).get("hash") or "").lower()
        to = ((it.get("to") or {}).get("hash") or "").lower()
        rec = {
            "eth": round(eth, 6),
            "ts": it.get("timestamp"),
            "peer": to if frm == wallet else frm,
            "kind": "internal",
            "tx": it.get("transaction_hash") or it.get("hash"),
            "unwrap": UNWRAP.get(frm) if to == wallet else UNWRAP.get(to),
        }
        if to == wallet:
            ins.append(rec)
        elif frm == wallet:
            outs.append(rec)

    return {
        "eth_in": round(sum(x["eth"] for x in ins), 6),
        "eth_out": round(sum(x["eth"] for x in outs), 6),
        "n_in": len(ins),
        "n_out": len(outs),
        "unwrap_calls": dict(calls),
        "ins": sorted(ins, key=lambda r: r["ts"] or "")[:12],
        "outs": sorted(outs, key=lambda r: r["ts"] or "")[:12],
        "in_peers": Counter((x.get("unwrap") or x["peer"][:10]) for x in ins).most_common(8),
    }


def main() -> None:
    # token transfers: CASHHIPPO spray window (T0 to shuffle) and NEXORA spray (T0+11s to +80s)
    log("profiling 12 shuffle counterparties…")
    rows = []
    spray_cash = 0
    sold_cash = 0
    funded_by_unwrap = 0
    for i, w in enumerate(SHUFFLE):
        log(f"[{i+1}/12] {w[:10]}")
        cash = token_touch(CASHHIPPO, w, CASH_T0, SHUFFLE_END, max_pages=10)
        nex = token_touch(NEXORA, w, NEXORA_T0, NEXORA_T0 + 120, max_pages=6)
        # ETH in the 8 minutes before they paid 93a7 (CASHHIPPO dump window → shuffle)
        eth = eth_window(w, CASH_T0, SHUFFLE_END, max_pages=8)
        cash_in = [x for x in cash if x["dir"] == "in"]
        cash_out = [x for x in cash if x["dir"] == "out"]
        if cash_in:
            spray_cash += 1
        if cash_out:
            sold_cash += 1
        if any(x.get("unwrap") for x in eth["ins"]):
            funded_by_unwrap += 1
        paid_93 = [x for x in eth["outs"] if (x.get("peer") or "").lower() == SPAWNER_93A7]
        from_93 = [x for x in eth["ins"] if (x.get("peer") or "").lower() == SPAWNER_93A7]
        rec = {
            "address": w,
            "cashhippo_in": cash_in[:6],
            "cashhippo_out": cash_out[:6],
            "n_cash_in": len(cash_in),
            "n_cash_out": len(cash_out),
            "nexora_in": [x for x in nex if x["dir"] == "in"][:4],
            "eth": eth,
            "paid_93a7": paid_93,
            "from_93a7": from_93,
        }
        rows.append(rec)
        log(
            f"    cash_in={len(cash_in)} cash_out={len(cash_out)} "
            f"eth_in={eth['eth_in']} eth_out={eth['eth_out']} "
            f"unwrap_calls={eth['unwrap_calls']} paid_93={len(paid_93)}"
        )

    # f300 CASHHIPPO T-120s already in t120; here hop f300's own shuffle if present in nexora_ring
    log("f300 CASHHIPPO-window ETH…")
    f300 = eth_window(SPAWNER_F300, CASH_T0 - 180, CASH_T0, max_pages=8)
    log(f"  f300 T-180s eth_in={f300['eth_in']} n_in={f300['n_in']} peers={f300['in_peers']}")

    log("93a7 NEXORA-window ETH…")
    a93 = eth_window(SPAWNER_93A7, SHUFFLE_START - 10, SHUFFLE_END, max_pages=6)
    log(f"  93a7 shuffle eth_in={a93['eth_in']} eth_out={a93['eth_out']} n_in={a93['n_in']}")

    snapshot = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "hypothesis": "shuffle mesh reconstitutes launch ETH from prior-token spray wallets",
        "windows": {
            "cashhippo_t0": datetime.fromtimestamp(CASH_T0, tz=timezone.utc).isoformat(),
            "nexora_t0": datetime.fromtimestamp(NEXORA_T0, tz=timezone.utc).isoformat(),
            "shuffle": [
                datetime.fromtimestamp(SHUFFLE_START, tz=timezone.utc).isoformat(),
                datetime.fromtimestamp(SHUFFLE_END, tz=timezone.utc).isoformat(),
            ],
        },
        "n_shuffle": len(SHUFFLE),
        "n_received_cashhippo": spray_cash,
        "n_sold_cashhippo": sold_cash,
        "n_eth_from_unwrap": funded_by_unwrap,
        "counterparties": rows,
        "f300_pre_cashhippo": f300,
        "a93_shuffle": a93,
        "bb99": CREATOR_BB99,
        "tokens": {"nexora": NEXORA, "cashhippo": CASHHIPPO},
    }
    dest = OUT / "shuffle_hop.json"
    dest.write_text(json.dumps(snapshot, indent=2, default=str) + "\n")
    log(f"\nwrote {dest}")
    log(
        f"CASHHIPPO spray received by {spray_cash}/12; sold by {sold_cash}/12; "
        f"ETH from unwrap {funded_by_unwrap}/12"
    )


if __name__ == "__main__":
    main()
