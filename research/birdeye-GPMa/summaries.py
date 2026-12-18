import json, sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from pull import ROOT, SEED, call

tt = json.loads((ROOT / "top_traders_7d.json").read_text())
wallets = sorted({i["owner"] for items in tt.values() for i in items} - {SEED})
out = ROOT / "wallet_summary_7d.json"
got = json.loads(out.read_text()) if out.exists() else {}
todo = [w for w in wallets if w not in got]
print("wallets", len(wallets), "todo", len(todo), flush=True)
for i, w in enumerate(todo):
    r = call("GET", f"/wallet/v2/pnl/summary?wallet={w}&duration=7d")
    if r.get("success"):
        got[w] = r["data"]["summary"]
    else:
        got[w] = {"error": r.get("http") or r.get("message") or r.get("error")}
    if i % 100 == 0:
        out.write_text(json.dumps(got))
        print(f"{i}/{len(todo)}", flush=True)
out.write_text(json.dumps(got))
print("done")
