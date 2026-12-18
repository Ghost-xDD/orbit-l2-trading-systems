import json, sys, time, urllib.request, urllib.error
from pathlib import Path

ROOT = Path(__file__).parent
SEED = "GPMahrXtx5zqtMNXsyg4qbjS5ab4JEpzqC9HXnwVHxmS"
SKIP = {
    "So11111111111111111111111111111111111111112",
    "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v",
    "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB",
}

import os
env = {}
env_file = ROOT.parents[1] / ".env"
if env_file.is_file():
    for line in env_file.read_text().splitlines():
        line = line.strip()
        if line and not line.startswith("#") and "=" in line:
            k, v = line.split("=", 1)
            env[k.strip()] = v.strip().strip('"').strip("'")
KEY = os.environ.get("BIRDEYE_API_KEY") or env["BIRDEYE_API_KEY"]
BASE = "https://public-api.birdeye.so"
MIN_GAP = 0.12
_last = [0.0]


def call(method, path, body=None):
    for attempt in range(8):
        wait = MIN_GAP - (time.time() - _last[0])
        if wait > 0:
            time.sleep(wait)
        _last[0] = time.time()
        req = urllib.request.Request(
            BASE + path,
            data=json.dumps(body).encode() if body is not None else None,
            method=method,
            headers={"X-API-KEY": KEY, "x-chain": "solana", "accept": "application/json", "content-type": "application/json"},
        )
        try:
            with urllib.request.urlopen(req, timeout=60) as r:
                return json.load(r)
        except urllib.error.HTTPError as e:
            if e.code == 429:
                time.sleep(2 + attempt * 2)
                continue
            if e.code >= 500:
                time.sleep(1 + attempt)
                continue
            return {"success": False, "http": e.code, "body": e.read().decode()[:300]}
        except Exception as e:
            time.sleep(1 + attempt)
    return {"success": False, "error": "retries exhausted"}


def pull_tokens():
    out = ROOT / "seed_tokens.json"
    if out.exists():
        return json.loads(out.read_text())
    toks, off = [], 0
    while True:
        r = call("POST", "/wallet/v2/pnl/details", {
            "wallet": SEED, "duration": "30d", "sort_by": "last_trade", "sort_type": "desc", "limit": 100, "offset": off,
        })
        if not r.get("success"):
            print("details failed", r)
            sys.exit(1)
        page = r["data"]["tokens"]
        toks += page
        print("tokens", len(toks), flush=True)
        if len(page) < 100:
            break
        off += 100
    out.write_text(json.dumps(toks))
    return toks


def pull_top_traders(tokens):
    out = ROOT / "top_traders_7d.json"
    got = json.loads(out.read_text()) if out.exists() else {}
    todo = [t for t in tokens if t["address"] not in SKIP and t["address"] not in got]
    print("tokens to query", len(todo), "already", len(got), flush=True)
    for i, t in enumerate(todo):
        items = []
        for off in (0, 10):
            r = call("GET", f"/defi/v2/tokens/top_traders?address={t['address']}&time_frame=7d&sort_type=desc&sort_by=volume&offset={off}&limit=10")
            if not r.get("success"):
                items = None
                print("fail", t["address"], r, flush=True)
                break
            page = r["data"]["items"]
            items += page
            if len(page) < 10:
                break
        if items is not None:
            got[t["address"]] = items
        if i % 25 == 0:
            out.write_text(json.dumps(got))
            print(f"{i}/{len(todo)}", flush=True)
    out.write_text(json.dumps(got))
    return got


if __name__ == "__main__":
    toks = pull_tokens()
    print("seed tokens", len(toks))
    if "--tokens-only" in sys.argv:
        sys.exit(0)
    pull_top_traders(toks)
    print("done")
