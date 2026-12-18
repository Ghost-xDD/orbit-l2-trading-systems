#!/usr/bin/env python3
"""Robinhood tokens on GMGN trending, created in the last 4 days.

Writes trending.html next to this file. Rank is GMGN's default trending order.
"""
import html
import json
import subprocess
import time
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent
CHAIN = "robinhood"
MAX_AGE = "4d"
INTERVALS = ("1h", "6h", "24h")
LIMIT = 100


def fetch(interval):
    p = subprocess.run(
        [
            "gmgn-cli", "market", "trending",
            "--chain", CHAIN,
            "--interval", interval,
            "--order-by", "default",
            "--direction", "desc",
            "--limit", str(LIMIT),
            "--max-created", MAX_AGE,
            "--raw",
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    if p.returncode != 0 or not (p.stdout or "").lstrip().startswith("{"):
        err = ((p.stderr or "") + "\n" + (p.stdout or ""))[-400:]
        raise SystemExit(f"trending {interval} failed: {err}")
    return json.loads(p.stdout)["data"]["rank"]


def num(x, default=0.0):
    try:
        return float(x)
    except (TypeError, ValueError):
        return default


def ts_sec(x):
    v = num(x)
    if v > 1e12:
        v /= 1000
    return v


def usd(x):
    v = num(x)
    sign = "-" if v < 0 else ""
    a = abs(v)
    if a >= 1e9:
        return f"{sign}${a / 1e9:.2f}B"
    if a >= 1e6:
        return f"{sign}${a / 1e6:.2f}M"
    if a >= 1e3:
        return f"{sign}${a / 1e3:.1f}k"
    if a >= 1:
        return f"{sign}${a:.0f}"
    return f"{sign}${a:.2f}"


def price(x):
    v = num(x)
    if v >= 1000:
        return f"${v:,.0f}"
    if v >= 1:
        return f"${v:,.2f}"
    if v >= 0.01:
        return f"${v:.4f}"
    if v == 0:
        return "$0"
    return f"${v:.10f}".rstrip("0").rstrip(".")


def pct(x):
    v = num(x)
    sign = "+" if v > 0 else ""
    if abs(v) >= 100:
        return f"{sign}{v:,.0f}%"
    return f"{sign}{v:.1f}%"


def age(created, now):
    if not created:
        return ""
    s = max(0, now - created)
    if s < 3600:
        return f"{int(s // 60)}m"
    if s < 48 * 3600:
        h = s / 3600
        return f"{h:.0f}h" if h >= 10 else f"{h:.1f}h"
    days = int(s // 86400)
    hours = int((s % 86400) // 3600)
    return f"{days}d {hours}h"


def cls_pct(x):
    v = num(x)
    if v > 0:
        return "up"
    if v < 0:
        return "dn"
    return ""


def row(t, now):
    addr = t.get("address") or ""
    symbol = html.escape(t.get("symbol") or "?")
    name = html.escape(t.get("name") or "")
    created = ts_sec(t.get("creation_timestamp"))
    href = f"https://gmgn.ai/robinhood/token/{html.escape(addr)}"
    chg = t.get("price_change_percent")
    bundler = t.get("bundler_rate")
    bundler_s = "" if bundler in (None, "") else f"{num(bundler) * 100:.1f}%"
    return (
        "<tr>"
        f"<td>{html.escape(str(t.get('rank') or ''))}</td>"
        f'<td class="l"><a href="{href}" target="_blank" rel="noreferrer">{symbol}</a>'
        f'<div class="sub">{name}</div></td>'
        f"<td>{age(created, now)}</td>"
        f"<td>{price(t.get('price'))}</td>"
        f'<td class="{cls_pct(chg)}">{pct(chg)}</td>'
        f"<td>{usd(t.get('volume'))}</td>"
        f"<td>{usd(t.get('market_cap'))}</td>"
        f"<td>{usd(t.get('liquidity'))}</td>"
        f"<td>{int(num(t.get('swaps'))):,}</td>"
        f"<td>{int(num(t.get('holder_count'))):,}</td>"
        f"<td>{usd(t.get('history_highest_market_cap'))}</td>"
        f"<td>{bundler_s}</td>"
        f"<td>{int(num(t.get('smart_degen_count'))):,}</td>"
        "</tr>"
    )


def main():
    now = time.time()
    boards = {}
    for i, interval in enumerate(INTERVALS):
        if i:
            time.sleep(1)
        boards[interval] = fetch(interval)
        print(interval, len(boards[interval]))
    (ROOT / "trending.json").write_text(json.dumps({"fetched": now, "boards": boards}))
    built = datetime.fromtimestamp(now, timezone.utc).strftime("%Y-%m-%d %H:%M")
    sections = []
    for interval, rows in boards.items():
        body = "\n".join(row(t, now) for t in rows)
        hidden = "" if interval == INTERVALS[0] else " hidden"
        sections.append(
            f'<div class="board{hidden}" data-interval="{interval}">\n'
            f"<table>\n<thead>\n"
            "<tr><th>#</th><th class=\"l\">Token</th><th>Age</th><th>Price</th>"
            f"<th>{interval}</th><th>Volume</th><th>MCap</th><th>Liq</th>"
            "<th>Swaps</th><th>Holders</th><th>ATH</th><th>Bundler</th><th>Smart</th></tr>\n"
            f"</thead>\n<tbody>\n{body}\n</tbody>\n</table>\n</div>"
        )
    buttons = "\n".join(
        f'<button type="button" data-interval="{iv}"{" class=\"on\"" if i == 0 else ""}>{iv} · {len(boards[iv])}</button>'
        for i, iv in enumerate(INTERVALS)
    )
    doc = f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Robinhood trending, max age 4d</title>
<style>
  body {{ font: 14px/1.45 ui-sans-serif, system-ui, sans-serif; margin: 24px; color: #111; }}
  h1 {{ font-size: 20px; margin: 0 0 8px; }}
  p {{ margin: 0 0 12px; color: #333; max-width: 980px; }}
  .tabs {{ display: flex; gap: 6px; margin: 0 0 8px; }}
  .tabs button {{ border: 1px solid #ddd; background: #fff; color: #333; border-radius: 6px; padding: 6px 10px; cursor: pointer; font: inherit; }}
  .tabs button.on {{ background: #111; color: #fff; border-color: #111; }}
  .wrap {{ overflow-x: auto; }}
  table {{ border-collapse: collapse; width: 100%; }}
  th, td {{ text-align: right; padding: 6px 10px; border-bottom: 1px solid #e5e5e5; white-space: nowrap; vertical-align: top; }}
  th {{ font-size: 12px; color: #555; position: sticky; top: 0; background: #fff; }}
  td.l, th.l {{ text-align: left; }}
  td a {{ color: #0b57d0; text-decoration: none; font-weight: 600; }}
  td a:hover {{ text-decoration: underline; }}
  .sub {{ color: #777; font-size: 12px; font-weight: 400; max-width: 220px; overflow: hidden; text-overflow: ellipsis; }}
  .up {{ color: #0a7a32; }}
  .dn {{ color: #b42318; }}
  .hidden {{ display: none; }}
</style>
</head>
<body>
<h1>Robinhood trending</h1>
<p>{len(boards["1h"])} on 1h, {len(boards["6h"])} on 6h, {len(boards["24h"])} on 24h, built {built} UTC. GMGN trending on Robinhood, default rank, tokens created in the last 4 days. Change is the price move over the selected window. Each symbol opens the GMGN token page.</p>
<div class="tabs">
{buttons}
</div>
<div class="wrap">
{chr(10).join(sections)}
</div>
<script>
const buttons = [...document.querySelectorAll(".tabs button")];
const boards = [...document.querySelectorAll(".board")];
buttons.forEach((btn) => {{
  btn.addEventListener("click", () => {{
    const iv = btn.dataset.interval;
    buttons.forEach((b) => b.classList.toggle("on", b === btn));
    boards.forEach((el) => el.classList.toggle("hidden", el.dataset.interval !== iv));
  }});
}});
</script>
</body>
</html>
"""
    out = ROOT / "trending.html"
    out.write_text(doc)
    print("wrote", out)


if __name__ == "__main__":
    main()
