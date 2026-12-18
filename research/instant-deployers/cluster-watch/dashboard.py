"""Render cluster-watch/out/index.html from a watch snapshot."""
from __future__ import annotations

import html
import json
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
BS = "https://robinhoodchain.blockscout.com/address/"
GMGN = "https://gmgn.ai/robinhood/address/"


def classify_flow(received_eth: float, outs: list[dict], hubs: set[str]) -> dict:
    """Did this drip recipient hold the ETH, relay it, or send it back to a hub?"""
    received = float(received_eth or 0)
    clean = []
    for o in outs or []:
        to = (o.get("to") or "").lower()
        eth = float(o.get("eth") or 0)
        if to and eth > 0:
            clean.append({"to": to, "eth": eth})
    if received <= 0 or not clean:
        return {"flow": "held", "forward_to": None, "forward_eth": 0.0}
    top = max(clean, key=lambda x: x["eth"])
    to_hub = top["to"] in hubs
    most_of_drip = top["eth"] >= 0.8 * received
    hub_recycle = to_hub and top["eth"] >= min(2.0, 0.5 * received)
    if most_of_drip or hub_recycle:
        flow = "return_hub" if to_hub else "relay"
        return {"flow": flow, "forward_to": top["to"], "forward_eth": round(top["eth"], 4)}
    return {"flow": "held", "forward_to": None, "forward_eth": 0.0}


def classify_actions(snapshot: dict, roster: dict) -> dict:
    """Split wallets into copytrade-add vs watch vs the rest."""
    instant_hist = {
        (s.get("address") or "").lower()
        for s in roster.get("siblings") or []
        if (s.get("instant_7d") or 0) > 0
    }
    pons_hist = {
        (s.get("address") or "").lower()
        for s in roster.get("siblings") or []
        if (s.get("pons_24d") or 0) > 0
    }
    seeds = {(s.get("address") or "").lower() for s in roster.get("seeds") or []}
    instant_hist |= seeds
    pons_hist |= seeds

    add, watch, rest = [], [], []
    seen = set()

    def take(row: dict, bucket: list, why: str) -> None:
        addr = (row.get("address") or "").lower()
        if not addr or addr in seen:
            return
        seen.add(addr)
        bucket.append(
            {
                **row,
                "why": why,
                "instant_hist": addr in instant_hist,
                "pons_hist": addr in pons_hist,
            }
        )

    for row in snapshot.get("all") or []:
        inst = row.get("instant") or 0
        pons = row.get("pons") or 0
        is_new = bool(row.get("is_new"))
        source = row.get("source") or ("drip" if (row.get("eth") or 0) else "roster_peek")
        addr = (row.get("address") or "").lower()
        flow = row.get("flow") or "held"
        hist = addr in instant_hist or addr in pons_hist
        dest = (row.get("forward_to") or "").lower()
        if inst > 0 or pons > 0:
            venues = []
            if pons:
                venues.append("Pons")
            if inst:
                venues.append("Instant")
            why = f"{' + '.join(venues)} firing — add to copytrade"
            if is_new:
                why = f"New hub-funded EOA already launching ({' + '.join(venues)}) — add now"
            take(row, add, why)
        elif source in ("drip", "relay_dest"):
            if flow == "relay":
                short = f"{dest[:10]}…" if dest else "another EOA"
                take(row, rest, f"Relay hop → {short} — not a deployer")
            elif flow == "return_hub":
                take(row, rest, "Returned capital to hub — not a new sender")
            elif hist and not is_new:
                take(row, rest, "Known sender, no launches this window")
            elif is_new and flow == "held":
                take(row, watch, "Fresh drip, still holding — next identity")
            elif (row.get("eth") or 0) >= 8 and not hist:
                take(row, watch, "Large hub drip, idle — bag may start launching soon")
            else:
                take(row, rest, "Hub-funded this window, not a fresh deployer")
        else:
            take(row, rest, "Roster peek, quiet this window")

    add.sort(key=lambda r: (-((r.get("pons") or 0) + (r.get("instant") or 0)), -(r.get("pons") or 0)))
    watch.sort(key=lambda r: (0 if r.get("is_new") else 1, -(r.get("eth") or 0)))
    return {"add": add, "watch": watch, "rest": rest}


