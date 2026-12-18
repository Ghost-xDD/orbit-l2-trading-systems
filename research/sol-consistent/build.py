#!/usr/bin/env python3
"""Stage 3: Merge Dune 14d consistency metrics with 7d/30d stats and build HTML/JSON."""
from __future__ import annotations

import html
import json
import sys
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))

REF_WALLET = "8FE8iX3cgrc5x6eXgar2YJ7EAhASk4ymcbRh5oe1W65A"
DROP_TAGS = {"bundler", "dev", "sniper", "mev", "arb_bot", "scammer", "phishing"}
MIN_SOL_BALANCE = 0.01


def fnum(val, default: float = 0.0) -> float:
    try:
        if val is None or val == "":
            return default
        return float(val)
    except (TypeError, ValueError):
        return default


def inum(val, default: int = 0) -> int:
    try:
        if val is None or val == "":
            return default
        return int(float(val))
    except (TypeError, ValueError):
        return default


def fmt_usd(x: float) -> str:
    sign = "-" if x < 0 else ""
    a = abs(x)
    if a >= 1e6:
        return f"{sign}${a / 1e6:.2f}M"
    if a >= 1e3:
        return f"{sign}${a:,.0f}"
    return f"{sign}${a:.0f}"


def fmt_mcap(x: float) -> str:
    if x <= 0:
        return "—"
    if x >= 1e6:
        return f"${x / 1e6:.2f}M"
    if x >= 1e3:
        return f"${x / 1e3:.0f}k"
    return f"${x:.0f}"


def fmt_hold(sec: float) -> str:
    s = int(max(0, sec))
    if s < 60:
        return f"{s}s"
    if s < 3600:
        return f"{s // 60}m"
    h = s // 3600
    m = (s % 3600) // 60
    return f"{h}h {m}m" if m else f"{h}h"


