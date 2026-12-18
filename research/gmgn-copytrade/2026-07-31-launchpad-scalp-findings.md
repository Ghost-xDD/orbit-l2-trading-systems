# Launchpad Scalp — Research Findings (REVISED)
Date: 2026-07-31  
Status: **complete** — corrected after deep-dive into entry timing

---

## 0. Key Correction from Original Research

The original version of this document incorrectly framed f553 and 34d381 as **creation snipers**. They are NOT. Deep analysis of their entry timing reveals:

- **f553**: 11 of 15 sampled token entries were 1.5h to 387h AFTER creation
- **34d381**: 7 of 19 sampled entries were 11h to 349h after creation
- Both are members of **coordinated pump groups** (Telegram call groups)

The only consistently profitable **independent, on-chain** strategy observed is **NEO's creation snipe** on trench/virtuals_v2 launchpads.

---

## 1. Three Strategies Observed

### Strategy A: Creation Snipe (NEO, 0x1fb0/yoda affiliate) — REPLICABLE

| Field | Value |
|-------|-------|
| Signal | ON-CHAIN: sequencer feed CREATE event |
| Filter | `launchpad_platform` == trench OR virtuals_v2 |
| Entry | +1–17s from creation (bonding curve floor) |
| Exit | Sell tranches over 30–120s |
| PnL | 14/16 wins, +$1,233 on Kaching alone, +162–422% ROI per tranche |
| Position | $100–550 |

**Why it works:** Bonding curves guarantee price increase as first buyers enter. Being first means buying at the mathematical minimum. The exit window is 30–120s before the curve plateaus.

**NEO's Kaching trade (trench, 2026-07-31 13:55 UTC):**
- Bought $549 at +6s from creation
- Sold in 14 tranches over 2.5 minutes
- Net profit: +$1,233 (162–422% per tranche)
- Also traded V (virtuals_v2): +$124 at 27% ROI

### Strategy B: Pump Group (f553, 34d381) — NOT REPLICABLE

| Field | Value |
|-------|-------|
| Signal | OFF-CHAIN: Telegram/Discord call |
| Filter | Group leader picks dormant pons tokens |
| Entry | 5–10 wallets buy at exact same second |
| Exit | Sell when followers pile in (or small loss if nobody follows) |
| PnL | ~42% win rate, small losses ($1–5) on fails, 2–5x on successes |
| Position | $30–100 per wallet |

**Evidence of coordination (same-second entries on dormant tokens):**

| Token | Age at entry | Coordinated wallets | Outcome |
|-------|-------------|--------------------|---------| 
| COVID | 187.9h | 5 wallets at +0s, f553 at +44s | +$36 (pump worked) |
| WEN | 386.8h | 5 wallets at same second (inc. f553) | -$0.32 (pump failed) |
| BELIEVE | 339.7h | 3 wallets at same second | +$40 each (pump worked) |
| GIGA | 348.9h | 6 wallets at same second | -$40 each (pump failed) |

**f553's pump group:** 0xbf3f5, 0x9747f, f553, 0xa2fe6, 0xebc45  
**34d381's pump group:** 0xd171, 0xb369, 0xe9e0, 0xea3a, 0x4702, 0x6469  
**Initiators (appear across both groups):** 0x82cc2, 0x10679

**COVID PnL by entry timing (proves only first-movers profit):**
| Window | Trades | Avg PnL | Win Rate |
|--------|--------|---------|----------|
| 0–30s | 6 | +$43 | 50% |
| 30–60s | 22 | +$4 | 36% |
| 60–120s | 14 | -$12 | 50% |
| 120–300s | 27 | -$8 | 22% |
| 300s+ | 8 | -$10 | 12% |

### Strategy C: Deployer Watch (NEO on Factory A) — Already planned

Separate strategy. It became the Act II deployer desks (`sniper/`, `desk/`), not a scorer change inside `core/`.

---

## 2. On-Chain Factory Addresses (RPC-confirmed)

Live from Alchemy `eth_getLogs` on 2026-07-31:

| Factory Address | Platform | Creation Rate |
|----------------|----------|---------------|
| `0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb` | **pons** | ~11/min |
| `0xd4ccbfa37e2f35611b3042e4096ad7a3459bd007` | **virtuals_v2** | ~4/min |
| `0x77dc6f6361b7b99456fc3761ce5b7dda80d83f9d` | **trench** | ~1/min |
| `0x26605f322f7ff986f381bb9a6e3f5dab0beaeb09` | flap | ~4/min |
| `0x8f22b4520c5f749f15b57db1f8c98648d6d28ba3` | bankr | ~1/min |

**Detection method:** Watch for `Transfer(from=0x0, to=factory)` events on the sequencer feed. The emitting contract address = the new token.

