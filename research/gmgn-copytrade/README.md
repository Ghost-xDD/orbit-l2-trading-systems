# GMGN copy-trade / winner-replication research

Started 2026-07-15 as a fork off `docs/EDGE-ANALYSIS.md` §11 (the smart-money wallet-tag
finding). Distinct from the radar bot's launch-detection pipeline — this is a separate
research track exploring whether GMGN's Robinhood-chain wallet leaderboards and per-wallet
trade history can seed either (a) a copy/consensus-buy strategy, or (b) an entry-fingerprint
mined from proven winners and run on our own launch feed (no copy-latency). See chat history
for the full discussion; this doc + the scripts here are the durable artifacts.

## Why a browser, not just `gmgn-cli`

The official `gmgn-cli` (npm, API-key auth) does **not** expose a wallet leaderboard/ranking
endpoint for any chain, and blocks `track smartmoney`/`track kol` entirely for `robinhood`.
The dashboard's actual ranking data comes from an **unofficial, undocumented endpoint**:

```
https://gmgn.ai/defi/quotation/v1/rank/robinhood/wallets/{1d|7d|30d}
    ?tag=smart_degen&tag=pump_smart&orderby=pnl_{period}&direction=desc
    &device_id=...&fp_did=...&client_id=...   (dashboard session/fingerprint params)
```

This is behind Cloudflare bot protection keyed to a real browser TLS/JS fingerprint — a
plain `curl`/`requests` call is blocked outright, and the challenge cookie (`cf_clearance`)
is `httpOnly` (not readable via `document.cookie`) and CDP `Network.getCookies` is
disabled in this environment, so there's no way to extract and replay a session outside a
live browser. **Every fresh fetch requires actually navigating a real browser through the
Cloudflare challenge once**; subsequent same-session navigations to other period/orderby
combinations don't re-trigger it.

Practical + ethical note: this is GMGN's internal API, not a documented public one. Treat
it as fragile (can change/break with no notice) and don has not asked to violate their
rate limits — keep this to occasional manual snapshots, not a polling service, unless/until
this graduates to something worth asking GMGN for real API access to.

## Two-part workflow

**Part 1 — fetch (manual, browser-driven, see `FETCH_RUNBOOK.md`).** Navigate to each of
the 3 period URLs, dump the JSON response body via CDP `Runtime.evaluate`
(`document.body.innerText`, chunked — responses are ~200KB and get written to
`~/.cursor/browser-logs/` when they exceed the inline-response size), reassemble into
`lb_1d.json` / `lb_7d.json` / `lb_30d.json`. **This step cannot be scripted** given the
constraints above — it needs a human or an agent driving an actual browser tab.

**Part 2 — analyze (fully scripted, `analyze_roster.py`).** Everything after the 3 raw
JSON files exist is 100% automatable:
- Merge the 3 ranked lists by wallet address.
- **Persistence filter**: keep wallets that place in the top-100 on *all three* periods
  (1d AND 7d AND 30d) — durable edge, not a hot streak. (67 of 100 on the 2026-07-15
  snapshot.)
- **Lumpiness**: from `daily_profit_7d`, what fraction of the week's positive PnL came
  from a single day. High lumpiness (>60-70%) = one lucky trade carrying the whole record;
  filter these out even if they pass the persistence check (caught two obvious flukes on
  the first run: one wallet at +694% for a single day, another at 100% win rate with
  100% lumpiness — both single-day artifacts).
