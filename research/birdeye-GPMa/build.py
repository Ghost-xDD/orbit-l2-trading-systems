import collections, datetime, html, json, sys
from pathlib import Path

ROOT = Path(__file__).parent
SEED = "GPMahrXtx5zqtMNXsyg4qbjS5ab4JEpzqC9HXnwVHxmS"
MIN_WR = 0.60
MIN_CLOSED = 5
DROP_TAGS = {"bundler", "dev", "sniper"}
MAX_TRADES = 1000

seed_tokens = {t["address"]: t for t in json.loads((ROOT / "seed_tokens.json").read_text())}
tt = json.loads((ROOT / "top_traders_7d.json").read_text())
summ = json.loads((ROOT / "wallet_summary_7d.json").read_text())

shared = collections.defaultdict(list)
tags = collections.defaultdict(set)
for tok, items in tt.items():
    sym = seed_tokens.get(tok, {}).get("symbol") or tok[:4]
    for i in items:
        shared[i["owner"]].append(sym)
        for tg in i.get("tags") or []:
            tags[i["owner"]].add(tg)

rows, errors = [], 0
for w, s in summ.items():
    if "error" in s:
        errors += 1
        continue
    c, p = s["counts"], s["pnl"]
    closed = c["total_win"] + c["total_loss"]
    wr = c["win_rate"]
    if wr is None or wr <= MIN_WR or closed < MIN_CLOSED:
        continue
    rows.append({
        "w": w, "wr": wr, "win": c["total_win"], "loss": c["total_loss"], "trades": c["total_trade"],
        "tokens": s["unique_tokens"], "real": p["realized_profit_usd"], "roi": p["realized_profit_percent"],
        "total": p["total_usd"], "shared": shared[w], "tags": sorted(tags[w]),
    })

rows.sort(key=lambda r: -r["real"])
profitable = [r for r in rows if r["real"] > 0]
followable = [
    r for r in profitable
    if r["trades"] <= MAX_TRADES and not (set(r["tags"]) & DROP_TAGS)
]
print(
    "summaries", len(summ), "errors", errors,
    "wr>60 and closed>=5:", len(rows), "profitable:", len(profitable),
    "followable:", len(followable),
)


def usd(x):
    return f"{'-' if x < 0 else ''}${abs(x):,.0f}"


def cell(r):
    syms = list(dict.fromkeys(r["shared"]))
    shown = ", ".join(html.escape(s) for s in syms[:5]) + (f" +{len(syms) - 5}" if len(syms) > 5 else "")
    return (
        f'<tr><td><a href="https://gmgn.ai/sol/address/{r["w"]}" target="_blank" rel="noreferrer">{r["w"]}</a></td>'
        f'<td>{r["wr"] * 100:.1f}%</td><td>{r["win"]}</td><td>{r["loss"]}</td><td>{r["trades"]}</td><td>{r["tokens"]}</td>'
        f'<td>{usd(r["real"])}</td><td>{r["roi"]:.1f}%</td><td>{usd(r["total"])}</td>'
        f'<td>{len(r["shared"])}</td><td class="l">{shown}</td><td class="l">{html.escape(" ".join(r["tags"]))}</td></tr>'
    )


src = (Path(__file__).resolve().parents[1] / "dune" / "sol_holders_7d.html").read_text()
head = src[: src.index("<h1>")].replace("Solana holders, 7 days", "Wallets from GPMahr tokens, 7d win rate")
head = head.replace(
    "td:first-child, th:first-child, td:last-child, th:last-child { text-align: left; }",
    "td:first-child, th:first-child, td.l, th.l { text-align: left; }",
)
tail = src[src.index('<div class="pager"'):]
now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M")
intro = (
    f'Seed wallet <a href="https://gmgn.ai/sol/address/{SEED}">{SEED}</a> traded {len(seed_tokens)} tokens in the last 30 days '
    f"(Birdeye wallet PnL details). For each token the top 20 traders by 7-day volume were taken from Birdeye, which gave {len(summ)} unique wallets. "
    f"Each was scored with Birdeye's 7-day wallet PnL summary. Win rate is Birdeye's: wins divided by wins plus losses on closed tokens. "
    f"Shared is how many of the seed's tokens the wallet appears in, with a sample of them. Tags are Birdeye's labels from the top-trader lists. "
    f"Each wallet opens its GMGN Solana page."
)
table_head = '<tr><th>Wallet</th><th>Win rate</th><th>Wins</th><th>Losses</th><th>Trades</th><th>Tokens</th><th>Realized</th><th>ROI</th><th>Total</th><th>Shared</th><th class="l">Shared tokens</th><th class="l">Tags</th></tr>'


def page_for(title, blurb, picked, filename):
    doc = head.replace("<title>Wallets from GPMahr tokens, 7d win rate</title>", f"<title>{html.escape(title)}</title>")
    page = f'''{doc}<h1>{title}</h1>
<p>{len(picked)} wallets, built {now} UTC. {blurb} {intro}</p>
<div class="wrap">
<table>
<thead>
{table_head}
</thead>
<tbody>
{chr(10).join(cell(r) for r in picked)}
</tbody>
</table>
</div>
{tail}'''
    (ROOT / filename).write_text(page)
    print("wrote", ROOT / filename, len(picked))


page_for(
    "Wallets from GPMahr tokens, 7d win rate over 60%",
    f"Kept: win rate above 60%, at least {MIN_CLOSED} closed trades (wins plus losses), positive realized profit. Sorted by realized profit.",
    profitable,
    "wallets_7d_wr60.html",
)
page_for(
    "Followable wallets from GPMahr tokens",
    f"Same cut as the full list, then dropped wallets Birdeye tagged bundler, dev, or sniper, and wallets with more than {MAX_TRADES:,} trades in 7 days. Sorted by realized profit.",
    followable,
    "wallets_7d_followable.html",
)
