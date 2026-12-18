# Robinhood-chain trader screen — candidate leaders for our copy path

Date: 2026-07-29
Scripts: `discover_robinhood_traders.py` (stage 1), `profile_candidates.py` (stage 2)
Data: `robinhood_candidates.json` (122 wallets), `robinhood_profiles_deep.json` (24 profiled)
Sample window for stage 2: **2026-07-21 → 2026-07-29 UTC**, 200 activity events/wallet.

## What changed vs the 2026-07-15 snapshot

That snapshot needed a live browser to defeat Cloudflare on GMGN's unofficial
wallet-ranking endpoint. This screen uses **only the official API-key CLI**, so it
is re-runnable unattended:

1. `market trending --chain robinhood` (24h + 6h, `--min-smart-degen-count 3`)
   → 40 tokens with the largest `history_highest_market_cap`.
2. `token traders --order-by profit --tag smart_degen` per token → 120 wallets.
3. Union with the 58-wallet July seed roster → **122 candidates**, each screened
   with `portfolio stats` for 7d and 30d.

## Two methodology traps found (both would have inverted the answer)

**1. `pnl_stat.avg_holding_period` is unusable for latency screening.** It averages
over tokens including bags never sold. It reports **122h** for NEO, whose
reconstructed median hold is **8s**. Every wallet in the screen shows 35–180h on
this field, so it cannot separate scalpers from swing traders. Stage 2 therefore
reconstructs round-trip sessions from the raw activity log (open on first buy
while flat, close on `is_open_or_close == 1`).

**2. Sample depth changes verdicts.** At 4 pages (~80 events) HunterOnlyETH and
Reljoo both scored "FOLLOW-viable"; at 10 pages (~200 events) both dropped to
"backstop-only". `--pages` defaults to 10 for this reason. Upstream caps page
size at 20 regardless of `--limit`, so depth comes only from page count.

## Screening criterion

Our copy enters ~0.7–1.1s after the leader (`ws_to_position_ms`), so
latency tolerance is the gate, not raw PnL:

| Verdict | Rule | Meaning for us |
|---|---|---|
| `FOLLOW-viable` | median hold ≥600s and ≤25% of sessions ≤60s | Leader exits are reachable |
| `backstop-only` | in between | Copy entries, manage exits with our own ladder |
| `uncopyable-scalper` | median ≤60s or ≥50% of sessions ≤60s | We buy their exit |

Of 24 profiled wallets: **1 FOLLOW-viable, 10 backstop-only, 13 uncopyable.**

## Best candidates

`longPnL` / `shortPnL` are closed WETH-quote sessions in the sampled window
only — not the 30d figures, and they exclude bags still open.

| Wallet | 30d profit | wr30 | sess | med hold | ≤60s | longPnL | medBuy | Verdict |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| `0xd9c7cedd950a4ce3ee1e40b951a37ea0514afcd3` | $8.4k | 50% | 57 | **669s** | **14%** | **+1.428** | 0.196 | **FOLLOW-viable** |
| `0x59905d5d085e0caf031ba883b821ba354e51f95e` | $49.1k | 52% | 55 | 214s | 18% | **+1.506** | 0.196 | backstop-only |
| `0xeaedc9f3606f5dce5d7eb79b710eefd7df3ac732` | $8.5k | **71%** | 75 | 429s | 20% | +0.387 | 0.098 | backstop-only |
| `0xcf7607ff3164df3e1e285d2d798724a929bede0d` | $109.8k | 48% | 32 | 319s | 16% | +0.434 | 0.082 | backstop-only |
| `0xd04dd0194eb5b7246d83be5fc5d7464d5fabacb2` | $10.5k | 54% | 35 | 72s | 49% | +0.657 | 0.082 | marginal |

**Clone found:** `0xcf7607ff` and `0x417c19056b8ef9f6af6dd36928332b6337b4843f`
share **11 of 12** identical `(token, timestamp)` buys — one operator, two
wallets. Count as one signal; `0xcf7607ff` is the better half ($110k vs $81k 30d).
Adding both would double-weight one opinion, exactly the failure mode the July
clone-detection pass was built to catch.