def merge_and_filter(dune_rows: list[dict], gmgn_map: dict[str, dict]) -> list[dict]:
    out: list[dict] = []
    for r in dune_rows:
        w = r["wallet"]
        is_ref = (w == REF_WALLET) or bool(r.get("is_ref"))
        g = gmgn_map.get(w) or {}
        g7 = g.get("7d") or {}
        g30 = g.get("30d") or {}

        common = g7.get("common") or g30.get("common") or {}
        tags = [str(t).lower() for t in (common.get("tags") or []) if t]
        created_tokens = inum(common.get("created_token_count"), 0)

        if not is_ref:
            if set(tags) & DROP_TAGS:
                continue

        has_gmgn = bool(g7 or g30)
        sol_bal = fnum(g7.get("native_balance") or g30.get("native_balance"), -1.0)
        if not is_ref and has_gmgn and sol_bal >= 0 and sol_bal < MIN_SOL_BALANCE:
            continue

        p7 = g7.get("pnl_stat") or {}
        p30 = g30.get("pnl_stat") or {}

        gmgn_7d_usd = fnum(g7.get("realized_profit"), None) if g7 and "realized_profit" in g7 else None
        gmgn_30d_usd = fnum(g30.get("realized_profit"), None) if g30 and "realized_profit" in g30 else None
        if not is_ref and has_gmgn:
            if (gmgn_7d_usd is not None and gmgn_7d_usd < -500) and (gmgn_30d_usd is not None and gmgn_30d_usd <= 0):
                continue
            if gmgn_30d_usd is not None and gmgn_30d_usd < 0 and (gmgn_7d_usd is None or gmgn_7d_usd < 1000):
                continue

        gmgn_7d_wr = fnum(p7.get("winrate"), -1.0) * 100.0 if "winrate" in p7 and p7.get("winrate") is not None else None
        gmgn_30d_wr = fnum(p30.get("winrate"), -1.0) * 100.0 if "winrate" in p30 and p30.get("winrate") is not None else None

        win_30d = inum(p30.get("total_win") if "total_win" in p30 else p30.get("pnl_2x_5x_num"), 0)
        loss_30d = inum(p30.get("total_loss") if "total_loss" in p30 else p30.get("pnl_gt_5x_num"), 0)
        roi_30d = fnum(g30.get("roi_pct"), None) if "roi_pct" in g30 else None

        wr_closed = fnum(r.get("wr_closed"))
        wr_all = fnum(r.get("wr_all"))
        pump_app_pct = fnum(r.get("pump_app_pct"))
        pump_eco_pct = fnum(r.get("pump_eco_pct"))
        pct_green = fnum(r.get("pct_green_days"))
        net_14d = fnum(r.get("net_14d_usd"))
        net_7d = fnum(r.get("net_7d_usd"))
        med_entry_fdv = fnum(r.get("med_entry_fdv_usd"))
        p75_entry_fdv = fnum(r.get("p75_entry_fdv_usd"))
        grad_amm_pct = fnum(r.get("grad_amm_pct"), 100.0 - fnum(r.get("curve_vol_pct"), 0.0))
        curve_vol_pct = fnum(r.get("curve_vol_pct"), 100.0 - grad_amm_pct)
        med_buy_usd = fnum(r.get("med_buy_usd"))
        med_token_spent = fnum(r.get("med_token_spent_usd"))
        avg_win_usd = fnum(r.get("avg_win_usd"))
        p90_mult = fnum(r.get("p90_token_mult"))

        # Hard anti-trencher guard in Python as well (in case cached rows are passed)
        if not is_ref:
            if med_entry_fdv > 0 and med_entry_fdv < 20000:
                continue
            if curve_vol_pct > 35.0:
                continue
            if med_buy_usd > 0 and med_buy_usd < 100:
                continue

        effective_wr = gmgn_7d_wr if gmgn_7d_wr is not None else wr_all
        is_low_wr = (
            effective_wr <= 52.0
            or (gmgn_30d_wr is not None and gmgn_30d_wr <= 52.0)
            or wr_closed <= 52.0
            or wr_all <= 52.0
        )
        is_pump_app = pump_app_pct > 0.0
        is_pump_eco = pump_eco_pct >= 30.0 or is_pump_app

        out.append({
            "wallet": w,
            "is_ref": is_ref,
            "active_days": inum(r.get("active_days")),
            "pnl_days": inum(r.get("pnl_days")),
            "green_days": inum(r.get("green_days")),
            "pct_green_days": pct_green,
            "tokens_14d": inum(r.get("tokens")),
            "closed_tokens_14d": inum(r.get("closed_tokens")),
            "wins_14d": inum(r.get("wins")),
            "wr_closed_14d": wr_closed,
            "wr_all_14d": wr_all,
            "median_hold_s": inum(r.get("median_hold_s")),
            "med_win_hold_s": inum(r.get("med_win_hold_s")),
            "pct_under_60s": fnum(r.get("pct_under_60s")),
            "net_14d_usd": net_14d,
            "net_7d_usd": net_7d,
            "worst_day_usd": fnum(r.get("worst_day_usd")),
            "med_day_usd": fnum(r.get("med_day_usd")),
            "med_entry_fdv_usd": med_entry_fdv,
            "p75_entry_fdv_usd": p75_entry_fdv,
            "grad_amm_pct": grad_amm_pct,
            "curve_vol_pct": curve_vol_pct,
            "med_buy_usd": med_buy_usd,
            "med_token_spent_usd": med_token_spent,
            "avg_win_usd": avg_win_usd,
            "p90_token_mult": p90_mult,
            "unresolved_pct": fnum(r.get("unresolved_pct")),
            "pump_app_pct": pump_app_pct,
            "pump_eco_pct": pump_eco_pct,
            "total_txs": inum(r.get("total_txs")),
            "sol_balance": round(sol_bal, 2) if sol_bal >= 0 else None,
            "gmgn_7d_usd": round(gmgn_7d_usd, 0) if gmgn_7d_usd is not None else None,
            "gmgn_30d_usd": round(gmgn_30d_usd, 0) if gmgn_30d_usd is not None else None,
            "gmgn_7d_wr": round(gmgn_7d_wr, 1) if gmgn_7d_wr is not None else None,
            "gmgn_30d_wr": round(gmgn_30d_wr, 1) if gmgn_30d_wr is not None else None,
            "win_30d": win_30d,
            "loss_30d": loss_30d,
            "roi_30d": round(roi_30d, 1) if roi_30d is not None else None,
            "tags": tags,
            "is_pump_app": is_pump_app,
            "is_pump_eco": is_pump_eco,
            "is_low_wr": is_low_wr,
        })

    out.sort(
        key=lambda x: (
            1 if x["is_ref"] else 0,
            1 if (x["gmgn_30d_usd"] or 0) > 0 and (x["gmgn_7d_usd"] or 0) > 0 else 0,
            1 if x["is_pump_app"] else 0,
            round(x["pct_green_days"] / 5.0),
            x["net_14d_usd"],
        ),
        reverse=True,
    )
    return out


