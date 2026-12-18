#!/usr/bin/env python3
"""Rank of our N+1 fills among same-token reactors, from the Desk tape + receipts.

Runs on the box (reads /var/lib/mirror/tape.jsonl, MIRROR_EXEC_RPC from mirror.env; never
prints the URL). For each `OurFill` row: our idx in the block, how many other txs carrying the
same token address landed ahead of us, and how many in total. idx 1 in every Nitro block is
the ArbOS internal tx, so the first user slot is idx 2.

Usage: idx_rank_census.py [--split-ns UNIX_NS] [--before N] [--after N]
  --split-ns  arrival_unix_ns boundary (e.g. the az1->az2 move); rows are bucketed before/after
  --before    max rows to sample before the split (newest first), default 40
  --after     max rows after the split, default 200
"""
import argparse
import json
import subprocess
import sys
import urllib.request

TAPE = "/var/lib/mirror/tape.jsonl"
ENV = "/var/lib/mirror/mirror.env"


def rpc_url():
    for line in open(ENV):
        if line.startswith("MIRROR_EXEC_RPC="):
            return line.split("=", 1)[1].strip().strip('"')
    sys.exit("MIRROR_EXEC_RPC not found")


def make_rpc(url):
    def rpc(method, params):
        req = urllib.request.Request(
            url,
            data=json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode(),
            headers={"Content-Type": "application/json"},
        )
        return json.load(urllib.request.urlopen(req, timeout=15)).get("result")

    return rpc


def fills():
    out = subprocess.run(["grep", "-F", '"OurFill"', TAPE], capture_output=True, text=True).stdout
    rows = []
    for line in out.splitlines():
        try:
            r = json.loads(line)
        except Exception:
            continue
        if r.get("decision") == "OurFill" and r.get("our_hash"):
            rows.append(r)
    return rows


def token_for(rows_all, r):
    if r.get("token"):
        return r["token"]
    for w in rows_all:
        if w.get("our_hash") == r.get("our_hash") and w.get("token"):
            return w["token"]
    return None