Total chain creation rate: ~25 tokens/min = 1,500/hour.

---

## 3. NEO's Win/Loss on Launchpad vs Holds

From 20 most recent sells:

| Category | Trades | Total PnL | Win Rate |
|----------|--------|-----------|----------|
| **Launchpad scalps** (trench, virtuals, varo) | 16 | +$1,233 | 87.5% (14/16) |
| Non-launchpad holds | 4 | -$523 | 0% (0/4) |

NEO's launchpad scalps are massively profitable. His non-launchpad holds (URURUFU) were all losses in this window.

---

## 4. Launchpad Rankings (updated)

| Platform | For Creation Snipe? | Evidence | Current Rate |
|----------|--------------------|---------|----|
| **trench** | YES — primary target | NEO: 14/16 wins, +$1,233 | ~1/min |
| **virtuals_v2** | YES — secondary target | NEO: V trade +$124 (27% ROI) | ~4/min |
| pons | NO — pump group territory | f553/34d381 use for coordinated pumps, not creation snipes | ~11/min |
| bankr | UNKNOWN — no top scalper data | Graduated tokens exist (QUOTIENT $710k MC) | ~1/min |
| flap | UNKNOWN | No observed top scalper activity | ~4/min |

**Virtuals_v2 spam problem:** Current snapshot shows 5x "JEFF" tokens from same deployer, 2 with `entrapment_ratio = 1.0`. Need deployer-frequency filter.

---

## 5. Implementation Recommendation

### Build: Creation Snipe on trench + virtuals_v2

**Detection (sequencer feed):**
1. Subscribe to `wss://feed.mainnet.chain.robinhood.com`
2. Watch for `Transfer(from=0x0)` events
3. Check `to` address against factory whitelist:
   - `0x77dc6f6361b7b99456fc3761ce5b7dda80d83f9d` → trench ✓
   - `0xd4ccbfa37e2f35611b3042e4096ad7a3459bd007` → virtuals_v2 ✓
4. Token address = the contract emitting the Transfer

**Entry filter:**
1. `launchpad_platform` == trench or virtuals_v2 (factory address match)
2. First buyer (progress ≈ 0 at our entry)
3. Creator hasn't made >3 tokens in last 1 hour (anti-spam, virtuals_v2 only)
4. Optional enrichment (async, ~100ms): `entrapment_ratio` < 0.3

**Exit policy:**
- +50% take-profit (conservative vs NEO's 162–422%)
- -20% stop-loss
- 90s hard timeout (exit at market)

**Position:** $100–200

**Expected frequency:** 
- trench: ~60 creates/hour, ~20–30 after filters
- virtuals_v2: ~240 creates/hour, ~10–20 after spam filter
- Total viable: 30–50 snipe opportunities/hour during active windows

**Edge vs NEO:**
- NEO enters at +6s (manual via gmgn UI)
- We can enter at +0.2s (automated feed detection + execution)
- 6 seconds of pure speed advantage on every bonding curve

**Infrastructure fit:**
- Same sequencer feed already used for deployer watch
- Same execution pipeline (fast-path buy)
- New exit policy type: TimedTakeProfit (not in ExitPolicy framework yet)

### Do NOT build: Pump detection (Strategy B piggyback)

Following coordinated pump groups requires entering within +30s of the burst. By the time you detect 3+ same-second buys on a dormant token AND execute, you're at +30–60s — the breakeven/loss zone per COVID data. The window is too tight and success depends on unpredictable external momentum.

---

## Appendix: Research Method

1. Pulled 200 buys each for f553 and 34d381 via `gmgn-cli portfolio activity`
2. Cross-referenced with token creation timestamps via `gmgn-cli token info`
3. Pulled trader lists for dormant-entry tokens via `gmgn-cli token traders`
4. Identified same-second entry clusters → confirmed pump group pattern
5. Verified factory addresses via Alchemy `eth_getLogs` (Transfer from 0x0)
6. Confirmed creation rate: 25 tokens/min across all platforms
7. Analyzed NEO's sell-side PnL: 87.5% win rate on launchpad scalps

---

## Appendix: Wallet Summary (corrected)

| Wallet | Strategy | Replicable? | Notes |
|--------|----------|-------------|-------|
| NEO (0xe286) | Creation snipe + deployer hold | **YES** | 14/16 wins on trench, +6s entry |
| 0x1fb0 (yoda) | Creation snipe (hybrid) | **YES** | Yoda affiliate, trench + circus |
| f553 | Pump group member | **NO** | Coordinated with 0xbf3f5, 0x9747f, 0xa2fe6, 0xebc45 |
| 34d381 | Pump group member | **NO** | Different group: 0xd171, 0xb369, 0xe9e0, etc. |
