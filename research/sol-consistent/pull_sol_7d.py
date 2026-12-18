#!/usr/bin/env python3
"""
Pull & refresh Solana 7-day copy-tradeable candidate wallets:
  1. Single-scan Dune 7d SQL (`research/dune/dune_sol_copyable_7d.sql`) -> `dune_7d_candidates.json`
  2. 100-wallet batch GMGN 7d profit screening (`gmgn-cli portfolio profits --period 7d`) -> `gmgn_7d_profits_batch.json`
  3. Live per-wallet GMGN 7d stats verification (`gmgn-cli portfolio stats --period 7d`) -> `gmgn_7d_live.json`
  4. Optional Birdeye 7d per-token episode details (`/wallet/v2/pnl/details`) -> `birdeye_7d_details.json`
"""
import argparse
import json
import subprocess
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent
REPO = ROOT.parent.parent
ENV_FILE = REPO / "docs" / "superpowers" / ".env"

DUNE_SQL_PATH = REPO / "research" / "dune" / "dune_sol_copyable_7d.sql"
DUNE_7D_CACHE = ROOT / "dune_7d_candidates.json"
DUNE_14D_CACHE = ROOT / "dune_14d.json"
BATCH_PROFITS_CACHE = ROOT / "gmgn_7d_profits_batch.json"
GMGN_LIVE_CACHE = ROOT / "gmgn_7d_live.json"
DETAILS_CACHE = ROOT / "birdeye_7d_details.json"


def load_env_key(key_name: str) -> str:
    for line in ENV_FILE.read_text().splitlines():
        if line.startswith(f"{key_name}="):
            return line.split("=", 1)[1].strip()
    raise RuntimeError(f"{key_name} not found in {ENV_FILE}")


def run_dune_7d_sql() -> list[dict]:
    api_key = load_env_key("DUNE_API_KEY")
    sql = DUNE_SQL_PATH.read_text()
    req = urllib.request.Request(
        "https://api.dune.com/api/v1/sql/execute",
        data=json.dumps({"sql": sql, "performance": "medium"}).encode(),
        headers={"X-DUNE-API-KEY": api_key, "Content-Type": "application/json"},
        method="POST",
    )
    resp = json.loads(urllib.request.urlopen(req, timeout=20).read().decode())
    eid = resp["execution_id"]
    print(f"[dune] Submitted dune_sol_copyable_7d.sql -> execution_id={eid}", flush=True)

    t0 = time.time()
    while True:
        time.sleep(5)
        st_req = urllib.request.Request(
            f"https://api.dune.com/api/v1/execution/{eid}/status",
            headers={"X-DUNE-API-KEY": api_key},
        )
        st = json.loads(urllib.request.urlopen(st_req, timeout=20).read().decode())
        state = st.get("state")
        print(f"  [{int(time.time() - t0)}s] state={state}", flush=True)
        if state == "QUERY_STATE_COMPLETED":
            res_req = urllib.request.Request(
                f"https://api.dune.com/api/v1/execution/{eid}/results",
                headers={"X-DUNE-API-KEY": api_key},
            )
            res = json.loads(urllib.request.urlopen(res_req, timeout=30).read().decode())
            rows = (res.get("result") or {}).get("rows") or []
            existing = json.loads(DUNE_7D_CACHE.read_text()) if DUNE_7D_CACHE.exists() else []
            by_w = {r["wallet"]: r for r in existing}
            for r in rows:
                w = r["wallet"]
                by_w.setdefault(w, {}).update(r)
            merged = sorted(by_w.values(), key=lambda x: x.get("copy_score", 0), reverse=True)
            DUNE_7D_CACHE.write_text(json.dumps(merged, indent=2))
            return merged
        if state in ("QUERY_STATE_FAILED", "QUERY_STATE_CANCELLED"):
            raise RuntimeError(f"Dune query failed: {st}")


def fetch_gmgn_live(wallet: str) -> dict | None:
    try:
        res = subprocess.run(
            ["gmgn-cli", "portfolio", "stats", "--chain", "sol", "--period", "7d", "--wallet", wallet, "--raw"],
            capture_output=True,
            text=True,
            timeout=25,
        )
        if res.returncode == 0 and res.stdout.strip().startswith("{"):
            data = json.loads(res.stdout.strip())
            return data.get("data", data)
    except Exception as e:
        print(f"  [warn] gmgn-cli failed for {wallet[:10]}: {e}")
    return None


def main():
    parser = argparse.ArgumentParser(description="Pull & verify Solana 7d copyable candidates")
    parser.add_argument("--run-dune", action="store_true", help="Re-run single-scan Dune 7d SQL (~26-31 credits)")
    parser.add_argument("--refresh-gmgn", action="store_true", help="Fetch missing GMGN 7d stats for candidates")
    args = parser.parse_args()

    if args.run_dune or not DUNE_7D_CACHE.exists():
        run_dune_7d_sql()

    d7 = json.loads(DUNE_7D_CACHE.read_text()) if DUNE_7D_CACHE.exists() else []
    gm_live = json.loads(GMGN_LIVE_CACHE.read_text()) if GMGN_LIVE_CACHE.exists() else {}

    if args.refresh_gmgn:
        missing = [r["wallet"] for r in d7 if r["wallet"] not in gm_live]
        print(f"[gmgn] Fetching live 7d stats for {len(missing)} uncached Dune 7d candidates...")
        for w in missing:
            time.sleep(1.75)
            st = fetch_gmgn_live(w)
            if st:
                gm_live[w] = st
                GMGN_LIVE_CACHE.write_text(json.dumps(gm_live, indent=2))

    print(f"Ready: {len(d7)} Dune 7d candidates | {len(gm_live)} live GMGN 7d verified profiles.")


if __name__ == "__main__":
    main()