def analyse(rpc, r, tok):
    tx = rpc("eth_getTransactionByHash", [r["our_hash"]])
    if not tx or not tx.get("blockNumber"):
        return None
    blk = tx["blockNumber"]
    our_idx = int(tx["transactionIndex"], 16) + 1
    b = rpc("eth_getBlockByNumber", [blk, True])
    if not b:
        return None
    t = tok.lower().replace("0x", "")
    ahead, total, ahead_sizes = 0, 0, []
    for x in b["transactions"]:
        i = int(x["transactionIndex"], 16) + 1
        inp = (x.get("input") or "").lower()
        if t in inp and x["hash"].lower() != r["our_hash"].lower():
            total += 1
            if i < our_idx:
                ahead += 1
                ahead_sizes.append(len(inp) // 2 - 1)
    return {
        "block": int(blk, 16),
        "our_idx": our_idx,
        "block_txs": len(b["transactions"]),
        "same_token_ahead": ahead,
        "same_token_total": total,
        "rank": ahead + 1,
        "ahead_calldata": ahead_sizes,
        "entry_delta": r.get("entry_delta"),
        "leader": (r.get("leader") or "")[:10],
        "venue": r.get("venue"),
        "arrival_unix_ns": r.get("arrival_unix_ns"),
    }


def summarise(label, xs):
    if not xs:
        print(f"{label}: no rows")
        return
    ranks = sorted(x["rank"] for x in xs)
    idxs = sorted(x["our_idx"] for x in xs)
    n = len(xs)
    first = sum(1 for x in xs if x["rank"] == 1)
    top2 = sum(1 for x in xs if x["rank"] <= 2)
    print(
        f"{label}: n={n}  rank p50={ranks[n // 2]} p90={ranks[int(n * 0.9)]}  "
        f"first-reactor {100 * first / n:.0f}%  top-2 {100 * top2 / n:.0f}%  "
        f"our_idx p50={idxs[n // 2]}  same-token ahead mean={sum(x['same_token_ahead'] for x in xs) / n:.2f}"
    )


def pct_us(ns_vals, p):
    xs = sorted(ns_vals)
    if not xs:
        return None
    k = (len(xs) - 1) * p / 100.0
    i = int(k)
    j = min(i + 1, len(xs) - 1)
    return (xs[i] + (xs[j] - xs[i]) * (k - i)) / 1000.0


def pipeline_stats(joined):
    to_write = [r["write"] - r["first"] for r in joined if r.get("first") and r.get("write")]
    asm = [r["done"] - r["first"] for r in joined if r.get("first") and r.get("done")]
    waits = [r["wait"] for r in joined if r.get("wait") is not None]
    readers = [r.get("reader") for r in joined if r.get("reader")]
    return {
        "n": len(to_write),
        "p50_us": pct_us(to_write, 50),
        "p90_us": pct_us(to_write, 90),
        "asm_p50_us": pct_us(asm, 50),
        "wait_p50_us": pct_us(waits, 50),
        "reader": readers[0] if readers else None,
    }


def join_pipeline(wf_rows, dp_rows):
    dp_by_hash = {}
    for r in dp_rows:
        if r.get("decision") == "DualPath" and r.get("our_hash"):
            dp_by_hash[r["our_hash"]] = r
    joined = []
    for w in wf_rows:
        if w.get("decision") != "WouldFire":
            continue
        d = dp_by_hash.get(w.get("our_hash"))
        if not d:
            continue
        joined.append(
            {
                "first": w.get("t_first_byte_ns"),
                "write": d.get("t_seq_write_ns"),
                "done": w.get("t_frame_done_ns"),
                "wait": d.get("send_wait_ns"),
                "reader": w.get("reader"),
            }
        )
    return joined


def _fmt_us(v):
    if v is None:
        return "-"
    return f"{v:.0f}"


def print_pipeline(joined):
    if not any(r.get("first") for r in joined):
        return
    s = pipeline_stats(joined)
    print(
        f"pipeline n={s['n']} first_byte_to_write_us p50={_fmt_us(s['p50_us'])} "
        f"p90={_fmt_us(s['p90_us'])}  assembly_us p50={_fmt_us(s['asm_p50_us'])}  "
        f"send_wait_us p50={_fmt_us(s['wait_p50_us'])}  reader={s['reader'] or '-'}"
    )


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--split-ns", type=int, default=None)
    ap.add_argument("--before", type=int, default=40)
    ap.add_argument("--after", type=int, default=200)
    a = ap.parse_args()
    rpc = make_rpc(rpc_url())
    rows = fills()
    # WouldFire rows carry the token when OurFill does not; grep both cheaply.
    wf = subprocess.run(["grep", "-F", '"WouldFire"', TAPE], capture_output=True, text=True).stdout
    wf_rows = []
    for line in wf.splitlines():
        try:
            wf_rows.append(json.loads(line))
        except Exception:
            pass
    before, after = [], []
    for r in rows:
        ts = r.get("arrival_unix_ns") or 0
        (after if (a.split_ns is not None and ts >= a.split_ns) else before).append(r)
    before = before[-a.before :]
    after = after[-a.after :]
    res_b, res_a = [], []
    for bucket, res in ((before, res_b), (after, res_a)):
        for r in bucket:
            tok = token_for(wf_rows, r)
            if not tok:
                continue
            try:
                x = analyse(rpc, r, tok)
            except Exception as e:  # noqa: BLE001
                print("rpc error", type(e).__name__, file=sys.stderr)
                continue
            if x:
                res.append(x)
                print(json.dumps(x))
    print()
    summarise("BEFORE split" if a.split_ns else "ALL", res_b)
    if a.split_ns:
        summarise("AFTER split", res_a)
    dp = subprocess.run(["grep", "-F", '"DualPath"', TAPE], capture_output=True, text=True).stdout
    dp_rows = []
    for line in dp.splitlines():
        try:
            dp_rows.append(json.loads(line))
        except Exception:
            pass
    print_pipeline(join_pipeline(wf_rows, dp_rows))


if __name__ == "__main__":
    main()
