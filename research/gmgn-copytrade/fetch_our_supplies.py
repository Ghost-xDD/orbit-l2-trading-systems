#!/usr/bin/env python3
"""Fetch total_supply + creation_timestamp for our own 626 traded tokens."""
import json
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor

addrs = [l.strip() for l in open("/tmp/our_tokens.txt") if l.strip()]


def fetch(addr, tries=3):
    for attempt in range(tries):
        try:
            out = subprocess.run(
                ["gmgn-cli", "token", "info", "--chain", "robinhood", "--address", addr, "--raw"],
                capture_output=True, text=True, timeout=15,
            ).stdout
            d = json.loads(out)
            return addr, d.get("total_supply"), d.get("creation_timestamp")
        except Exception:
            time.sleep(1 + attempt)
    return addr, None, None


results = {}
n_done = 0
with ThreadPoolExecutor(max_workers=4) as ex:
    for addr, supply, creation in ex.map(fetch, addrs):
        results[addr] = {"total_supply": supply, "creation_timestamp": creation}
        n_done += 1
        if n_done % 50 == 0:
            print(f"{n_done}/{len(addrs)}", flush=True)

json.dump(results, open("/tmp/our_token_supplies.json", "w"))
n_ok = sum(1 for v in results.values() if v["total_supply"])
print(f"done. {n_ok}/{len(results)} resolved total_supply")