**`0xfe8d6dd17db7a9a17c08012370b6ed2c6e6e0549` (beimu4911)** is the interesting
outlier: median hold 17s and 70% of sessions ≤60s (uncopyable as a mirror), yet
**+6.918 WETH** from its long holds — the largest long-hold PnL in the screen.
Its edge is in a rare long tail our own ladder could hold through where it does
not. Caveat: 7d realized profit is **$0**, so it has gone quiet; do not act on
this without a fresh window.

## Our current roster, same methodology

| Leader | Configured mode | sess | med hold | ≤60s | longPnL | Read |
|---|---|---:|---:|---:|---:|---|
| HunterOnlyETH `0x7a2363a4…` | `mirror` | 49 | 416s | 35% | −0.229 | Best wr30 (62%) but 11 open bags; closed long holds lost in-window |
| Reljoo `0x3391a39a…` | `follow_leader` | 29 | **237s** | **38%** | **−1.416** | Does not meet the ≥600s / ≤25% bar this window |
| Yoda `0x371903ab…` | `backstop_only` | 35 | 286s | 31% | −0.052 | Consistent with current config |
| NEO `0xe2860139…` | `backstop_only` | 13 | **8s** | **92%** | −0.124 | Confirmed uncopyable |

**Reljoo is the flagged discrepancy.** The exit-mode handoff measured median hold
630s and +7.64 ETH on >300s holds, and kept `follow_leader` on that basis. This
window shows median 237s, 38% of sessions ≤60s, short PnL +1.456 vs long PnL
−1.416. The two runs differ in window and in quote handling (this screen counts
WETH-quote sessions only; the handoff separated native-quote sessions), so this
is **not** proof the handoff was wrong — but `follow_leader` rests on a number
that does not reproduce, and it should be re-derived before the config is trusted.

## Where the edge actually is

The headline: **the top candidates are not better traders than ours — they are
more copyable ones.** HunterOnlyETH still has the best win rate in the screen
(62%). What `0xd9c7cedd`, `0x59905d5d`, and `0xeaedc9f3` have is edge that
survives our latency: 14–20% of their sessions are ≤60s versus 31–38% for
HunterOnlyETH/Reljoo and 92% for NEO, and their long-hold PnL is positive where
ours is negative in the same window.

Their sizing also clears our dust floor: median opening clips of 0.098–0.196
WETH with **0% of opens below 0.01 WETH**, so `min_buy_weth` filtering is not
needed to make them tradeable — unlike NEO/Yoda, which required a 0.01 floor to
strip micro-buy spray.

Launchpad mix is `pons`-dominant (plus `noxa`, `letscash`, `longxyz`, `varo`,
`bowfun`) — the same venues our existing leaders already trade, so no new
launchpad adapter class is implied by adding them. Not separately verified
against the gated-hook classes already in `core/`.

## Caveats

- One 8-day window, 200 events/wallet. `0xd9c7cedd`'s 30d profit is only $8.4k on
  423 buys, so its FOLLOW verdict rests on hold-shape, not on a large PnL record.
- Session PnL excludes open bags (`n_open_bags` per wallet) and non-WETH quotes,
  which biases against wallets still holding winners — HunterOnlyETH has 11 open.
- Stage 1 discovery is survivorship-biased toward wallets that traded recent
  high-`history_highest_market_cap` tokens.
- No capital committed, no pipeline changes; research only.

## Suggested next step

Paper-pilot `0xd9c7cedd` (`follow_leader`) and `0x59905d5d` + `0xeaedc9f3`
(`backstop_only`), sized at the current canary, and re-derive Reljoo's hold
distribution before leaving it on `follow_leader`.

## Rate limits

GMGN escalates to a temporary IP ban that *extends* on further requests
(hit once at 6 concurrent workers with blind retries: 5-minute ban). Both scripts
share a global 0.8s gate and sleep out 429s in full rather than retrying.