def _esc(s) -> str:
    return html.escape("" if s is None else str(s))


def _latest(*ts: str | None) -> str | None:
    best = None
    best_dt = None
    for t in ts:
        if not t:
            continue
        try:
            dt = datetime.fromisoformat(str(t).replace("Z", "+00:00"))
        except Exception:
            continue
        if best_dt is None or dt > best_dt:
            best, best_dt = t, dt
    return best


def _ago(ts: str | None, now: datetime) -> str:
    if not ts:
        return "—"
    try:
        dt = datetime.fromisoformat(ts.replace("Z", "+00:00"))
    except Exception:
        return ts[:19]
    secs = int((now - dt).total_seconds())
    if secs < 0:
        secs = 0
    if secs < 90:
        return f"{secs}s ago"
    if secs < 3600:
        return f"{secs // 60}m ago"
    if secs < 86400:
        return f"{secs // 3600}h ago"
    return f"{secs // 86400}d ago"


def _card(row: dict, tone: str, now: datetime) -> str:
    addr = (row.get("address") or "").lower()
    inst = row.get("instant") or 0
    pons = row.get("pons") or 0
    eth = row.get("eth") or 0
    hub = row.get("hub_label") or "—"
    why = row.get("why") or ""
    role = row.get("role") or ""
    last = _latest(
        row.get("last_instant"),
        row.get("last_pons"),
        row.get("last_tx"),
        row.get("last"),
    )
    pills = []
    if pons:
        pills.append(f'<span class="pill pons">Pons {pons}</span>')
    if inst:
        pills.append(f'<span class="pill ok">Instant {inst}</span>')
    if row.get("is_new"):
        pills.append('<span class="pill new">new EOA</span>')
    if row.get("pons_hist") and not pons:
        pills.append('<span class="pill muted">Pons history</span>')
    if row.get("instant_hist") and not inst:
        pills.append('<span class="pill muted">Instant history</span>')
    if (row.get("source") or "") == "roster_peek":
        pills.append('<span class="pill muted">roster peek</span>')
    if role and role not in ("new",):
        pills.append(f'<span class="pill muted">{_esc(role)}</span>')
    return f"""
    <article class="card {tone}">
      <div class="addr-row">
        <code class="addr" title="{_esc(addr)}">{_esc(addr)}</code>
        <button type="button" class="copy" data-copy="{_esc(addr)}">copy</button>
      </div>
      <p class="why">{_esc(why)}</p>
      <div class="meta">
        <span>{eth:.2f} ETH via {_esc(hub)}</span>
        <span>last {_esc(_ago(last, now))}</span>
      </div>
      <div class="pills">{"".join(pills)}</div>
      <div class="links">
        <a href="{BS}{addr}" target="_blank" rel="noreferrer">Blockscout</a>
        <a href="{GMGN}{addr}" target="_blank" rel="noreferrer">GMGN</a>
      </div>
    </article>"""


def _section(title: str, hint: str, rows: list, tone: str, now: datetime, empty: str) -> str:
    body = (
        "".join(_card(r, tone, now) for r in rows)
        if rows
        else f'<p class="empty">{_esc(empty)}</p>'
    )
    addrs = "\n".join((r.get("address") or "").lower() for r in rows)
    extra = ""
    if rows:
        extra = f'<button type="button" class="copy" data-copy="{_esc(addrs)}">copy all</button>'
    return f"""
    <section>
      <header class="sec-head">
        <div class="sec-title">
          <h2>{_esc(title)} <span class="count">{len(rows)}</span></h2>
          {extra}
        </div>
        <p>{_esc(hint)}</p>
      </header>
      <div class="grid">{body}</div>
    </section>"""