- **Clone detection**: pulls each wallet's last-10-buys via `gmgn-cli portfolio activity`
  (official, API-key-only, no Cloudflare issue) and clusters wallets that share ≥3
  identical `(token_address, timestamp)` pairs — these are the same operator running
  multiple wallets, or a wallet mirroring another, not independent conviction. **Found on
  the first run: 71 "persistent" wallets collapsed to 67 independent signal-groups** (4
  clone-pairs). This matters because any future consensus-buy signal ("N wallets bought
  the same token") must count independent *groups*, not raw wallet addresses, or clones
  silently inflate apparent conviction.

## Status (2026-07-15)

First snapshot taken, analysis pipeline built and validated end-to-end. Top independent,
persistent, low-lumpiness candidate found: `0x7a2363a401b2340c7941dd2eeff0196a5078d2e6`
(handle `HunterOnlyETH`) — rank 5/1/1 on 1d/7d/30d, pnl 23%/26%/29%, 63% 7d win rate, 33.3h
avg hold (forgiving of poll latency), 30% lumpiness (not a one-day fluke). Two runner-up
independent candidates identified but not yet deep-profiled.

**Done**: `--cursor` pagination implemented (`pull_roster_history.py`) — the response's
`next` field chains correctly across pages, confirmed by checking timestamps decrease
monotonically page-to-page with no gap/overlap. Pulled up to 100 buys/wallet (5 pages ×
20) for the top 20 of the roster = 2,000 buys across 819 unique tokens, enriched with
`entry_mc_usd` (price × `total_supply`, both free from the activity/token payloads) and
`token_age_at_entry_s` (needs one extra `token info` call per unique token for
`creation_timestamp` — 819/819 resolved cleanly). Raw output: `roster_buys_raw.json`.

**Entry-fingerprint mining done** (`mine_fingerprint.py`) — and it overturned the
implicit assumption that the roster has *one* fingerprint. Splitting wallets by their
dominant token-age-at-entry bucket shows a clean ~55/45 split into two distinct
archetypes, not a spectrum:
- **"Early sniper"** (11/20 wallets, buys mostly <15min old tokens): the archetype
  directly comparable to our own bot. Within this cluster's early-bucket buys (n=654):
  51% land in 5k-20k MC (74% under 20k combined), median entry timing 68s post-launch
  (p25=23s, p75=184s), dominant launchpads pons (46%) and flap (20%), virtuals (9.5%).
- **"Late/momentum"** (9/20 wallets, buys mostly >6h old tokens): an entirely different
  game — riding already-established/recovering tokens, not launch sniping. Not
  comparable to our current <15min-hold execution loop; would need separate
  infrastructure (multi-hour/day holds) to even attempt.

Mixing both archetypes into one roster-level average (which the first pass did) mutes
both signals — e.g. roster-level age distribution looks like a smooth spread from <1min
to >7d, when really it's two separate camps with almost nothing in between 15min-6h.
**Takeaway carried into `docs/EDGE-ANALYSIS.md` §12**: the early-sniper cluster's MC
concentration is a concrete, testable delta against our own entry gate, which currently
has no MC filter and doesn't even record entry MC.

**Done**: reconstructed our own historical entry-MC distribution
(`fetch_our_supplies.py` + `compare_our_entries.py`, snapshot data checked in as
`our_positions_snapshot_2026-07-15.csv` / `our_token_supplies_2026-07-15.json`) and
compared it against the fingerprint above. Result was the opposite of what the fingerprint
comparison was set up to test — see `docs/EDGE-ANALYSIS.md` §13 for the full writeup.
Short version: our own `<5k`-MC entries are a clear net-negative bucket (−0.57 WETH /
144 trades, 20.8% win rate, p≈9e-12 vs the `>=20k` bucket's 55.4% win rate), driven by rug
concentration at that size, not by us being "too early" in the way the roster's early
snipers are early. The roster's own success in that exact MC band is presumably explained
by a rug-avoidance skill/tool we don't have — so the actionable takeaway isn't "match
their MC band," it's "raise our own MC floor to cut the rug exposure they're apparently
filtering and we aren't." That's now the top-priority open item in `EDGE-ANALYSIS.md`
(add an `ENTRY_MIN_MC_USD` gate, paper-pilot it, record entry MC live going forward instead
of reconstructing it after the fact).

**Not yet done**: mining the late/momentum cluster's own fingerprint (different question —
swing-entry timing off a pump/dip, not launch timing) if that direction is ever pursued.
Also not done: a second independent window to cross-validate the MC-gate finding above
before treating it as settled.

**No capital, no pipeline changes.** Everything here is research-only, same discipline as
`docs/EDGE-ANALYSIS.md`.
