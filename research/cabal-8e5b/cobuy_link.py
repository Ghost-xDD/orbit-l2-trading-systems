import sys, json
sys.path.insert(0, ".")
import expand as e
e.RAIL_PAGES = 1
OUT = "out/"
members = {r["address"].lower() for r in json.load(open(OUT+"roster.json"))}
wl = json.load(open(OUT+"watchlist.json"))
funders = {f["address"].lower() for f in wl["funders"]}
rails = {a.lower() for a in wl["rails"]}
desk = members | funders
cands = json.load(open(OUT+"cobuy_candidates.json"))
cands = [c for c in cands if c["tokens"] >= 3]
print("candidates >=3 tokens:", len(cands), flush=True)
seen_rejected = set(e.REJECT)
out = []
for i, c in enumerate(cands, 1):
    a = c["address"]
    if a in seen_rejected: continue
    outs, co = e.transfers(a, "fromAddress")
    ins, ci = e.transfers(a, "toAddress")
    if co or ci:  # rail / exchange-like volume
        continue
    links = {}
    for r in ins:
        f = (r.get("from") or "").lower()
        if f in desk and e.val(r) > 0: links.setdefault(f, [0, 0]); links[f][0] += e.val(r)
    for r in outs:
        t = (r.get("to") or "").lower()
        if t in desk and e.val(r) > 0: links.setdefault(t, [0, 0]); links[t][1] += e.val(r)
    if links:
        print('HIT', a, 'tokens', c['tokens'], {k[2:8]:[round(v[0],3),round(v[1],3)] for k,v in links.items()}, flush=True)
        out.append({**c, "links": {k: [round(v[0],4), round(v[1],4)] for k, v in links.items()}, "n_out": len(outs)})
    if i % 25 == 0: print(f"  {i}/{len(cands)}", flush=True)
json.dump(out, open(OUT+"cobuy_linked.json", "w"), indent=1)
print("\nLINKED to desk:", len(out))
for r in sorted(out, key=lambda x: -x["tokens"]):
    ls = ", ".join(f"{k[2:8]}(in {v[0]}/out {v[1]})" for k, v in r["links"].items())
    print(r["address"], "tokens", r["tokens"], "n_out", r["n_out"], "|", ls)
