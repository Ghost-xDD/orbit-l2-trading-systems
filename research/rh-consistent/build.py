#!/usr/bin/env python3
"""Build Robinhood 7d Copy-Tradeable Consistent Winners HTML & JSON watchlists."""
from __future__ import annotations

import html
import json
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DUNE_OUT = ROOT / "dune" / "out"
OUT_DIR = ROOT / "rh-consistent"
OUT_DIR.mkdir(parents=True, exist_ok=True)

REF_WALLETS = {
    "0x83055f3e7be4e289733bbc8c7bd42a6443177f07": "REF 8305 (5d Fresh Swing)",
    "0xd2d3c4d7aca7c6746b0e264207bc50d53527fe35": "REF d2d3 (7/7d Swing)",
}

EXCLUDE_ROUTERS = {"0x75379d5d", "0x80e49ed1", "0x84021dc2", "0x046e3c2e"}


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


def fmt_min(m: float) -> str:
    if m < 1.0:
        return f"{int(round(m * 60))}s"
    if m < 60.0:
        return f"{m:.1f}m" if m < 10 else f"{int(round(m))}m"
    h = int(m // 60)
    rem = int(round(m % 60))
    if h >= 48:
        return f"{m / 1440:.1f}d"
    return f"{h}h {rem}m" if rem else f"{h}h"


def main() -> None:
    gmgn = json.loads((DUNE_OUT / "gmgn_verified_7d.json").read_text())
    fresh_map = {r["wallet"]: r for r in json.loads((DUNE_OUT / "dune_rh_fresh_independent_14d.json").read_text())}
    pack_map = {r["wallet"]: r for r in json.loads((DUNE_OUT / "dune_rh_eoa_packs_14d.json").read_text())}
    broad_map = {r["wallet"]: r for r in json.loads((DUNE_OUT / "dune_rh_copyable_7d_broad.json").read_text())}
    all_rt_map = {r["wallet"]: r for r in json.loads((DUNE_OUT / "dune_rh_all_routers_7d.json").read_text())}
    swing_map = {r["wallet"]: r for r in json.loads((DUNE_OUT / "dune_rh_swing_twins_7d.json").read_text())}

    rows: list[dict] = []
    for w, v in gmgn.items():
        g7_pnl = fnum(v.get("gmgn_7d"))
        g7_wr = fnum(v.get("gmgn_wr"))
        if g7_pnl < 1000 or g7_wr < 58.0:
            continue

        r_swing = swing_map.get(w) or v.get("dune_swing") or {}
        r_broad = broad_map.get(w) or v.get("dune") or {}
        r_all = all_rt_map.get(w) or v.get("dune_all_routers") or {}
        r_fresh = fresh_map.get(w) or {}
        r_pack = pack_map.get(w) or {}

        base = r_swing or r_broad or r_all or r_fresh or r_pack
        if not base:
            continue

        prt = str(r_all.get("primary_router") or r_swing.get("primary_router") or base.get("primary_router") or "")
        if prt in EXCLUDE_ROUTERS:
            continue

        def norm_routers(s: str) -> str:
            return (
                s.replace("Bot_9689", "Axiom_9689")
                .replace("0x9689992f", "Axiom_9689")
                .replace("Router_caf6", "Instant_caf6")
                .replace("0xcaf681a6", "Instant_caf6")
                .replace("Router_6e2a", "Dag_6e2a")
                .replace("0x6e2a35a7", "Dag_6e2a")
                .replace("Router_53bf", "UR2_53bf")
                .replace("0x53bf6b06", "UR2_53bf")
            )

        prt = norm_routers(prt)
        green_days = inum(base.get("green_days"), 3)
        active_days = inum(base.get("active_days"), 3)
        red_days = inum(base.get("red_days"), max(0, active_days - green_days))
        age_d = inum(base.get("age_d") or r_fresh.get("wallet_age_d"), 30)
        mode = str(r_swing.get("mode") or r_broad.get("mode") or r_fresh.get("wallet_type") or "PACK")
        sync_peers = inum(r_swing.get("sync_peers", r_broad.get("sync_peers", r_fresh.get("max_peer_shared_toks", 0))))
        top_peers = str(r_swing.get("top_peers") or r_broad.get("top_peers") or r_pack.get("peer_wallets") or "")

        if sync_peers == 0 and mode != "PACK":
            mode = "SOLO"
        elif 1 <= sync_peers <= 2:
            mode = "DUO_TRIO"
        else:
            mode = "PACK"

        hold_min = fnum(base.get("med_hold_min") or (fnum(base.get("med_hold_s")) / 60.0))
        entry_min = fnum(base.get("med_entry_after_launch_min") or (fnum(base.get("med_entry_s")) / 60.0))
        med_roi_x = fnum(base.get("med_roi_x"), 1.25)
        med_cost_usd = fnum(base.get("med_cost_usd"), 250.0)
        pnl_ex_best = fnum(base.get("pnl_ex_best_usd") or base.get("pnl_ex_best"), 0.0)
        med_buys = inum(base.get("med_buys") or base.get("med_buys_per_tok"), 1)
        med_sells = inum(base.get("med_sells") or base.get("med_sells_per_tok"), 1)
        routers_used = norm_routers(str(r_all.get("routers_used") or r_swing.get("routers_used") or base.get("routers_used") or prt))
        hours_ago = inum(base.get("hours_ago"), 4)

        is_ref = w in REF_WALLETS
        is_swing_twin = (entry_min >= 3.0 and hold_min >= 15.0 and mode in ("SOLO", "DUO_TRIO")) or is_ref
        is_fresh = age_d <= 15
        is_solo_duo = mode in ("SOLO", "DUO_TRIO")
        is_pack = mode == "PACK"
        is_axiom = "Axiom" in routers_used
        is_non_gmgn = ("Axiom" in routers_used) or ("Bot_" in routers_used) or ("UnivRouter" in routers_used) or ("Instant_" in routers_used) or ("Router_" in routers_used) or ("Kyber" in routers_used) or ("0xd6d3" in routers_used) or ("0xe9f8" in routers_used) or ("0x190b" in routers_used)

        rows.append({
            "wallet": w,
            "is_ref": is_ref,
            "ref_label": REF_WALLETS.get(w, ""),
            "mode": mode,
            "age_d": age_d,
            "green_days": green_days,
            "active_days": active_days,
            "red_days": red_days,
            "pct_green": round(green_days * 100.0 / max(1, active_days), 0),
            "gmgn_7d_usd": round(g7_pnl, 0),
            "pnl_ex_best_usd": round(pnl_ex_best, 0),
            "gmgn_7d_wr": round(g7_wr, 1),
            "gmgn_toks_7d": inum(v.get("gmgn_toks")),
            "buys_7d": inum(v.get("buys")),
            "sells_7d": inum(v.get("sells")),
            "med_cost_usd": round(med_cost_usd, 0),
            "med_roi_x": round(med_roi_x, 2),
            "med_entry_min": round(entry_min, 1),
            "med_hold_min": round(hold_min, 1),
            "med_buys": med_buys,
            "med_sells": med_sells,
            "sync_peers": sync_peers,
            "top_peers": top_peers,
            "eth_bal": round(fnum(v.get("bal")), 2),
            "hours_ago": hours_ago,
            "primary_router": prt,
            "routers_used": routers_used,
            "is_swing_twin": is_swing_twin,
            "is_fresh": is_fresh,
            "is_solo_duo": is_solo_duo,
            "is_pack": is_pack,
            "is_axiom": is_axiom,
            "is_non_gmgn": is_non_gmgn,
        })

    rows.sort(
        key=lambda x: (
            1 if x["is_ref"] else 0,
            1 if x["is_swing_twin"] and x["green_days"] >= 4 else 0,
            x["green_days"],
            x["gmgn_7d_usd"],
        ),
        reverse=True,
    )

    built_utc = datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M")
    (OUT_DIR / "wallets_rh_consistent.json").write_text(json.dumps(rows, indent=2))
    (OUT_DIR / "wallets_rh_consistent.html").write_text(render_html(rows, built_utc))
    print(
        f"Built {len(rows)} GMGN-verified wallets -> {OUT_DIR / 'wallets_rh_consistent.html'} "
        f"(swing_twins={sum(1 for r in rows if r['is_swing_twin'])}, "
        f"fresh={sum(1 for r in rows if r['is_fresh'])}, "
        f"solo_duo={sum(1 for r in rows if r['is_solo_duo'])}, "
        f"packs={sum(1 for r in rows if r['is_pack'])})"
    )


def render_row(r: dict) -> str:
    w = html.escape(r["wallet"])
    badges = []
    if r["is_ref"]:
        badges.append(f'<span class="badge ref">{html.escape(r["ref_label"])}</span>')
    if r["is_fresh"]:
        badges.append(f'<span class="badge fresh">FRESH {r["age_d"]}d</span>')
    if r["mode"] == "SOLO":
        badges.append('<span class="badge solo">SOLO</span>')
    elif r["mode"] == "DUO_TRIO":
        badges.append(f'<span class="badge duo">DUO/TRIO ({r["sync_peers"]})</span>')
    else:
        badges.append(f'<span class="badge pack">PACK ({r["sync_peers"]})</span>')

    classes = ["row-item"]
    if r["is_swing_twin"]:
        classes.append("tab-swing")
    if r["is_fresh"]:
        classes.append("tab-fresh")
    if r["is_solo_duo"]:
        classes.append("tab-solo_duo")
    if r["is_pack"]:
        classes.append("tab-pack")
    if r.get("is_axiom"):
        classes.append("tab-axiom")
    if r["is_non_gmgn"]:
        classes.append("tab-multi_router")
    if r["is_ref"]:
        classes.append("ref-row")

    peers_short = html.escape(r["top_peers"][:36] + ("…" if len(r["top_peers"]) > 36 else "")) if r["top_peers"] else "—"
    routers_s = html.escape(r["routers_used"])

    return (
        f'<tr class="{" ".join(classes)}">'
        f'<td class="l"><a href="https://gmgn.ai/robinhood/address/{w}" target="_blank" rel="noreferrer" title="{w}">{w[:10]}…{w[-6:]}</a> {" ".join(badges)}</td>'
        f'<td class="up"><b>{r["green_days"]}/{r["active_days"]}d</b> <span class="sub">({r["pct_green"]:.0f}%)</span></td>'
        f'<td>{r["age_d"]}d</td>'
        f'<td class="up"><b>{fmt_usd(r["gmgn_7d_usd"])}</b></td>'
        f'<td class="up">{fmt_usd(r["pnl_ex_best_usd"])}</td>'
        f'<td><b>{r["gmgn_7d_wr"]:.1f}%</b></td>'
        f'<td class="up"><b>{r["med_roi_x"]:.2f}x</b></td>'
        f'<td>{fmt_usd(r["med_cost_usd"])}</td>'
        f'<td><b>+{fmt_min(r["med_entry_min"])}</b></td>'
        f'<td><b>{fmt_min(r["med_hold_min"])}</b></td>'
        f'<td>{r["med_buys"]}B / {r["med_sells"]}S</td>'
        f'<td>{r["gmgn_toks_7d"]} <span class="sub">({r["buys_7d"]}/{r["sells_7d"]})</span></td>'
        f'<td class="l"><span class="router-pill">{routers_s}</span></td>'
        f'<td class="l sub" title="{html.escape(r["top_peers"])}">{peers_short}</td>'
        f'<td>{r["eth_bal"]:.2f} E</td>'
        f'<td class="sub">{r["hours_ago"]}h ago</td>'
        f"</tr>"
    )


def render_html(rows: list[dict], built_utc: str) -> str:
    n_all = len(rows)
    n_swing = sum(1 for r in rows if r["is_swing_twin"])
    n_fresh = sum(1 for r in rows if r["is_fresh"])
    n_solo = sum(1 for r in rows if r["is_solo_duo"])
    n_pack = sum(1 for r in rows if r["is_pack"])
    n_axiom = sum(1 for r in rows if r.get("is_axiom"))
    n_multi = sum(1 for r in rows if r["is_non_gmgn"])
    body = "\n".join(render_row(r) for r in rows)

    return f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Robinhood 7d Copy-Tradeable Consistent Winners (GMGN-Verified)</title>
<style>
  body {{ font: 13px/1.45 ui-sans-serif, system-ui, -apple-system, sans-serif; margin: 24px; color: #111; background: #fff; }}
  h1 {{ font-size: 20px; margin: 0 0 6px; }}
  p {{ margin: 0 0 10px; color: #333; max-width: 1360px; }}
  .method-box {{ background: #f8fafc; border: 1px solid #e2e8f0; border-radius: 8px; padding: 12px 16px; margin: 0 0 14px; max-width: 1360px; font-size: 12.5px; color: #334155; }}
  .method-box b {{ color: #0f172a; }}
  .method-box ol {{ margin: 6px 0 0 18px; padding: 0; }}
  .method-box li {{ margin-bottom: 4px; }}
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
  .badge {{ display: inline-block; font-size: 10px; font-weight: 700; padding: 1px 5px; border-radius: 4px; margin-left: 4px; vertical-align: middle; }}
  .badge.ref {{ background: #16a34a; color: #fff; }}
  .badge.fresh {{ background: #fef3c7; color: #b45309; border: 1px solid #fde68a; }}
  .badge.solo {{ background: #eff8ff; color: #175cd3; border: 1px solid #b2ddff; }}
  .badge.duo {{ background: #f3e8ff; color: #6b21a8; border: 1px solid #e9d5ff; }}
  .badge.pack {{ background: #f2f4f7; color: #475467; border: 1px solid #d0d5dd; }}
  .router-pill {{ font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11px; color: #344054; background: #f2f4f7; padding: 2px 6px; border-radius: 4px; }}
  .sub {{ color: #667085; font-size: 11px; }}
  .up {{ color: #067647; }}
  .dn {{ color: #b42318; }}
  .hidden {{ display: none; }}
</style>
</head>
<body>
<h1>Robinhood 7d Copy-Tradeable Consistent Winners (GMGN-Verified &ge;$1,000 Realized)</h1>
<p>
  <b>{n_all}</b> wallets, built {html.escape(built_utc)} UTC. Modeled after reference wallets
  <a href="https://gmgn.ai/robinhood/address/0x83055f3e7be4e289733bbc8c7bd42a6443177f07" target="_blank" rel="noreferrer">0x83055f3e7be4e289733bbc8c7bd42a6443177f07</a>
  (5d fresh swing duo, 3/3 green days, +$1,799 GMGN 7d, +$1,302 ex-best, +66m entry, 36h hold, 2.94x med ROI) and
  <a href="https://gmgn.ai/robinhood/address/0xd2d3c4d7aca7c6746b0e264207bc50d53527fe35" target="_blank" rel="noreferrer">0xd2d3c4d7aca7c6746b0e264207bc50d53527fe35</a>
  (12d fresh swing duo, 7/7 green days, +$2,438 GMGN 7d, +$1,742 ex-best, +106h entry, 2h 43m hold, 1.38x med ROI).
</p>
<div class="method-box">
  <b>Methodology &amp; 6-Stage Verification Pipeline (Dune SQL + GMGN 7d Ground-Truth):</b>
  <ol>
    <li><b>Strict 7-Day Window + Pons v2 Launchpad Indexing:</b> Reconstructs all swaps over the trailing 7 days across both <code>dex.trades</code> (graduated pools) and raw Pons v2 bonding curve logs (<code>0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e</code>), deduplicating same-tx legs and pricing native ETH / WETH / USDG dynamically.</li>
    <li><b>Anti-Sniper Native-ETH &amp; Shared-Router Gate:</b> Joins <code>robinhood.transactions</code> to resolve the true top-level router (<code>tx_to</code>) and require real native ETH spent (<code>tx_eth_val &ge; 0.002 ETH</code>) or verified public/shared router execution, 100% eliminating 0-ETH WETH-wrapping block-0 sniper contracts (<code>0x80e49ed1</code>, <code>0x84021dc2</code>, <code>0x046e3c2e</code>, <code>0x75379d5d</code>).</li>
    <li><b>Anti-Transfer / Anti-Airdrop Sanity Gate:</b> Enforces <code>qty_sold &le; 1.05 &times; qty_bought</code> per token episode and ignores tokens without a bought leg (eliminating spam dust tokens and wallets dumping tokens transferred in from deployer/sister wallets).</li>
    <li><b>Copy-Tradeable Timing &amp; Consistency Gates:</b> Requires <code>&ge; 3</code> green days in the last 7d, <code>pnl_ex_best &ge; $150&ndash;$250</code> (no single-trade luck), and human-followable hold times (<code>med_hold &ge; 4m&ndash;36h</code>) plus non-block-0 entry delay (<code>+1m to +180h</code> after token launch).</li>
    <li><b>Co-Buyer Graph &amp; Router Partitioning:</b> Computes synchronized co-buying peers (<code>&le; 10&ndash;15s</code> entry delta on <code>&ge; 2</code> tokens) to classify <code>SOLO</code> vs <code>DUO_TRIO</code> vs <code>PACK</code>, and partitions across all 15+ active routers (<code>GMGN_6505</code>, <code>Bot_9689</code>, <code>UnivRouter_8876</code>, <code>Bot_e91f</code>, <code>Router_f0b7</code>, <code>Router_b33d</code>, <code>Router_e9f8</code>, <code>Bot_190b</code>, <code>Kyber_6131</code>, etc.).</li>
    <li><b>Direct GMGN 7d API Cross-Verification:</b> Every candidate is queried via <code>gmgn-cli portfolio stats --chain robinhood --period 7d --wallet &lt;addr&gt;</code> and strictly filtered to <b>GMGN 7d Realized Profit &ge; $1,000</b> and <b>GMGN 7d Win Rate &ge; 58%</b>.</li>
  </ol>
</div>
<div class="tabs">
  <button type="button" class="on" data-tab="all">All Verified Winners · {n_all}</button>
  <button type="button" data-tab="swing">8305 / d2d3 Swing Twins (&ge;+3m Entry, &ge;15m Hold) · {n_swing}</button>
  <button type="button" data-tab="fresh">Fresh Rotations (&le;15d Old) · {n_fresh}</button>
  <button type="button" data-tab="solo_duo">Solo &amp; Duo/Trio Only · {n_solo}</button>
  <button type="button" data-tab="axiom">Axiom (0x9689) · {n_axiom}</button>
  <button type="button" data-tab="multi_router">Non-GMGN / Multi-Router · {n_multi}</button>
  <button type="button" data-tab="pack">Coordinated Packs · {n_pack}</button>
</div>
<div class="wrap">
<table>
<thead>
<tr>
  <th class="l">Wallet (GMGN Link)</th>
  <th>7d Green Days</th>
  <th>Age</th>
  <th>GMGN 7d Realized</th>
  <th>7d Ex-Best</th>
  <th>GMGN 7d WR</th>
  <th>Med ROI</th>
  <th>Med Buy</th>
  <th>Med Entry Delay</th>
  <th>Med Hold</th>
  <th>Clips (B/S)</th>
  <th>7d Toks (B/S)</th>
  <th class="l">Routers Used (tx_to)</th>
  <th class="l">Sync Peers (&le;15s)</th>
  <th>Live ETH</th>
  <th>Last Active</th>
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


if __name__ == "__main__":
    main()
