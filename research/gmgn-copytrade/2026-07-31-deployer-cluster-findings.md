# Deployer Cluster Findings — 2026-07-31

> **STATUS: SUPERSEDED.** Historical research from 31 July 2026, the handoff from Act I into the Act II desks.  
> Key corrections vs. this document:
> - **Watchlist:** `0x023d` (farm-food) and `0x8b5f` (frog-cat) are TRADERS, not deployer EOAs. Confirmed  
>   deployer `from` addresses: `0xe19537`, `0x7f77f1`, `0xccef2d`, `0x91e758`.
> - **Detection:** All cluster tokens are factory-deployed via Factory A  
>   (`0x00004c4ccc709ef590f7c81102c0689f0263d4e9`). `to == None` bare CREATE detection does not fire.
> - **Exit:** Phase 3 `DeployerHold` policy (3x free-ride, no SL in Stage 0, 50% trailing at 5x+)  
>   replaces any SL / cluster sizing logic described below.
> - **Cluster Phase 1 sizing** (skip scout → enter at `confirm_weth` on deployer match) is intentionally  
>   skipped per Decision Record 7 in the plan. Do not implement.
>
> **Do not implement from this document. Read the plan.**

## Question
Can we detect and buy the same *type* of tokens that leaders (NEO, Yoda) buy, before they do?

## Answer
Yes — via **deployer wallet monitoring + theme filtering**. The alpha is not speed, it's SELECTION. By filtering cluster signals to known-deployer + on-theme tokens, per-trade returns jump from +137% (current cluster) to **+249%** on capital, with 67% win rate across 12 trades in a 36h window.

The key insight: Yoda enters at creation on everything (53% win, +9% ROC). NEO waits 5-10min and cherry-picks (65% win, +65% ROC). Our cluster captures the overlap (65% win, +137% ROC). Adding the deployer filter removes the noise that dilutes returns → **+249% ROC**.

## Top Deployers (watchlist)

| # | Wallet | Label | Hit Rate | Deploy Pattern | Leader Behavior |
|---|--------|-------|----------|----------------|-----------------|
| 1 | `0x91e758bea19c65a7fbfd10d78810d38456945908` | uni-meme-king | **11.3%** (7/62) | ~1.7/hour, 20-50min intervals | Yoda enters at **0min** on 4 tokens |
| 2 | `0x023d068f3d2fe0b2bfca389c96a7f2768ac0d931` | farm-food | 3.5% (3/85) | Burst deploys (3 in 5min) | NEO+Yoda enter at **0min** |
| 3 | `0x8295935703d543a6db78b9eede2f67f7d43b8622` | connector (CAESAR) | — | Network hub | Both leaders buy CAESAR |
| 4 | `0x8b5f0e8079394290daf4db6e2e242d2888bb739d` | frog-cat | 2.2% (2/90) | Pairs (2 at a time) | Yoda enters at 0min |
| 5 | `0x81f7ca6af86d1ca6335e44a2c28bc88807491415` | Virtuals factory | — | 1.3/hour, ~31/day | 458 buys, 0 sells, TERESA |

## Deployer Network

```
0x91e7 (uni-meme-king, 11% hit)
  │
  ├── UNISOCKS, 🦄  ──traded by──▶ 0x8295 (deploys CAESAR)
  │                                    │
  │                                    │ also trades
  │                                    ▼
  │                               0x023d (farm-food, CORN/Hay)
  │
  └── ABE ──traded by──▶ 0x64cd (deploys TERESA)

0x8b5f (frog-cat)
  │
  ├── FRONG ──traded by──▶ 0xb9f9 (deploys KOSPI)
  └── ABE, Liluni ──traded by──▶ 0x3948 (deploys HAY)
```

`0x8295` is the connector wallet — trades tokens from both the #1 and #2 deployers, and both leaders buy their token (CAESAR). Monitoring this wallet's buys acts as an "insider convergence" signal.

## Backtest: Strategy Comparison (36h window, 0.1 ETH per trade)

| Strategy | Trades | Win% | ROC | Per-trade |
|----------|--------|------|-----|-----------|
| Copy ALL Yoda (baseline) | 79 | 53% | +9% | +0.009 ETH |
| Copy ALL Neo | 49 | 65% | +65% | +0.065 ETH |
| **Cluster (both buy)** | 23 | 65% | +137% | +0.137 ETH |
| Deployer-filtered cluster | 18 | 67% | +183% | +0.183 ETH |
| **Deployer + theme (BEST)** | **12** | **67%** | **+249%** | **+0.249 ETH** |

