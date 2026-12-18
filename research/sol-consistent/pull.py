#!/usr/bin/env python3
"""Stage 1 & 2: Execute 14d Dune discovery SQL and enrich candidates via Birdeye 7d/30d PnL + Solana RPC balances."""
from __future__ import annotations

import json
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent
ENV_PATH = ROOT.parents[1] / "docs" / "superpowers" / ".env"
DUNE_OUT = ROOT / "dune_14d.json"
ENRICH_OUT = ROOT / "gmgn_stats.json"
BIRDEYE_BASE = "https://public-api.birdeye.so"
SOL_RPC = "https://api.mainnet-beta.solana.com"
MIN_GAP = 0.12
_last = [0.0]


def load_env() -> dict[str, str]:
    env: dict[str, str] = {}
    if ENV_PATH.is_file():
        for line in ENV_PATH.read_text().splitlines():
            s = line.strip()
            if s and not s.startswith("#") and "=" in s:
                k, v = s.split("=", 1)
                env[k.strip()] = v.strip().strip('"').strip("'")
    return env


def birdeye_get(path: str, key: str) -> dict:
    for attempt in range(6):
        wait = MIN_GAP - (time.time() - _last[0])
        if wait > 0:
            time.sleep(wait)
        _last[0] = time.time()
        req = urllib.request.Request(
            BIRDEYE_BASE + path,
            headers={"X-API-KEY": key, "x-chain": "solana", "accept": "application/json"},
        )
        try:
            with urllib.request.urlopen(req, timeout=45) as r:
                return json.load(r)
        except urllib.error.HTTPError as e:
            if e.code == 429:
                time.sleep(2 + attempt * 2)
                continue
            if e.code >= 500:
                time.sleep(1 + attempt)
                continue
            return {"success": False, "http": e.code}
        except Exception:
            time.sleep(1 + attempt)
    return {"success": False, "error": "retries exhausted"}


def fetch_sol_balances(wallets: list[str]) -> dict[str, float]:
    out: dict[str, float] = {}
    for i in range(0, len(wallets), 100):
        chunk = wallets[i : i + 100]
        body = json.dumps({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "getMultipleAccounts",
            "params": [chunk, {"encoding": "base64"}],
        }).encode()
        for attempt in range(4):
            try:
                req = urllib.request.Request(SOL_RPC, data=body, headers={"Content-Type": "application/json"})
                with urllib.request.urlopen(req, timeout=30) as resp:
                    vals = json.load(resp)["result"]["value"]
                for w, acc in zip(chunk, vals):
                    out[w] = round((acc["lamports"] if acc else 0) / 1e9, 3)
                break
            except Exception:
                time.sleep(1 + attempt)
    return out