def _table(rows: list, now: datetime) -> str:
    if not rows:
        return '<p class="empty">No hub drips in this window.</p>'
    trs = []
    for r in rows:
        addr = (r.get("address") or "").lower()
        action = "add" if ((r.get("pons") or 0) + (r.get("instant") or 0)) else ("watch" if (r.get("source") or "drip") == "drip" or (r.get("eth") or 0) else "—")
        trs.append(
            "<tr>"
            f'<td><code>{_esc(addr)}</code> <button type="button" class="copy" data-copy="{_esc(addr)}">copy</button></td>'
            f"<td>{_esc(r.get('hub_label'))}</td>"
            f"<td class='num'>{(r.get('eth') or 0):.2f}</td>"
            f"<td class='num'>{r.get('pons') or 0}</td>"
            f"<td class='num'>{r.get('instant') or 0}</td>"
            f"<td>{_esc(_ago(r.get('last'), now))}</td>"
            f"<td>{_esc(action)}</td>"
            "</tr>"
        )
    return (
        "<table><thead><tr>"
        "<th>address</th><th>via</th><th>ETH</th><th>pons</th><th>inst</th><th>funded</th><th>action</th>"
        "</tr></thead><tbody>"
        + "".join(trs)
        + "</tbody></table>"
    )


def render(snapshot: dict, roster: dict) -> str:
    now = datetime.now(timezone.utc)
    buckets = classify_actions(snapshot, roster)
    gen = snapshot.get("generated_at") or now.isoformat()
    hours = snapshot.get("hours") or 24
    n_add, n_watch = len(buckets["add"]), len(buckets["watch"])
    return f"""<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8"/>
  <meta name="viewport" content="width=device-width, initial-scale=1"/>
  <title>Cluster watch</title>
  <style>
    :root {{
      --bg:#0f1114; --panel:#181b20; --border:#2a2f38; --text:#e6e8eb;
      --muted:#8b929a; --accent:#3d8bfd; --ok:#3ecf8e; --warn:#f0b429;
      --danger:#f07178; --mono:ui-monospace,"SF Mono",Menlo,monospace;
    }}
    * {{ box-sizing:border-box; }}
    body {{ margin:0; font:14px/1.45 system-ui,sans-serif; background:var(--bg); color:var(--text); }}
    a {{ color:var(--accent); text-decoration:none; }}
    a:hover {{ text-decoration:underline; }}
    h1 {{ font-size:1rem; margin:0; font-weight:600; }}
    h2 {{ font-size:0.95rem; margin:0; font-weight:600; }}
    .bar {{
      display:flex; flex-wrap:wrap; align-items:center; gap:0.75rem 1.25rem;
      padding:0.7rem 1rem; background:var(--panel); border-bottom:1px solid var(--border);
      position:sticky; top:0; z-index:2;
    }}
    .muted {{ color:var(--muted); font-size:0.85rem; }}
    .stats {{ display:flex; gap:1.25rem; margin-left:auto; }}
    .stat strong {{ display:block; font-size:1.15rem; }}
    .stat.add strong {{ color:var(--ok); }}
    .stat.watch strong {{ color:var(--warn); }}
    main {{ padding:1rem; max-width:1200px; margin:0 auto; display:flex; flex-direction:column; gap:1.5rem; }}
    .cols {{ display:grid; grid-template-columns:1fr 1fr; gap:1.25rem; }}
    @media (max-width:900px) {{ .cols {{ grid-template-columns:1fr; }} }}
    .sec-head {{ margin-bottom:0.7rem; }}
    .sec-title {{ display:flex; align-items:center; justify-content:space-between; gap:0.75rem; }}
    .sec-head p {{ margin:0.25rem 0 0; color:var(--muted); font-size:0.85rem; }}
    .count {{ color:var(--muted); font-weight:500; }}
    .grid {{ display:flex; flex-direction:column; gap:0.7rem; }}
    .card {{
      background:var(--panel); border:1px solid var(--border); border-radius:6px; padding:0.75rem 0.85rem;
    }}
    .card.add {{ border-left:3px solid var(--ok); }}
    .card.watch {{ border-left:3px solid var(--warn); }}
    .addr-row {{ display:flex; gap:0.5rem; align-items:center; }}
    code.addr, td code {{
      font-family:var(--mono); font-size:0.78rem; word-break:break-all; color:var(--text);
    }}
    button.copy {{
      cursor:pointer; border:1px solid var(--border); background:#22262d; color:var(--text);
      padding:0.15rem 0.4rem; border-radius:3px; font-size:0.75rem; flex-shrink:0;
    }}
    button.copy:hover {{ border-color:var(--muted); }}
    .why {{ margin:0.45rem 0 0.35rem; }}
    .meta {{ display:flex; justify-content:space-between; gap:0.75rem; color:var(--muted); font-size:0.8rem; }}
    .pills {{ display:flex; flex-wrap:wrap; gap:0.3rem; margin-top:0.45rem; }}
    .pill {{
      font-size:0.72rem; padding:0.1rem 0.4rem; border-radius:99px; border:1px solid var(--border); color:var(--muted);
    }}
    .pill.ok {{ color:var(--ok); border-color:#245c43; }}
    .pill.pons {{ color:#7dd3fc; border-color:#1d4a63; }}
    .pill.warn {{ color:var(--warn); border-color:#5c4a1a; }}
    .pill.new {{ color:var(--accent); border-color:#1d3f73; }}
    .links {{ margin-top:0.45rem; display:flex; gap:0.85rem; font-size:0.8rem; }}
    .empty {{ color:var(--muted); margin:0; }}
    table {{ width:100%; border-collapse:collapse; font-size:0.82rem; }}
    th, td {{ text-align:left; padding:0.4rem 0.45rem; border-bottom:1px solid var(--border); vertical-align:top; }}
    th {{ color:var(--muted); font-weight:500; }}
    td.num {{ font-family:var(--mono); text-align:right; }}
  </style>
</head>
<body>
  <div class="bar">
    <div>
      <h1>Cluster watch</h1>
      <div class="muted">Robinhood Pons / Instant desk · last {hours:g}h · {_esc(str(gen)[:19])}Z</div>
    </div>
    <div class="stats">
      <div class="stat add"><strong>{n_add}</strong><span class="muted">add to copytrade</span></div>
      <div class="stat watch"><strong>{n_watch}</strong><span class="muted">watch</span></div>
    </div>
  </div>
  <main>
    <div class="cols">
      {_section("Add to copytrade now", "Pons or Instant firing in this window. Copy the address; venue is on the card. Execution is not wired from here.", buckets["add"], "add", now, "Nobody on this ring is launching Pons or Instant right now.")}
      {_section("Watch", "Hub-funded this window with no launches yet. Next identity, or a bag that has not started firing.", buckets["watch"], "watch", now, "No idle hub-funded bags in this window.")}
    </div>
    <section>
      <header class="sec-head">
        <h2>All hub drips</h2>
        <p>Every ≥ min-ETH outbound from treasury / relays / working capital in the window.</p>
      </header>
      {_table([r for r in (snapshot.get("all") or []) if (r.get("source") or "drip") == "drip" or (r.get("eth") or 0) > 0], now)}
    </section>
  </main>
  <script>
    document.querySelectorAll("button.copy").forEach((btn) => {{
      btn.addEventListener("click", async () => {{
        const v = btn.getAttribute("data-copy") || "";
        try {{
          await navigator.clipboard.writeText(v);
          btn.textContent = "copied";
          setTimeout(() => {{ btn.textContent = "copy"; }}, 1200);
        }} catch (e) {{
          btn.textContent = "fail";
        }}
      }});
    }});
  </script>
</body>
</html>
"""


def write_dashboard(snapshot: dict, roster: dict, dest: Path | None = None) -> Path:
    dest = dest or (OUT / "index.html")
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(render(snapshot, roster), encoding="utf-8")
    return dest


if __name__ == "__main__":
    snap = json.loads((OUT / "watch_next.json").read_text())
    roster = json.loads((HERE / "roster.json").read_text())
    p = write_dashboard(snap, roster)
    print(f"wrote {p}")