The deployer+theme filter removes 11 low-quality cluster trades, nearly doubling per-trade return while maintaining win rate.

## Critical Finding: Speed vs Selection

| Who | Style | Win% | ROC | Lesson |
|-----|-------|------|-----|--------|
| Yoda | Ape at creation (+9-11s) | 53% | +9% | Speed alone is losing |
| NEO | Wait 5-10min, cherry-pick | 65% | +65% | Patience + selection wins |
| Cluster | Both must agree | 65% | +137% | Convergence = quality filter |
| **Deployer+theme** | Known deployer + themed + both agree | 67% | +249% | Best filter stack |

Yoda LOSES -63% on deployer-cluster tokens by entering at creation.
NEO WINS +61% on the same tokens by waiting for confirmation.
The deployer filter lets us **be NEO** — or even front-run him.

## Recommended Strategy: Deployer-Gated Pre-Position

### How it works

```
[t+0s]    Known deployer creates token (we detect via CREATE monitoring)
[t+9-11s] Yoda enters (she watches these deployers too) — OUR TRIGGER
[t+5min]  We evaluate: price >= 80% of Yoda entry? → ENTER at full size
[t+5-10m] NEO enters → his demand pushes price up → we're already in
[t+?]     Exit on leader sell signal (existing mirror logic)
```

### Entry criteria (ALL must be true)

1. Token deployer is on watchlist (5 wallets)
2. Token symbol matches deployer's theme (regex: `uni|frog|frong|abe|hay|corn|cat|🐸|🦄|sushi|swap|pool|caesar`)
3. Yoda has entered within 60s of creation (confirms deployer is active)
4. Price at +5min >= 80% of Yoda's entry price (not dumping)

### Sizing

| Condition | Size |
|-----------|------|
| All 4 criteria met | `confirm_weth` (0.07-0.1 ETH) — skip scout phase entirely |
| Deployer + theme but no fast Yoda | `scout_weth` (0.001 ETH) — wait for cluster confirm |
| Neither deployer nor theme | Current behavior (normal cluster logic) |

### Expected performance

- ~12 qualifying trades per 36h window
- 67% win rate
- +0.249 ETH per trade on 0.1 ETH risked
- **~3 ETH profit per 36h cycle** (vs ~1.5 ETH from current cluster)
- Biggest wins: UNIFRONG +0.91, CHWDR +1.01, FRONG +2.19, STONKFI +3.33

### Why this is better than "Strategy C" (dust at creation)

Original Strategy C proposed entering dust at creation and sizing up on leader confirm. The backtest showed this LOSES money:
- Yoda enters fast on 8 tokens from known deployers → net -15.6%
- Fast Yoda alone is NOT the filter (she apes everything)
- The 5-min price stability check eliminates the 4 tokens that immediately dump
- Combined with theme filter, hit rate jumps from 50% to 67%

## The Pre-Position Edge (front-running NEO)

```
Current flow:   NEO buys → we detect (+0.7s) → we buy (+1.1s) → slippage
Enhanced flow:  Deployer creates → Yoda confirms (+9s) → we buy (+5min)
                → NEO buys (+5-10min) → his demand = our exit liquidity
```

We enter 5+ minutes BEFORE NEO. His buy is demand that pushes our position into profit. We're not copying him — we're positioned ahead of him using the same signal he uses (deployer pattern), just with automated detection instead of his manual review.

## Key Timing Data

| Token | Deployer | NEO entry (vs creation) | Yoda entry (vs creation) |
|-------|----------|------------------------|--------------------------|
| Hay | 0x023d | 0 min | 0 min |
| CORN | 0x023d | 0 min | 0 min |
| 🐸 | 0x91e7 | 3 min | 8 min |
| LILUNI | 0x91e7 | never | 0 min |
| Uniswap | 0x91e7 | never | 0 min |
| UNISOCKS | 0x91e7 | never | 0 min |
| ABE | 0x91e7 | 157 min | 21 min |
| FRONG | 0x8b5f | 6 min | 6 min |

Yoda consistently enters at 0 minutes after creation — she's watching these deployer wallets. This confirms the signal is real and exploitable.

## Implementation Path