def run_dune_query(force: bool = False) -> list[dict]:
    if DUNE_OUT.is_file() and not force:
        rows = json.loads(DUNE_OUT.read_text())
        print(f"Loaded {len(rows)} cached Dune rows from {DUNE_OUT.name}", flush=True)
        return rows

    key = load_env()["DUNE_API_KEY"]
    sql = (ROOT / "query_14d.sql").read_text()
    req = urllib.request.Request(
        "https://api.dune.com/api/v1/sql/execute",
        data=json.dumps({"sql": sql}).encode(),
        headers={"X-Dune-API-Key": key, "Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=60) as resp:
        eid = json.load(resp)["execution_id"]
    print(f"Submitted Dune execution {eid}, polling...", flush=True)

    for attempt in range(180):
        time.sleep(3)
        poll_req = urllib.request.Request(
            f"https://api.dune.com/api/v1/execution/{eid}/results?limit=1000",
            headers={"X-Dune-API-Key": key},
        )
        with urllib.request.urlopen(poll_req, timeout=60) as resp:
            data = json.load(resp)
        state = data.get("state", "")
        if data.get("is_execution_finished"):
            if state != "QUERY_STATE_COMPLETED":
                raise RuntimeError(f"Dune execution failed: {state} {data.get('error')}")
            rows = data.get("result", {}).get("rows", [])
            DUNE_OUT.write_text(json.dumps(rows, indent=2))
            print(f"Saved {len(rows)} Dune rows to {DUNE_OUT.name}", flush=True)
            return rows
        if attempt % 5 == 0:
            print(f"  [{attempt * 3}s] state={state}", flush=True)
    raise TimeoutError(f"Dune execution {eid} timed out")


def summary_to_stat(s: dict, sol_bal: float | None, existing: dict | None = None) -> dict:
    base = dict(existing or {})
    if sol_bal is not None and not base.get("native_balance"):
        base["native_balance"] = str(sol_bal)
    if not s or "counts" not in s or "pnl" not in s:
        return base
    c, p = s["counts"], s["pnl"]
    base["realized_profit"] = str(p.get("realized_profit_usd", 0.0))
    base["unrealized_profit"] = str(p.get("unrealized_usd", 0.0))
    base["total_profit"] = str(p.get("total_usd", 0.0))
    base["roi_pct"] = p.get("realized_profit_percent", 0.0)
    base["buy"] = c.get("total_buy", 0)
    base["sell"] = c.get("total_sell", 0)
    pnl_stat = dict(base.get("pnl_stat") or {})
    pnl_stat.setdefault("token_num", s.get("unique_tokens", 0))
    if c.get("win_rate") is not None:
        pnl_stat["winrate"] = c["win_rate"]
    pnl_stat["total_win"] = c.get("total_win", 0)
    pnl_stat["total_loss"] = c.get("total_loss", 0)
    base["pnl_stat"] = pnl_stat
    base.setdefault("common", {"tags": [], "created_token_count": 0})
    return base


def enrich_wallets(dune_rows: list[dict], max_wallets: int = 300) -> dict[str, dict]:
    got: dict[str, dict] = json.loads(ENRICH_OUT.read_text()) if ENRICH_OUT.is_file() else {}
    wallets = [r["wallet"] for r in dune_rows[:max_wallets]]
    print(f"Fetching live SOL balances for {len(wallets)} wallets...", flush=True)
    balances = fetch_sol_balances(wallets)

    todo = [
        w for w in wallets
        if w not in got
        or not (got[w].get("7d") or {}).get("realized_profit")
        or not (got[w].get("30d") or {}).get("realized_profit")
    ]
    print(f"Birdeye 7d+30d PnL summaries: {len(wallets)} target wallets, {len(todo)} to fetch", flush=True)

    bkey = load_env()["BIRDEYE_API_KEY"]
    for i, w in enumerate(todo, 1):
        entry = got.get(w) or {"7d": {}, "30d": {}}
        sol_bal = balances.get(w)
        for dur in ("7d", "30d"):
            if not (entry.get(dur) or {}).get("realized_profit"):
                r = birdeye_get(f"/wallet/v2/pnl/summary?wallet={w}&duration={dur}", bkey)
                if r.get("success") and r.get("data", {}).get("summary"):
                    entry[dur] = summary_to_stat(r["data"]["summary"], sol_bal, entry.get(dur))
                elif sol_bal is not None:
                    entry.setdefault(dur, {})["native_balance"] = str(sol_bal)
            elif sol_bal is not None and not entry[dur].get("native_balance"):
                entry[dur]["native_balance"] = str(sol_bal)
        got[w] = entry
        if i % 20 == 0 or i == len(todo):
            ENRICH_OUT.write_text(json.dumps(got, indent=2))
            print(f"  Enriched {i}/{len(todo)} wallets", flush=True)

    for w in wallets:
        if w in got and w in balances:
            for dur in ("7d", "30d"):
                if dur in got[w] and not got[w][dur].get("native_balance"):
                    got[w][dur]["native_balance"] = str(balances[w])
    ENRICH_OUT.write_text(json.dumps(got, indent=2))
    return got


if __name__ == "__main__":
    force_dune = "--force-dune" in sys.argv
    rows = run_dune_query(force=force_dune)
    if "--dune-only" not in sys.argv:
        enrich_wallets(rows)