def render_row(r: dict) -> str:
    w = html.escape(r["wallet"])
    badge = ' <span class="badge ref">REF</span>' if r["is_ref"] else ""
    if r["pump_app_pct"] >= 5.0:
        badge += f' <span class="badge pump">PUMP APP {r["pump_app_pct"]:.0f}%</span>'
    elif r["pump_app_pct"] > 0:
        badge += f' <span class="badge pump-lite">APP {r["pump_app_pct"]:.1f}%</span>'
    g7_usd = fmt_usd(r["gmgn_7d_usd"]) if r["gmgn_7d_usd"] is not None else "—"
    g30_usd = fmt_usd(r["gmgn_30d_usd"]) if r["gmgn_30d_usd"] is not None else "—"
    g7_wr = f'{r["gmgn_7d_wr"]:.1f}%' if r["gmgn_7d_wr"] is not None else "—"
    g30_wr = f'{r["gmgn_30d_wr"]:.1f}%' if r["gmgn_30d_wr"] is not None else "—"
    sol_s = f'{r["sol_balance"]:,.1f}' if r["sol_balance"] is not None else "—"
    wl_s = f'{r["win_30d"]}W / {r["loss_30d"]}L' if (r["win_30d"] or r["loss_30d"]) else "—"
    p90_s = f'{r["p90_token_mult"]:.1f}x' if r.get("p90_token_mult") else "—"

    classes = ["row-item"]
    if r["is_pump_app"]:
        classes.append("tab-pump_app")
    if r["is_low_wr"]:
        classes.append("tab-low_wr")
    if r["is_pump_app"] and r["is_low_wr"]:
        classes.append("tab-pump_low_wr")
    if r["is_pump_eco"]:
        classes.append("tab-pump_eco")
    if r["is_ref"]:
        classes.append("ref-row")

    return (
        f'<tr class="{" ".join(classes)}">'
        f'<td class="l"><a href="https://gmgn.ai/sol/address/{w}" target="_blank" rel="noreferrer" title="{w}">{w}</a>{badge}</td>'
        f'<td class="up"><b>{r["green_days"]}/{r["pnl_days"]}</b> ({r["pct_green_days"]:.0f}%)</td>'
        f'<td><b>{fmt_mcap(r["med_entry_fdv_usd"])}</b> <span class="sub">({fmt_mcap(r["p75_entry_fdv_usd"])})</span></td>'
        f'<td>{r["grad_amm_pct"]:.0f}%</td>'
        f'<td>{fmt_usd(r["med_buy_usd"])}</td>'
        f'<td class="up">{fmt_usd(r["avg_win_usd"])} <span class="sub">({p90_s})</span></td>'
        f'<td class="up">{fmt_usd(r["net_14d_usd"])}</td>'
        f'<td>{fmt_usd(r["med_day_usd"])}</td>'
        f'<td class="{"dn" if r["worst_day_usd"] < 0 else ""}">{fmt_usd(r["worst_day_usd"])}</td>'
        f'<td class="{"up" if (r["gmgn_7d_usd"] or 0) > 0 else "dn"}">{g7_usd}</td>'
        f'<td class="{"up" if (r["gmgn_30d_usd"] or 0) > 0 else "dn"}">{g30_usd}</td>'
        f'<td>{g7_wr}</td>'
        f'<td>{g30_wr}</td>'
        f'<td>{r["wr_all_14d"]:.1f}% <span class="sub">({r["wr_closed_14d"]:.0f}% cl)</span></td>'
        f'<td>{wl_s}</td>'
        f'<td>{fmt_hold(r["median_hold_s"])}</td>'
        f'<td>{r["pct_under_60s"]:.0f}%</td>'
        f'<td>{r["closed_tokens_14d"]}/{r["tokens_14d"]}</td>'
        f'<td>{r["pump_app_pct"]:.1f}%</td>'
        f'<td>{sol_s}</td>'
        f"</tr>"
    )


