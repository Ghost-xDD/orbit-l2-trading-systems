import json
import re
import subprocess
import time
from datetime import datetime
from pathlib import Path

out = Path(__file__).resolve().parent
stats = out / "stats"
stats.mkdir(exist_ok=True)
index = json.loads((out / "trader-index.json").read_text())
log = out / "stats-progress.txt"


def say(msg):
    line = datetime.now().strftime("%H:%M:%S") + " " + msg
    print(line, flush=True)
    with log.open("a") as f:
        f.write(line + "\n")


def wait_ban(msg):
    m = re.search(r"resets at (\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2})", msg)
    if not m:
        say("ban without timestamp, sleeping 300s")
        time.sleep(300)
        return
    reset = datetime.strptime(m.group(1), "%Y-%m-%d %H:%M:%S")
    delay = (reset - datetime.now()).total_seconds() + 8
    if delay < 5:
        delay = 5
    say("banned until " + m.group(1) + ", sleeping " + str(int(delay)) + "s")
    time.sleep(delay)


def saved(address):
    dest = stats / (address.lower() + ".json")
    return dest.exists() and dest.stat().st_size > 40


already = sum(1 for w in index if saved(w["address"]))
say("wallets " + str(len(index)) + " already " + str(already))

for i, w in enumerate(index, 1):
    dest = stats / (w["address"].lower() + ".json")
    if saved(w["address"]):
        continue
    cmd = [
        "gmgn-cli",
        "portfolio",
        "stats",
        "--chain",
        "robinhood",
        "--period",
        "7d",
        "--wallet",
        w["address"],
        "--raw",
    ]
    while True:
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=45)
        if p.returncode == 0 and p.stdout.strip().startswith("{"):
            dest.write_text(p.stdout)
            break
        msg = (p.stderr or p.stdout or "")[-400:].replace("\n", " ")
        if "429" in msg or "RATE_LIMIT" in msg:
            wait_ban(msg)
            continue
        (stats / (w["address"].lower() + ".err")).write_text(msg)
        say("ERR " + str(i) + " " + w["address"] + " " + msg[:180])
        break
    if i % 50 == 0:
        done = sum(1 for w2 in index if saved(w2["address"]))
        say(str(i) + "/" + str(len(index)) + " saved " + str(done))
    time.sleep(0.4)

done = sum(1 for w in index if saved(w["address"]))
say("complete saved " + str(done) + "/" + str(len(index)))