### Phase 1: Deployer-filtered sizing (EASY — config change only)
- Add `deployer_watchlist` to cluster params (5 addresses)
- Add `deployer_theme_regex` per deployer
- When cluster scout fires: check token deployer (one `token holders --tag dev` call, cacheable)
- If deployer+theme match: skip scout → enter at `confirm_weth` immediately
- If not: keep current `scout_weth` behavior

### Phase 2: Deployer CREATE monitoring (MEDIUM — new feed subscription)
- Subscribe to pending/confirmed txs `from=<deployer>` where `to=null` (contract creation)
- On CREATE detected: parse deployed contract for token metadata (name/symbol)
- If theme matches: set a 5-min evaluation window
- At +5min: check if Yoda entered + price stability → auto-enter

### Phase 3: Pre-position mode (ADVANCED — new trade type)
- New entry type: `deployer_preposition` (distinct from `cluster_scout`/`cluster_confirm`)
- Enters at full size without waiting for cluster confirm
- Exit logic: mirror leader sell OR stop-loss at -50% of entry price
- Dashboard tracking: separate PnL column for deployer-sourced vs normal cluster

### Phase 4: Network graph monitoring (OPTIONAL — highest alpha, lowest volume)
- Watch connector wallet `0x8295` for buys
- If connector buys a token from a known deployer → promote signal to Tier 1
- This fires before any leader (NEO/Yoda) enters

## Risk / Limitations

- **Sample size**: 36h window, 12 qualifying trades. Need to validate on longer history.
- **Deployer rotation**: These wallets may stop deploying or change themes. Watchlist needs periodic refresh (re-run `resolve_deployers.py` weekly).
- **Yoda as canary**: If Yoda stops watching these deployers, Tier 1 signal degrades to Tier 2.
- **Theme drift**: Deployer's popular theme may shift. Theme regex needs updating.
- **Adversarial**: If others discover these deployers, the edge compresses. The network/connector signal (Phase 4) is harder to front-run.

## Deployer Theme Patterns

| Deployer | Theme Regex | Example Hits |
|----------|-------------|--------------|
| `0x91e7` | `uni\|swap\|frog\|frong\|abe\|🐸\|🦄\|sock\|corn` | UNISOCKS, 🐸, ABE, UNICORN, LILUNI |
| `0x023d` | `uni\|cat\|corn\|hay\|food\|farm` | UNICAT, CORN, Hay |
| `0x8b5f` | `frog\|frong\|cat\|lil\|stella\|abe` | FRONG, STELLA, ABE, Liluni |
| `0x81f7` | `teresa\|wizz\|umia` | TERESA, WIZZ |
| `0x9677` | `dojo\|stealth\|sushi` | DOJO, GSTEALTH, SUSHIMI |

## Edge Profile (excl. TERESA, pure meme-scout)

```
12 trades @ 0.1 ETH each:
  Losses: 4 trades, -0.15 ETH total (max single loss: -0.10 ETH = -100%)
  Wins:   8 trades, +3.14 ETH total
  Net:    +2.99 ETH (+249% ROC)

  Top 2 wins = 88% of all profit (FRONG +1839%, UNIFRONG +919%)
  Payoff ratio: 10.5x (avg win / avg loss)
  Kelly fraction: 63.5% → half-Kelly = 31.7% of bankroll per trade
```

**Fat-tailed distribution** — the edge comes from rare 10-20x winners. Execution rules:
1. No tight stop-losses (max loss = 0.1 ETH; one 18x tail win covers 18 max losses)
2. Hold winners aggressively (don't exit at 2x when 10x+ is in the distribution)
3. Selection > size > speed

## TERESA: Separate Signal (Virtuals Agent Meta)

TERESA is a fundamentally different trade from the meme-scout deployer play:
- NEO enters 28 HOURS after creation (not minutes)
- Position size: 900-2900 ETH (not 0.1 ETH)
- Deployer: `0x81f7ca` (Virtuals factory, 458 buys / 0 sells / 30+ tokens/day)
- PnL: +2030 ETH on the big one (+69% ROI)

This is a Virtuals agent conviction hold, not a fast-entry meme trade. Different strategy bucket — requires separate analysis of which Virtuals agents to hold.

## Data & Scripts

- `resolve_deployers.py` — resolves token→deployer mapping via `gmgn-cli token holders --tag dev`
- `deployer_clusters.json` — full deployer map + clusters
- `deployer_profiles.json` — deployer wallet activity stats
- `deployer_network.json` — cross-deployer trading graph
- `deployer_full_profiles.json` — hit rate + token count per deployer