def render_html(rows: list[dict], built_utc: str) -> str:
    n_all = len(rows)
    n_pump_app = sum(1 for r in rows if r["is_pump_app"])
    n_pump_low = sum(1 for r in rows if r["is_pump_app"] and r["is_low_wr"])
    n_low_wr = sum(1 for r in rows if r["is_low_wr"])
    n_pump_eco = sum(1 for r in rows if r["is_pump_eco"])
    body = "\n".join(render_row(r) for r in rows)

    return f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Solana Copyable Mid-Cap Consistent Winners (14d)</title>
<style>
  body {{ font: 13px/1.45 ui-sans-serif, system-ui, -apple-system, sans-serif; margin: 24px; color: #111; background: #fff; }}
  h1 {{ font-size: 20px; margin: 0 0 6px; }}
  p {{ margin: 0 0 12px; color: #333; max-width: 1240px; }}
  .tabs {{ display: flex; flex-wrap: wrap; gap: 6px; margin: 0 0 12px; }}
  .tabs button {{ border: 1px solid #d0d5dd; background: #fff; color: #344054; border-radius: 6px; padding: 6px 12px; cursor: pointer; font: inherit; font-weight: 500; }}
  .tabs button.on {{ background: #111; color: #fff; border-color: #111; }}
  .wrap {{ overflow-x: auto; }}
  table {{ border-collapse: collapse; width: 100%; }}
  th, td {{ text-align: right; padding: 6px 9px; border-bottom: 1px solid #eaecf0; white-space: nowrap; vertical-align: middle; }}
  th {{ font-size: 11px; text-transform: uppercase; letter-spacing: 0.03em; color: #475467; position: sticky; top: 0; background: #f9fafb; border-bottom: 1px solid #d0d5dd; }}
  td.l, th.l {{ text-align: left; }}
  td a {{ color: #0b57d0; text-decoration: none; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 12px; }}
  td a:hover {{ text-decoration: underline; }}
  tr.ref-row {{ background: #f0fdf4; }}
  tr:hover {{ background: #f8fafc; }}
  .badge {{ display: inline-block; font-size: 10px; font-weight: 700; padding: 1px 5px; border-radius: 4px; margin-left: 5px; vertical-align: middle; }}
  .badge.ref {{ background: #16a34a; color: #fff; }}
  .badge.pump {{ background: #eff8ff; color: #175cd3; border: 1px solid #b2ddff; }}
  .badge.pump-lite {{ background: #f2f4f7; color: #475467; }}
  .sub {{ color: #667085; font-size: 11px; }}
  .up {{ color: #067647; }}
  .dn {{ color: #b42318; }}
  .hidden {{ display: none; }}
</style>
</head>
<body>
<h1>Solana Copyable Mid-Cap Consistent Winners (No Low-Cap Trenchers)</h1>
<p>
  <b>{n_all}</b> wallets, built {html.escape(built_utc)} UTC. Modeled after reference wallet
  <a href="https://gmgn.ai/sol/address/{REF_WALLET}" target="_blank" rel="noreferrer">{REF_WALLET}</a>
  (median entry MCap ~$40k, p75 ~$142k, 89% graduated AMM volume, $241 median buy, $865 avg win).
  <b>Anti-trencher gates enforced:</b> median entry MCap &ge;$22k (p75 &ge;$60k), &ge;65% volume on graduated AMMs (Pumpswap / Meteora / Raydium, &le;35% raw bonding curve),
  median buy &ge;$100, median position &ge;$200, avg winning token &ge;+$200 (p90 &ge;1.55x), median hold 4m&ndash;24h (&le;20% sub-60s flips), and &ge;65% green days.
</p>
<div class="tabs">
  <button type="button" class="on" data-tab="all">All Copyable Winners · {n_all}</button>
  <button type="button" data-tab="pump_app">Pump.fun App Users · {n_pump_app}</button>
  <button type="button" data-tab="pump_low_wr">8FE8 Twins (Pump App + Low WR) · {n_pump_low}</button>
  <button type="button" data-tab="low_wr">Asymmetric Low-WR (&le;52% WR) · {n_low_wr}</button>
  <button type="button" data-tab="pump_eco">Pump Ecosystem (&ge;30%) · {n_pump_eco}</button>
</div>
<div class="wrap">
<table>
<thead>
<tr>
  <th class="l">Wallet</th>
  <th>Green Days (14d)</th>
  <th>Entry MCap (p75)</th>
  <th>Grad AMM</th>
  <th>Med Buy</th>
  <th>Avg Win (p90)</th>
  <th>14d Net (Dune)</th>
  <th>Med Day</th>
  <th>Worst Day</th>
  <th>7d Realized</th>
  <th>30d Realized</th>
  <th>7d WR</th>
  <th>30d WR</th>
  <th>14d Token WR</th>
  <th>30d W / L</th>
  <th>Med Hold</th>
  <th>&lt;60s</th>
  <th>Closed/Toks</th>
  <th>Pump App</th>
  <th>Live SOL</th>
</tr>
</thead>
<tbody>
{body}
</tbody>
</table>
</div>
<script>
const buttons = [...document.querySelectorAll(".tabs button")];
const rows = [...document.querySelectorAll("tbody tr.row-item")];
buttons.forEach((btn) => {{
  btn.addEventListener("click", () => {{
    const tab = btn.dataset.tab;
    buttons.forEach((b) => b.classList.toggle("on", b === btn));
    rows.forEach((tr) => {{
      if (tab === "all") {{
        tr.classList.remove("hidden");
      }} else {{
        tr.classList.toggle("hidden", !tr.classList.contains("tab-" + tab));
      }}
    }});
  }});
}});
</script>
</body>
</html>
"""


def main() -> None:
    dune_rows = json.loads((ROOT / "dune_14d.json").read_text())
    gmgn_path = ROOT / "gmgn_stats.json"
    gmgn_map = json.loads(gmgn_path.read_text()) if gmgn_path.is_file() else {}
    rows = merge_and_filter(dune_rows, gmgn_map)
    built = datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M")

    (ROOT / "wallets_consistent.json").write_text(json.dumps(rows, indent=2))
    (ROOT / "wallets_consistent.html").write_text(render_html(rows, built))
    print(
        f"Wrote {len(rows)} wallets to wallets_consistent.html and wallets_consistent.json "
        f"(pump_app={sum(1 for r in rows if r['is_pump_app'])}, "
        f"8fe8_twins={sum(1 for r in rows if r['is_pump_app'] and r['is_low_wr'])}, "
        f"low_wr={sum(1 for r in rows if r['is_low_wr'])})"
    )


if __name__ == "__main__":
    main()
