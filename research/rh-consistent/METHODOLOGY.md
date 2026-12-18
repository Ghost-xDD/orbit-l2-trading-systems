# Robinhood Chain (`chain_id = 4663`) Copy-Tradeable Consistent Winners: End-to-End Discovery & Verification Methodology

**Date:** October 16, 2026  
**Interactive Watchlist:** `research/rh-consistent/wallets_rh_consistent.html` (generated via `build.py`)  
**Structured Dataset:** `research/rh-consistent/wallets_rh_consistent.json` (generated via `build.py`)  
**SQL Queries:**
- [`research/dune/dune_rh_copyable_7d.sql`](../dune/dune_rh_copyable_7d.sql) — Core 7d Pons-only native-ETH copyable winners
- [`research/dune/dune_rh_copyable_7d_broad.sql`](../dune/dune_rh_copyable_7d_broad.sql) — Expanded token cap (`3–120` tokens/7d) & top-level `tx_to` router attribution
- [`research/dune/dune_rh_all_routers_7d.sql`](../dune/dune_rh_all_routers_7d.sql) — Router-partitioned discovery across all 15+ active Robinhood routers
- [`research/dune/dune_rh_swing_twins_7d.sql`](../dune/dune_rh_swing_twins_7d.sql) — Dedicated `0x83055f` / `0xd2d3c4` swing-twin discovery query (`med_entry >= +90s`, `med_hold >= 5m`)

---

## 1. Executive Summary & Core Thesis

Finding copy-tradeable wallets on Robinhood Chain (`chain_id = 4663`) requires solving three structural problems that break standard leaderboard or naive Dune queries:
1. **High-MC Pack Selection Bias Is Flawed:** Filtering only for wallets that hit high-market-cap moonshots misses the most reliable daily grinders (whose tokens often peak at modest market caps where they extract `1.3x–3.0x` across multiple sell clips) and over-indexes on single-trade lottery winners.
2. **Raw On-Chain Swap PnL Diverges Sharply from Realized Copyable PnL:** Naive `quote_out - quote_in` queries on Dune inflate PnL for wallets that:
   - Dump tokens transferred in from deployer or sister wallets (or sell spam dust airdrops).
   - Made their profits 8–14 days ago while losing or flatlining in the last 7 days (e.g., `0xefb54c3897667c3a83489e563f99b122504e1ba5`, which showed `$7,372` on a 14d Dune query but only `$598` on GMGN's strict 7d window).
   - Execute 0-ETH internal WETH-wrapping block-0 snipes (`0x80e49ed1...`, `0x84021dc2...`, `0x046e3c2e...`, `0x75379d5d...`) that are impossible for a copy-trader to follow.
   - Trade non-memecoin RWA/stock pools (`0x520ed467...`, `0x055de4ce...`) or wash-trade migration routers (`0x0a09e9e9...`).
3. **Router Masking on Bonding Curves:** Direct and routed swaps on the Pons v2 bonding curve emit logs where `contract_address` is the token's curve contract, hiding the top-level router (`tx_to`) actually called by the trader (`GMGN_6505`, `Axiom_9689`, `UnivRouter_8876`, `Instant_caf6`, `Dag_6e2a`, `Router_f0b7`, `Router_b33d`, `Router_e9f8`, `Bot_190b`, `Bot_e91f`).

To solve all three, we built a **6-stage Dune SQL + GMGN 7d Ground-Truth Verification Pipeline** anchored around two high-signal reference archetypes (`0x83055f3e7be4e289733bbc8c7bd42a6443177f07` on `GMGN_6505` and `0xd2d3c4d7aca7c6746b0e264207bc50d53527fe35` on `Axiom_9689 + UnivRouter_8876`). Every single wallet in the final 55-wallet dataset has been cross-verified via `gmgn-cli portfolio stats --chain robinhood --period 7d` to confirm **>= $1,000 7d realized profit**, **>= 58% 7d win rate**, and **>= 3 green days in the last 7 days**.

---

## 2. Reference Wallet Anatomy: What True Copy-Tradeable Edge Looks Like

### Reference A: `0x83055f3e7be4e289733bbc8c7bd42a6443177f07` (Fresh High-Conviction Swing Duo on GMGN)
- **Wallet Age:** `5 days` old (fresh rotation wallet).
- **Synchronized Partner:** Paired with `0x32f8544de85b4e9d874c7aeada9493359d43502b` (also 5 days old, `3/3` green days, `+$1,288` GMGN 7d realized, `83.3%` WR, `2.22x` median ROI).
- **7d Consistency:** `3 / 3` green days (`100%` green day rate, `0` red days).
- **GMGN 7d Realized PnL:** **`+$1,799`** (`+$1,302` excluding its single best trade — proving multi-token consistency rather than one lucky hit).
- **Win Rate & ROI:** **`75.0%` GMGN 7d WR** (`100%` on resolved Pons episodes), **`2.94x` median ROI** on **`$369` median buy cost**.
- **Copy-Tradeable Timing:**
  - **Median Entry After Token Launch:** **`+66.4 minutes`** (waits over an hour after launch for initial sniper/bundler churn to clear before entering).
  - **Median Hold Time:** **`36 hours 27 minutes`** (`2,187.3m`).
  - **Execution Profile:** `2B / 2S` clips via `GMGN_6505` (`0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc`).

### Reference B: `0xd2d3c4d7aca7c6746b0e264207bc50d53527fe35` (7/7 Green-Day Swing Trader on Axiom + Universal Router)
- **Wallet Age:** `12 days` old.
- **Synchronized Partners:** Light duo/trio overlap (`<=15s` on 3–4 tokens) with `0x2f3e3247194f79d75ee310475e7a3c3f049671b4` (`+$911` GMGN 7d) and `0x626143...`.
- **7d Consistency:** **`6 / 6` to `7 / 7` green days (`100%` green day rate, `0` red days)** — profitable every active day of the week.
- **GMGN 7d Realized PnL:** **`+$2,438`** (`+$1,608` to `+$1,742` excluding its single best trade).
- **Win Rate & ROI:** **`60.0%` GMGN 7d WR** (`87.5%–88.9%` on resolved Pons episodes), **`1.44x` median ROI** on **`$499` median buy cost**.
- **Copy-Tradeable Timing:**
  - **Median Entry After Token Launch:** **`+106.8 hours` (`4.4 days`)** — exclusively swing-trades established mid-cap tokens days after launch.
  - **Median Hold Time:** **`2 hours 43 minutes`** (`162.9m`).
  - **Execution Profile:** `2B / 2S` clips across **`Axiom_9689`** (`AXIOM_ROUTER_2 = 0x9689992f5b5c09447f15906d8d11214944488341`, selector `0x3e0f9c3c`) and **`UnivRouter_8876`** (`0x8876789976decbfcbbbe364623c63652db8c0904`), holding `1.18 ETH` live balance.

---

## 3. On-Chain Architecture & Contract Directory on Robinhood (`chain_id = 4663`)

### 3.1 Core Protocol & Quote Contracts
| Contract / Asset | Address | Role & Decoding Notes |
|---|---|---|
| **Pons v2 Launchpad Factory** | `0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e` | Emits curve creation log `topic0 = 0x8d4aad4953d0ca700d468f3753aa14432d1b35b43ec6409f051fb6aa43a89607` where `substring(topic1 FROM 13 FOR 20)` is the **token** and `substring(topic2 FROM 13 FOR 20)` is the **bonding curve**. |
| **Pons v2 Curve Buy Event** | `topic0 = 0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455` | `word0` (bytes 17..32 of `data` / `1e18`) = **native ETH spent**; `word1` (bytes 49..64 of `data` / `1e18`) = **token quantity bought**. |
| **Pons v2 Curve Sell Event** | `topic0 = 0x8113d738abdcb6b38357e9d53a54a7157861a09031b453651f0fe7fe151f59df` | `word0` (bytes 17..32 of `data` / `1e18`) = **token quantity sold**; `word1` (bytes 49..64 of `data` / `1e18`) = **native ETH received**. |
| **Uniswap V4 PoolManager** | `0x8366a39cc670b4001a1121b8f6a443a643e40951` | Primary V4 singleton pool manager on Robinhood (used with Pons Hook `0xe5e702641ea86f4ae6cc3cdaed2b886f976be044` and Dynamic Fee Hook `0x4e3468951d49f2eea976ed0d6e75ffcb44a9a544`). |
| **WETH (Wrapped ETH)** | `0x0bd7d308f8e1639fab988df18a8011f41eacad73` | Primary wrapped native quote token on graduated DEX pools. |
| **USDG (Global Dollar)** | `0x5fc5360d0400a0fd4f2af552add042d716f1d168` | Stablecoin quote asset on Robinhood DEX pools. |
| **Native ETH Sentinel** | `0x0000000000000000000000000000000000000000` | Used in `dex.trades` when native ETH is the input/output leg. |

### 3.2 Complete Robinhood Router Census (`tx_to` Classification Aligned with `mirror/src`)
By joining `dex.trades` and `robinhood.logs` with `robinhood.transactions` (`tx_to`) and cross-referencing `mirror/src/` (`axiom.rs`, `gmgn.rs`, `ur.rs`, `instant.rs`, `misc_swap.rs`), we classified every active router on Robinhood over the last 7 days:

| Router Tag | Contract Address (`tx_to`) | 7d Unique Wallets (Pons / Total) | Classification & Copy-Trade Signal |
|---|---|---:|---|
| **`UnivRouter_8876`** | `0x8876789976decbfcbbbe364623c63652db8c0904` | `12,135` / `133,133` | **Uniswap Universal Router 1 (`ur.rs: UR_ROUTER`).** Primary public DEX router for graduated Pons tokens and swing traders (`0xd2d3c4...`, `0x76c6c5...`, `0x9fcc4e...`). Also used for sell legs by the `0x8e5b` pack. |
| **`GMGN_6505`** | `0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc` | `10,196` / `17,756` | **GMGN Router (`gmgn.rs: GMGN_ROUTER`, selector `0x4d819a2a`).** Highest density of copyable solo traders, fresh rotations (`0x83055f...`, `0xe85f83...`), and multi-clip packs (`0x0ec2c4...`). |
| **`Dag_6e2a`** | `0x6e2a35a7ad683cf634d91492d73bb7ff774c6919` | `9,708` / `21,660` | **DAG Aggregator Router (`misc_swap.rs: DAG_ROUTER_6E2A`, selector `0x0c307f76`).** |
| **`Router_204f`** | `0x204faca1764b154221e35c0d20abb3c525710498` | `5,758` / `58,646` | Retail DEX router. |
| **`Matcha_1ff3`** | `0x0000000000001ff3684f28c67538d4d072c22734` | `4,447` / `12,673` | **0x / Matcha Settler.** Used by high-balance multi-router swing traders (`0x9fcc4e...`). |
| **`Router_f0b7`** | `0xf0b7eaaf868191adc00065ca13391ef436ce8faf` | `4,439` / `7,470` | **Fast Curve/DEX Router.** Used by `0x0cb2e1...`, `0x46eba4...`, `0x50fce6...`, `0x1d84d4...`, `0x3a2a63...`. |
| **`Instant_caf6`** | `0xcaf681a66d020601342297493863e78c959e5cb2` | `3,477` / `135,629` | **Instant Router (`instant.rs: CAF681`).** High-volume execution router (`0xd46547...`, `0x9fcc4e...`). |
| **`OKX_b300`** | `0xb300000b72deaeb607a12d5f54773d1c19c7028d` | `3,131` / `5,991` | **OKX DEX Router.** |
| **`Axiom_9689` / `Axiom_4a86`** | `0x9689992f5b5c09447f15906d8d11214944488341` / `0x4a86009a36fcec5aa341ffceb3205a911fcf6f60` | `2,837` / `5,772` (`90,595` txs/7d) | **Axiom Router 2 (`axiom.rs: AXIOM_ROUTER_2`) & Axiom Router 1 (`AXIOM_ROUTER`), selector `0x3e0f9c3c` (`execute`).** Supports V3 (`0x00`, `0x22`), V4 (`0x19` buy, `0x1a` sell), and Pons Curve (`0x37` buy, `0x38` sell) plus fee tips (`0x05`). Used by **10 verified consistent winners** including reference wallet `0xd2d3c4...` (`+$2,438`), `0x597f4c...` (`+$2,351`), `0xc2aae8...` (`+$2,762`), `0xa14cff...` (`+$1,641`), `0xfe63af...` (`+$1,355`), `0x457ede...` (`+$1,353`), `0x720cba...` (`+$1,320`), `0x2f5187...` (`+$1,053`), `0xa3e337...` (`+$8,071`), and `0x565b12...` (`+$7,683`). |
| **`Proxy_6861`** | `0x6861639c7b7e70021deb1786941afeb7659ddd45` | `2,031` / `2,031` | **ERC1967 Proxy Router.** Used for curve/DEX buys by the 10-wallet `0x8e5b` cabal (`0xbd48b0...`, `0xb45a1d...`, `0x8e5be8...`). |
| **`Kyber_6131`** | `0x6131b5fae19ea4f9d964eac0408e4408b66337b5` | `1,494` / `5,014` | **KyberSwap MetaAggregationRouterV2.** Used by `0x9fcc4e...` (`10.61 ETH` balance). |
| **`Router_b33d`** | `0xb33d122f3b13dff688c429614228d5ee2a41c341` | `1,378` / `2,977` | Paired with `Router_f0b7` by swing traders `0x46eba4...`, `0x50fce6...`, and `0x1d84d4...`. |
| **`Bot_e91f`** | `0x00000000e91fc5bad977c0cc4ad60557c06886a2` | `713` / `1,144` | **Vanity Execution Router (`misc_swap.rs: BOT_E91F`, selector `0x1dcd4dad`).** Used by 12d fresh swing trader `0x0cb2e1...` (`+$2,931`), `0x2e5626...` (`+$2,622`), and `0xf4ec3e...` (`+$1,125`). |
| **`Router_81da`** | `0x81da6bcd98ae46621a1e9743a3f51b10b7e16d97` | `568` / `981` | Used by `5/5` green-day swing trader `0xcba562...` (`+$1,382`, `100%` WR). |
| **`Router_e9f8`** | `0xe9f89a769f234f6cc75e1c1c6b1fd9963d72c652` | `298` / `444` | **High-WR Curve Wrapper Router.** Used by `7/7` green-day duos (`0xb2977c...` / `0x7ac08f...`, `0x9be267...` / `0x64f16b...`), `0x60acca...`, and `0x65ff1c...`. |
| **`Bot_190b`** | `0x190b452d16e12e3beedd76a030ea991fe3856c33` | ~250 | Paired with `Axiom_9689` and `GMGN_6505` by `0xa3e337...` (`+$8,071`) and `0x565b12...` (`+$7,683`). |
| **`Router_d6d3`** | `0xd6d35b56237a05afd4cd7e441226fefc3f78c4e6` | `3` / `7,114` | Used by the WETH-funded trio `0xc0e821...` (`+$15,301`), `0x5acd5f...` (`+$8,992`), `0xcf21d6...` (`+$7,927`). |
| **Excluded Bots / Non-Meme Pools** | `0x75379d5d`, `0x80e49ed1`, `0x84021dc2`, `0x046e3c2e`, `0x0a09e9e9`, `0x520ed467`, `0x055de4ce` | — | **Explicitly Blacklisted:** 0-ETH WETH-wrapping block-0 snipers (`0x80e4`, `0x8402`, `0x7537`), wash/migration routers (`0x0a09e9e9`), and RWA/stock liquidity pools (`0x520ed467`, `0x055de4ce`). |

---

## 4. Failure Modes Diagnosed & Exact Technical Fixes

During iterative testing, we identified five specific reasons why raw Dune queries produced false positives (such as `0xefb54c3897667c3a83489e563f99b122504e1ba5` showing `$7,372` on Dune while having only `$598` 7d realized PnL on GMGN):

1. **Failure Mode 1: 14-Day vs 7-Day Window Drift**
   - *Diagnosis:* `0xefb54c...` earned ~90% of its profit 8–13 days ago. When viewed on GMGN's **7d** tab, its realized profit was `$598`.
   - *Fix:* Hardcoded `block_time >= CURRENT_TIMESTAMP - INTERVAL '7' DAY` across all CTEs (`eth_txs`, `raw`, `curve`) and verified every candidate against `gmgn-cli portfolio stats --chain robinhood --period 7d`.
2. **Failure Mode 2: Transferred-In Token Dumps & Spam Airdrops**
   - *Diagnosis:* Wallets frequently receive spam dust tokens or have tokens transferred in from sister wallets and sell them. In naive SQL (`SUM(sell_usd) - SUM(buy_usd)`), selling transferred tokens looks like 100% pure profit with zero cost basis.
   - *Fix:* Enforced three episode-level gates in the `eps` CTE:
     - `first_buy_ts IS NOT NULL` (must have an on-chain buy transaction by that wallet).
     - `quote_in >= $50–$60` (minimum real capital committed).
     - **`qty_sold <= qty_bought * 1.05`** (a wallet cannot sell more than 105% of the exact token quantity it bought inside the window).
3. **Failure Mode 3: 0-ETH WETH-Wrapping Sniper Contracts**
   - *Diagnosis:* Wallets like `0x80e49ed1...`, `0x84021dc2...`, `0x046e3c2e...`, and `0x75379d5d...` showed `100%` win rates and `$50k–$180k` PnL, but inspected transactions revealed `msg.value = 0` — they call private pre-funded WETH-wrapping sniper contracts in block 0 (`+0.0m` after launch).
   - *Fix:* Joined `robinhood.transactions` (`eth_txs`) on `tx_hash` and required `tx_eth_val >= 0.002 ETH` (real native ETH sent with the buy tx) or USDG quote swaps, plus required `med_entry_after_launch_s >= 90` in the swing-twin query.
4. **Failure Mode 4: Same-Transaction Curve + DEX Double Counting**
   - *Diagnosis:* When a router wraps a Pons curve trade or graduates a curve in the same tx, both `dex.trades` and `robinhood.logs` can emit events for the same `(tx_hash, token)`.
   - *Fix:* Partitioned over `(tx_hash, token)` with `MAX(CASE WHEN src = 'dex' THEN 1 ELSE 0 END) OVER (PARTITION BY tx_hash, token) AS has_dex` and filtered `WHERE (w.src = 'dex' OR w.has_dex = 0)`.
5. **Failure Mode 5: Wash Routers (`0x0a09e9e9` + `0x0d9187d4`)**
   - *Diagnosis:* Wallets routing through `0x0a09e9e9...` appeared to have `7/7` green days on Dune, but `gmgn-cli` revealed `$0` to `-$7` actual PnL and `10%–22%` win rates (automated wash/LP cycling).
   - *Fix:* Every Dune candidate is passed through Stage 6 (`gmgn-cli` 7d verification), which immediately drops any wallet whose GMGN 7d `realized_profit < $1,000` or `winrate < 58%`.

---

## 5. Step-by-Step Pipeline Architecture

### Step 1: Decode Pons v2 Factory & Bonding Curve Logs (`launch` & `curve` CTEs)
```sql
launch AS (
    SELECT
        substring(topic2 FROM 13 FOR 20) AS curve,
        max(substring(topic1 FROM 13 FOR 20)) AS token,
        min(block_time) AS launch_ts
    FROM robinhood.logs
    WHERE contract_address = 0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e
      AND topic0 = 0x8d4aad4953d0ca700d468f3753aa14432d1b35b43ec6409f051fb6aa43a89607
      AND block_date >= DATE '2026-06-01'
    GROUP BY 1
)
```
For bonding curve swaps (`0xec36bf57...` = buy, `0x8113d738...` = sell), 256-bit uints in `data` are decoded via 64-bit big-endian slices:
```sql
(
    CAST(from_big_endian_64(substring(data FROM 17 FOR 8)) AS DOUBLE) * 18446744073709551616e0
    + CAST(from_big_endian_64(substring(data FROM 25 FOR 8)) AS DOUBLE)
) / 1e18 AS word0
```

### Step 2: Join `robinhood.transactions` for Native ETH & True `tx_to` Router Attribution (`eth_txs` & `legs` CTEs)
- Extracts `tx_to` and `CAST("value" AS DOUBLE) / 1e18 AS eth_val` from `robinhood.transactions`.
- Maps `COALESCE(et.tx_to, w.router)` to canonical router tags (`GMGN_6505`, `Axiom_9689`, `UnivRouter_8876`, `Instant_caf6`, `Dag_6e2a`, `Router_f0b7`, `Router_b33d`, `Router_e9f8`, `Bot_e91f`, `Bot_190b`, `Kyber_6131`, `Matcha_1ff3`, etc.).
- Computes dynamic USD per quote unit (`usd_per_unit`) across `native`, `weth`, and `usdg` buckets so bonding-curve native ETH legs are accurately priced in USD alongside `dex.trades`.

### Step 3: Build Token Episodes (`tok` & `eps` CTEs)
Aggregates by `(wallet, token)` to compute:
- `first_buy_ts`, `last_ts`, `buy_day = DATE_TRUNC('day', first_buy_ts)`
- `hold_s = date_diff('second', first_buy_ts, last_ts)`
- `entry_after_launch_s = date_diff('second', launch_ts, first_buy_ts)`
- `n_buy_txs`, `n_sell_txs` (to identify `1B/5S` multi-clip scalers vs `1B/1S` or `2B/1S` swing traders)
- Episode state:
  - `'sold'` if `qty_sold >= qty_bought * 0.80`
  - `'dead'` if `last_ts < CURRENT_TIMESTAMP - INTERVAL '48' HOUR`
  - `'open'` otherwise

### Step 4: Daily Consistency & Ex-Best Filtering (`daily_pnl`, `day_stats`, `wallet_stats`)
- Groups resolved episodes (`state <> 'open'`) by `(wallet, buy_day)` to count `active_days`, `green_days` (`day_realized_pnl > 0`), and `red_days`.
- Computes `pnl_ex_best = realized_pnl - best_pnl` to guarantee profit is distributed across multiple tokens.

### Step 5: Co-Buyer Synchronization Graph (`peer_links` CTE)
- Self-joins `qual_eps` where two wallets buy the **exact same token within `<= 10-15 seconds` of each other** (`ABS(date_diff('second', a.first_buy_ts, b.first_buy_ts)) <= 15`) on **`>= 2` distinct tokens**:
  - `sync_peers = 0` -> **`SOLO`**
  - `sync_peers IN (1, 2)` -> **`DUO_TRIO`**
  - `sync_peers >= 3` -> **`PACK`**

### Step 6: Direct GMGN 7d CLI Ground-Truth Verification
Every candidate wallet returned by Dune is queried via:
```bash
gmgn-cli portfolio stats --chain robinhood --period 7d --wallet <wallet_address>
```
We parse `realized_profit`, `pnl_stat.winrate`, `pnl_stat.token_num`, `buy`, `sell`, and `native_balance`, retaining only wallets with:
- **`gmgn_7d >= $1,000`**
- **`gmgn_wr >= 58.0%`**
- **`green_days >= 3` in the trailing 7 days**

---

## 6. Complete Directory of All 55 GMGN-Verified Copy-Tradeable Winners

### 6.1 Cohort 1: `0x83055f` & `0xd2d3c4` Swing Twins (`>= +3m` Entry After Launch, `>= 15m` Hold, Solo/Duo) — 22 Wallets
These wallets mirror the exact copy-tradeable edge of `0x83055f3e...` and `0xd2d3c4d7...`: they **never snipe block 0** (entering minutes to days after launch) and **hold for 15 minutes to 43+ hours**, giving a copy-trader ample time to enter and exit without MEV/slippage decay.

| # | Wallet | Mode | Age | 7d Green / Active | GMGN 7d Realized | 7d Ex-Best | GMGN 7d WR | Med ROI | Med Buy | Med Entry Delay | Med Hold | Clips (B/S) | 7d Toks (B/S) | Live ETH | Routers Used (`tx_to`) | Sync Peers (`<=15s`) |
|---:|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---|
| 1 | `0xd2d3c4d7aca7c6746b0e264207bc50d53527fe35` **[REF d2d3 (7/7d Swing)]** | `DUO_TRIO` | 12d | **6/6d** (100%) | **+$2,438** | +$1,608 | **60.0%** | **1.44x** | $499 | **+4.4d** | **2h 43m** | `2B/2S` | 28 (21/26) | 1.18 E | `Axiom_9689+UnivRouter_8876` | `0x2f3e32(3)` |
| 2 | `0x83055f3e7be4e289733bbc8c7bd42a6443177f07` **[REF 8305 (5d Fresh Swing)]** | `DUO_TRIO` | 5d | **3/3d** (100%) | **+$1,799** | +$1,323 | **75.0%** | **2.95x** | $363 | **+12m** | **36h 27m** | `1B/1S` | 25 (7/7) | 0.05 E | `GMGN_6505` | `0x32f854(4)` |
| 3 | `0x9fcc4ecdcae33799fc92e16ade07f81687a49b7d` | `SOLO` | 36d | **7/7d** (100%) | **+$3,827** | +$3,292 | **68.2%** | **1.03x** | $686 | **+10.5d** | **43h 36m** | `5B/5S` | 211 (1105/1250) | 10.61 E | `Kyber_6131+Matcha_1ff3+Instant_caf6+UnivRouter_8876` | `—` |
| 4 | `0x597f4c24e785c14b6159a046a95094845fe437c1` | `SOLO` | 43d | **6/6d** (100%) | **+$2,351** | +$544 | **70.4%** | **1.07x** | $371 | **+2h 38m** | **34m** | `1B/1S` | 40 (53/50) | 0.01 E | `Axiom_9689` | `—` |
| 5 | `0x76c6c55146e7fe3f1e8bfe54f4c1761dd624e6f1` | `SOLO` | 45d | **5/6d** (83%) | **+$3,484** | +$552 | **65.4%** | **1.09x** | $1,263 | **+22.5d** | **46h 1m** | `2B/2S` | 60 (43/63) | 1.18 E | `UnivRouter_8876` | `—` |
| 6 | `0xcba5625d2343a4ad62dca2c7ce1ec5c0056f5c31` | `DUO_TRIO` | 39d | **5/5d** (100%) | **+$1,382** | +$680 | **100.0%** | **1.47x** | $506 | **+14.3d** | **1h 20m** | `1B/2S` | 14 (17/16) | 0.06 E | `0x81da6bcd` | `0x08567a(7), 0x577954(6)` |
| 7 | `0xc8b9f07c5526077cab8b47168feef9a79535f9c4` | `DUO_TRIO` | 29d | **5/5d** (100%) | **+$1,346** | +$1,066 | **77.8%** | **1.53x** | $246 | **+20m** | **1h 36m** | `1B/1S` | 31 (13/14) | 1.19 E | `GMGN_6505` | `0x841b80(2), 0xf949bf(2)` |
| 8 | `0xf4ec3efee9aa547f5beee414b39e0e4c4e8827be` | `SOLO` | 44d | **5/6d** (83%) | **+$1,125** | +$806 | **62.5%** | **1.31x** | $578 | **+4.3d** | **22m** | `1B/1S` | 29 (28/28) | 1.01 E | `Bot_e91f` | `—` |
| 9 | `0x46eba4115c3bcda4ba332f5ba5245491896b665b` | `DUO_TRIO` | 45d | **5/5d** (100%) | **+$1,017** | +$651 | **88.9%** | **1.36x** | $295 | **+2.7d** | **21m** | `2B/1S` | 22 (24/15) | 0.01 E | `Router_b33d+Router_f0b7` | `0x626143(8), 0x154a99(6)` |
| 10 | `0x87b9e3ec5cfd29d5401cc642edb81104245518fd` | `SOLO` | 30d | **4/6d** (67%) | **+$3,436** | +$327 | **70.6%** | **1.11x** | $254 | **+2.3d** | **12h 8m** | `2B/1S` | 26 (53/43) | 0.13 E | `0xe492912f` | `—` |
| 11 | `0x6e2145cbee4b23aaad48b4bed00c2eae4b14a7bc` | `SOLO` | 39d | **4/5d** (80%) | **+$2,601** | +$177 | **60.0%** | **1.11x** | $1,353 | **+13h 50m** | **47h 24m** | `16B/6S` | 50 (210/71) | 1.53 E | `GMGN_6505` | `—` |
| 12 | `0x732975c85e6802e9d632acae1c55275ab7a60017` | `SOLO` | 29d | **4/4d** (100%) | **+$2,369** | +$808 | **75.0%** | **2.03x** | $241 | **+7h 34m** | **7h 55m** | `1B/1S` | 16 (8/11) | 1.22 E | `GMGN_6505` | `—` |
| 13 | `0x016b6f30f131658fbab06a2f8cb8640bc9ec3573` | `DUO_TRIO` | 29d | **4/4d** (100%) | **+$2,008** | +$1,839 | **100.0%** | **1.99x** | $250 | **+15h 44m** | **3h 8m** | `2B/1S` | 16 (10/7) | 1.17 E | `GMGN_6505` | `0x841b80(2)` |
| 14 | `0x80355d3acb6f9037aa41c4c76b0cd399138b3757` | `DUO_TRIO` | 29d | **4/4d** (100%) | **+$2,008** | +$618 | **100.0%** | **3.12x** | $246 | **+24h 35m** | **3h 36m** | `1B/2S` | 10 (6/6) | 1.16 E | `GMGN_6505` | `0x841b80(2)` |
| 15 | `0x50fce693aebb77ce7dfa06352ae2b0860ddb4785` | `SOLO` | 45d | **4/5d** (80%) | **+$1,781** | +$791 | **66.7%** | **1.06x** | $148 | **+10h 10m** | **37h 3m** | `1B/1S` | 23 (17/13) | 0.61 E | `Router_b33d+Router_f0b7` | `—` |
| 16 | `0xfc32318655870d94e1c1e52219d38788f554ac75` | `SOLO` | 29d | **4/4d** (100%) | **+$1,668** | +$1,491 | **100.0%** | **3.29x** | $248 | **+21h 32m** | **6h 38m** | `2B/2S` | 12 (6/11) | 1.03 E | `GMGN_6505` | `—` |
| 17 | `0xf949bf0c3ba3166d56af0ff13ddb8736286b5848` | `DUO_TRIO` | 29d | **4/5d** (80%) | **+$1,220** | +$1,324 | **75.0%** | **1.75x** | $297 | **+9h 50m** | **5h 18m** | `2B/1S` | 23 (16/9) | 0.70 E | `GMGN_6505` | `0xc8b9f0(2)` |
| 18 | `0x0263f8bcdf82eed5ac047d828f4163238ae8b754` | `SOLO` | 29d | **3/4d** (75%) | **+$2,672** | +$662 | **70.0%** | **1.31x** | $495 | **+2.7d** | **10h 47m** | `2B/1S` | 32 (22/22) | 2.07 E | `GMGN_6505` | `—` |
| 19 | `0x1d84d4070ca111abfa12470097a9a193a113d7fe` | `SOLO` | 18d | **3/4d** (75%) | **+$2,561** | +$850 | **72.7%** | **1.18x** | $248 | **+7.5d** | **1h 4m** | `1B/1S` | 19 (61/32) | 0.89 E | `Router_b33d+Router_f0b7` | `—` |
| 20 | `0xdc9f80112d431e30df3063b107a1e490f04c8ec7` | `SOLO` | 30d | **3/3d** (100%) | **+$1,736** | +$294 | **60.0%** | **1.42x** | $369 | **+20m** | **51m** | `1B/3S` | 18 (11/22) | 1.17 E | `GMGN_6505` | `—` |
| 21 | `0xa14cff377244082d15850eff33a2c7bc584ef1d7` | `DUO_TRIO` | 30d | **3/3d** (100%) | **+$1,641** | +$695 | **62.5%** | **2.66x** | $156 | **+45m** | **43h 11m** | `1B/1S` | 13 (6/8) | 0.20 E | `Axiom_9689` | `0x720cba(2)` |
| 22 | `0x32f8544de85b4e9d874c7aeada9493359d43502b` | `DUO_TRIO` | 5d | **3/3d** (100%) | **+$1,288** | +$963 | **83.3%** | **2.17x** | $248 | **+3.5m** | **1h 23m** | `1B/1S` | 22 (8/8) | 0.04 E | `0xe33e9e47+GMGN_6505` | `0x83055f(4)` |

---

### 6.2 Cohort 2: Verified Axiom (`0x968999...` / `AXIOM_ROUTER_2`) Winners — 10 Wallets
These wallets execute on **Axiom Router 2 (`0x9689992f5b5c09447f15906d8d11214944488341`, selector `0x3e0f9c3c`)**, which is fully decoded by `mirror/src/axiom.rs`:

| # | Wallet | Mode | Age | 7d Green / Active | GMGN 7d Realized | 7d Ex-Best | GMGN 7d WR | Med ROI | Med Buy | Med Entry Delay | Med Hold | Clips (B/S) | 7d Toks (B/S) | Live ETH | Routers Used (`tx_to`) | Sync Peers (`<=15s`) |
|---:|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---|
| 1 | `0xd2d3c4d7aca7c6746b0e264207bc50d53527fe35` **[REF d2d3 (7/7d Swing)]** | `DUO_TRIO` | 12d | **6/6d** (100%) | **+$2,438** | +$1,608 | **60.0%** | **1.44x** | $499 | **+4.4d** | **2h 43m** | `2B/2S` | 28 (21/26) | 1.18 E | `Axiom_9689+UnivRouter_8876` | `0x2f3e32(3)` |
| 2 | `0x597f4c24e785c14b6159a046a95094845fe437c1` | `SOLO` | 43d | **6/6d** (100%) | **+$2,351** | +$544 | **70.4%** | **1.07x** | $371 | **+2h 38m** | **34m** | `1B/1S` | 40 (53/50) | 0.01 E | `Axiom_9689` | `—` |
| 3 | `0xa3e3376b2395d6e598dba44e3609310b0b6f90bc` | `PACK` | 42d | **4/4d** (100%) | **+$8,071** | +$2,567 | **58.8%** | **1.25x** | $635 | **+15m** | **4.9m** | `3B/2S` | 39 (43/36) | 4.36 E | `0x190b452d+Axiom_9689+GMGN_6505` | `—` |
| 4 | `0x565b120cfcc8d2ce8694b657fc55985379dcf1c7` | `PACK` | 42d | **4/4d** (100%) | **+$7,683** | +$2,524 | **62.5%** | **1.23x** | $641 | **+15m** | **4.9m** | `3B/2S` | 38 (43/36) | 4.26 E | `0x190b452d+Axiom_9689+GMGN_6505` | `—` |
| 5 | `0xc2aae8c8dd499828451e6fac921088ec16764e8c` | `SOLO` | 30d | **4/4d** (100%) | **+$2,762** | +$406 | **74.1%** | **1.50x** | $73 | **+3.5m** | **18s** | `1B/1S` | 35 (42/46) | 0.21 E | `Axiom_9689` | `—` |
| 6 | `0x2f51873428660ced1d440d956b60e4481e43a194` | `SOLO` | 30d | **4/4d** (100%) | **+$1,053** | +$286 | **62.5%** | **1.13x** | $96 | **+45m** | **11m** | `2B/2S` | 30 (47/52) | 1.08 E | `Axiom_9689` | `—` |
| 7 | `0xa14cff377244082d15850eff33a2c7bc584ef1d7` | `DUO_TRIO` | 30d | **3/3d** (100%) | **+$1,641** | +$695 | **62.5%** | **2.66x** | $156 | **+45m** | **43h 11m** | `1B/1S` | 13 (6/8) | 0.20 E | `Axiom_9689` | `0x720cba(2)` |
| 8 | `0xfe63af46b2b1ed710a6766d136a0337cc824ee77` | `SOLO` | 45d | **3/3d** (100%) | **+$1,355** | +$549 | **100.0%** | **2.50x** | $738 | **+45m** | **7.7m** | `3B/3S` | 10 (9/13) | 0.55 E | `Axiom_9689` | `—` |
| 9 | `0x457ede5cfe1a88a41f6b85646ed0a77f0bb6b39b` | `SOLO` | 30d | **3/3d** (100%) | **+$1,353** | +$109 | **66.7%** | **1.03x** | $200 | **+3.5m** | **6s** | `1B/1S` | 16 (9/9) | 1.00 E | `Axiom_9689` | `—` |
| 10 | `0x720cba4b6bdb4d95fd0d0f90fc6576d0f4d16c0b` | `PACK` | 40d | **3/3d** (100%) | **+$1,320** | +$877 | **83.3%** | **1.55x** | $241 | **+24s** | **3.8m** | `1B/1S` | 14 (13/13) | 0.00 E | `Axiom_9689` | `0xb088cf(3), 0x7503ca(2), 0xa14cff(2), 0xc77ed0(2)` |

---

### 6.3 Cohort 3: Fresh Wallet Rotations (`<= 15 Days` Old) — 9 Wallets
Experienced operators on Robinhood frequently rotate into fresh EOAs (`3d to 15d` old). Tracking these fresh wallets early captures their highest-conviction runs:

| # | Wallet | Mode | Age | 7d Green / Active | GMGN 7d Realized | 7d Ex-Best | GMGN 7d WR | Med ROI | Med Buy | Med Entry Delay | Med Hold | Clips (B/S) | 7d Toks (B/S) | Live ETH | Routers Used (`tx_to`) | Sync Peers (`<=15s`) |
|---:|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---|
| 1 | `0xd2d3c4d7aca7c6746b0e264207bc50d53527fe35` **[REF d2d3 (7/7d Swing)]** | `DUO_TRIO` | 12d | **6/6d** (100%) | **+$2,438** | +$1,608 | **60.0%** | **1.44x** | $499 | **+4.4d** | **2h 43m** | `2B/2S` | 28 (21/26) | 1.18 E | `Axiom_9689+UnivRouter_8876` | `0x2f3e32(3)` |
| 2 | `0x83055f3e7be4e289733bbc8c7bd42a6443177f07` **[REF 8305 (5d Fresh Swing)]** | `DUO_TRIO` | 5d | **3/3d** (100%) | **+$1,799** | +$1,323 | **75.0%** | **2.95x** | $363 | **+12m** | **36h 27m** | `1B/1S` | 25 (7/7) | 0.05 E | `GMGN_6505` | `0x32f854(4)` |
| 3 | `0x0cb2e10645d8fa9fd07d142cc66305dbc9e49e6c` | `PACK` | 13d | **6/7d** (86%) | **+$2,931** | +$2,243 | **87.0%** | **1.26x** | $246 | **+10h 59m** | **4h 53m** | `1B/1S` | 30 (41/33) | 0.21 E | `Bot_e91f+Router_f0b7` | `0x1dd2ab(3), 0x694f2e(3), 0xd008ce(3)` |
| 4 | `0x65ff1ca7c262a032ecfe7d5888ddbbea1d5d6fbb` | `SOLO` | 8d | **6/6d** (100%) | **+$1,451** | +$365 | **65.2%** | **1.13x** | $185 | **+3.4m** | **5.7m** | `1B/1S` | 57 (31/60) | 0.96 E | `GMGN_6505+Router_e9f8` | `—` |
| 5 | `0x8958fc53bfc536d9d4368c94242c0bec7c87d526` | `PACK` | 13d | **5/7d** (71%) | **+$2,938** | +$1,791 | **61.2%** | **1.17x** | $149 | **+6s** | **5.6m** | `1B/2S` | 76 (50/189) | 0.40 E | `0xfd1b271f+GMGN_6505+PonsCurve_Direct+UnivRouter_8876` | `0xd4492c(10), 0x2bb956(5), 0x194a98(4), 0x3a2482(3), 0x40cbef(3)` |
| 6 | `0x9773f65fe9540371308ba17e61ec327ea642a23e` | `DUO_TRIO` | 15d | **4/5d** (80%) | **+$2,007** | +$2,559 | **70.7%** | **1.10x** | $108 | **+1.5m** | **10m** | `1B/1S` | 68 (66/67) | 0.55 E | `0xe9f89a76+GMGN_6505` | `0x7ac08f(2), 0xb2977c(2)` |
| 7 | `0xe85f838e20b020290d511b25600ba714f4670aba` | `DUO_TRIO` | 4d | **4/4d** (100%) | **+$1,808** | +$1,645 | **66.7%** | **1.07x** | $246 | **+16m** | **14m** | `1B/1S` | 53 (77/68) | 1.30 E | `GMGN_6505` | `0x0fc735(3)` |
| 8 | `0xc2fa309ca20c1c8ff9fb3f084ac9759e4060ab4e` | `DUO_TRIO` | 15d | **3/3d** (100%) | **+$1,362** | +$528 | **100.0%** | **1.86x** | $235 | **+6s** | **21h 56m** | `1B/1S` | 25 (7/21) | 0.13 E | `GMGN_6505` | `0x54aca1(2), 0xb27635(2)` |
| 9 | `0x32f8544de85b4e9d874c7aeada9493359d43502b` | `DUO_TRIO` | 5d | **3/3d** (100%) | **+$1,288** | +$963 | **83.3%** | **2.17x** | $248 | **+3.5m** | **1h 23m** | `1B/1S` | 22 (8/8) | 0.04 E | `0xe33e9e47+GMGN_6505` | `0x83055f(4)` |

---

### 6.4 Cohort 4: Full 55-Wallet Master Table (All Verified Solo, Duo/Trio, Axiom, Multi-Router & Pack Winners)

| # | Wallet | Mode | Age | 7d Green / Active | GMGN 7d Realized | 7d Ex-Best | GMGN 7d WR | Med ROI | Med Buy | Med Entry Delay | Med Hold | Clips (B/S) | 7d Toks (B/S) | Live ETH | Routers Used (`tx_to`) | Sync Peers (`<=15s`) |
|---:|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---|
| 1 | `0xd2d3c4d7aca7c6746b0e264207bc50d53527fe35` **[REF d2d3 (7/7d Swing)]** | `DUO_TRIO` | 12d | **6/6d** (100%) | **+$2,438** | +$1,608 | **60.0%** | **1.44x** | $499 | **+4.4d** | **2h 43m** | `2B/2S` | 28 (21/26) | 1.18 E | `Axiom_9689+UnivRouter_8876` | `0x2f3e32(3)` |
| 2 | `0x83055f3e7be4e289733bbc8c7bd42a6443177f07` **[REF 8305 (5d Fresh Swing)]** | `DUO_TRIO` | 5d | **3/3d** (100%) | **+$1,799** | +$1,323 | **75.0%** | **2.95x** | $363 | **+12m** | **36h 27m** | `1B/1S` | 25 (7/7) | 0.05 E | `GMGN_6505` | `0x32f854(4)` |
| 3 | `0x9fcc4ecdcae33799fc92e16ade07f81687a49b7d` | `SOLO` | 36d | **7/7d** (100%) | **+$3,827** | +$3,292 | **68.2%** | **1.03x** | $686 | **+10.5d** | **43h 36m** | `5B/5S` | 211 (1105/1250) | 10.61 E | `Kyber_6131+Matcha_1ff3+Instant_caf6+UnivRouter_8876` | `—` |
| 4 | `0x597f4c24e785c14b6159a046a95094845fe437c1` | `SOLO` | 43d | **6/6d** (100%) | **+$2,351** | +$544 | **70.4%** | **1.07x** | $371 | **+2h 38m** | **34m** | `1B/1S` | 40 (53/50) | 0.01 E | `Axiom_9689` | `—` |
| 5 | `0x76c6c55146e7fe3f1e8bfe54f4c1761dd624e6f1` | `SOLO` | 45d | **5/6d** (83%) | **+$3,484** | +$552 | **65.4%** | **1.09x** | $1,263 | **+22.5d** | **46h 1m** | `2B/2S` | 60 (43/63) | 1.18 E | `UnivRouter_8876` | `—` |
| 6 | `0xcba5625d2343a4ad62dca2c7ce1ec5c0056f5c31` | `DUO_TRIO` | 39d | **5/5d** (100%) | **+$1,382** | +$680 | **100.0%** | **1.47x** | $506 | **+14.3d** | **1h 20m** | `1B/2S` | 14 (17/16) | 0.06 E | `0x81da6bcd` | `0x08567a(7), 0x577954(6)` |
| 7 | `0xc8b9f07c5526077cab8b47168feef9a79535f9c4` | `DUO_TRIO` | 29d | **5/5d** (100%) | **+$1,346** | +$1,066 | **77.8%** | **1.53x** | $246 | **+20m** | **1h 36m** | `1B/1S` | 31 (13/14) | 1.19 E | `GMGN_6505` | `0x841b80(2), 0xf949bf(2)` |
| 8 | `0xf4ec3efee9aa547f5beee414b39e0e4c4e8827be` | `SOLO` | 44d | **5/6d** (83%) | **+$1,125** | +$806 | **62.5%** | **1.31x** | $578 | **+4.3d** | **22m** | `1B/1S` | 29 (28/28) | 1.01 E | `Bot_e91f` | `—` |
| 9 | `0x46eba4115c3bcda4ba332f5ba5245491896b665b` | `DUO_TRIO` | 45d | **5/5d** (100%) | **+$1,017** | +$651 | **88.9%** | **1.36x** | $295 | **+2.7d** | **21m** | `2B/1S` | 22 (24/15) | 0.01 E | `Router_b33d+Router_f0b7` | `0x626143(8), 0x154a99(6)` |
| 10 | `0x87b9e3ec5cfd29d5401cc642edb81104245518fd` | `SOLO` | 30d | **4/6d** (67%) | **+$3,436** | +$327 | **70.6%** | **1.11x** | $254 | **+2.3d** | **12h 8m** | `2B/1S` | 26 (53/43) | 0.13 E | `0xe492912f` | `—` |
| 11 | `0x6e2145cbee4b23aaad48b4bed00c2eae4b14a7bc` | `SOLO` | 39d | **4/5d** (80%) | **+$2,601** | +$177 | **60.0%** | **1.11x** | $1,353 | **+13h 50m** | **47h 24m** | `16B/6S` | 50 (210/71) | 1.53 E | `GMGN_6505` | `—` |
| 12 | `0x732975c85e6802e9d632acae1c55275ab7a60017` | `SOLO` | 29d | **4/4d** (100%) | **+$2,369** | +$808 | **75.0%** | **2.03x** | $241 | **+7h 34m** | **7h 55m** | `1B/1S` | 16 (8/11) | 1.22 E | `GMGN_6505` | `—` |
| 13 | `0x016b6f30f131658fbab06a2f8cb8640bc9ec3573` | `DUO_TRIO` | 29d | **4/4d** (100%) | **+$2,008** | +$1,839 | **100.0%** | **1.99x** | $250 | **+15h 44m** | **3h 8m** | `2B/1S` | 16 (10/7) | 1.17 E | `GMGN_6505` | `0x841b80(2)` |
| 14 | `0x80355d3acb6f9037aa41c4c76b0cd399138b3757` | `DUO_TRIO` | 29d | **4/4d** (100%) | **+$2,008** | +$618 | **100.0%** | **3.12x** | $246 | **+24h 35m** | **3h 36m** | `1B/2S` | 10 (6/6) | 1.16 E | `GMGN_6505` | `0x841b80(2)` |
| 15 | `0x50fce693aebb77ce7dfa06352ae2b0860ddb4785` | `SOLO` | 45d | **4/5d** (80%) | **+$1,781** | +$791 | **66.7%** | **1.06x** | $148 | **+10h 10m** | **37h 3m** | `1B/1S` | 23 (17/13) | 0.61 E | `Router_b33d+Router_f0b7` | `—` |
| 16 | `0xfc32318655870d94e1c1e52219d38788f554ac75` | `SOLO` | 29d | **4/4d** (100%) | **+$1,668** | +$1,491 | **100.0%** | **3.29x** | $248 | **+21h 32m** | **6h 38m** | `2B/2S` | 12 (6/11) | 1.03 E | `GMGN_6505` | `—` |
| 17 | `0xf949bf0c3ba3166d56af0ff13ddb8736286b5848` | `DUO_TRIO` | 29d | **4/5d** (80%) | **+$1,220** | +$1,324 | **75.0%** | **1.75x** | $297 | **+9h 50m** | **5h 18m** | `2B/1S` | 23 (16/9) | 0.70 E | `GMGN_6505` | `0xc8b9f0(2)` |
| 18 | `0xb2977c20298e016cc34aa3b9406c81e02daa4057` | `PACK` | 45d | **7/7d** (100%) | **+$4,419** | +$3,320 | **67.3%** | **1.12x** | $144 | **+54s** | **6.6m** | `1B/1S` | 202 (119/145) | 0.65 E | `0xe9f89a76+GMGN_6505` | `0x7ac08f(94), 0x7872e4(15), 0xaea286(14), 0x694f2e(7), 0x9773f6(2)` |
| 19 | `0x7ac08f3916eba322972e2d460231553a68847250` | `PACK` | 45d | **7/7d** (100%) | **+$4,056** | +$2,847 | **65.5%** | **1.11x** | $148 | **+54s** | **5.8m** | `1B/1S` | 202 (119/149) | 0.60 E | `0xe9f89a76+GMGN_6505` | `0xb2977c(94), 0x7872e4(15), 0xaea286(14), 0x694f2e(7), 0x9773f6(2)` |
| 20 | `0x9be267ee30f1199c882b599c67bd6fa5d81f33f5` | `PACK` | 31d | **7/7d** (100%) | **+$2,001** | +$1,621 | **73.6%** | **1.07x** | $133 | **+1.0m** | **5.3m** | `1B/1S` | 88 (83/107) | 0.49 E | `0x190b452d+0xe9f89a76` | `0x64f16b(60), 0x7872e4(5), 0x694f2e(2), 0x8958fc(2)` |
| 21 | `0x64f16b59d95525cc086d38a16f95d0367088ead9` | `PACK` | 24d | **7/7d** (100%) | **+$1,899** | +$2,006 | **78.1%** | **1.09x** | $113 | **+1.0m** | **5.3m** | `1B/1S` | 87 (83/108) | 0.48 E | `0x190b452d+0xe9f89a76` | `0x9be267(60), 0x7872e4(5), 0x694f2e(2), 0x8958fc(2)` |
| 22 | `0xc0e8215431a43d6bfd8cd90a32f2114d570a23fe` | `PACK` | 45d | **6/6d** (100%) | **+$15,301** | +$2,081 | **100.0%** | **2.17x** | $269 | **+36s** | **9.4m** | `1B/1S` | 12 (16/12) | 0.00 E | `0xd6d35b56` | `—` |
| 23 | `0x0cb2e10645d8fa9fd07d142cc66305dbc9e49e6c` | `PACK` | 13d | **6/7d** (86%) | **+$2,931** | +$2,243 | **87.0%** | **1.26x** | $246 | **+10h 59m** | **4h 53m** | `1B/1S` | 30 (41/33) | 0.21 E | `Bot_e91f+Router_f0b7` | `0x1dd2ab(3), 0x694f2e(3), 0xd008ce(3)` |
| 24 | `0x65ff1ca7c262a032ecfe7d5888ddbbea1d5d6fbb` | `SOLO` | 8d | **6/6d** (100%) | **+$1,451** | +$365 | **65.2%** | **1.13x** | $185 | **+3.4m** | **5.7m** | `1B/1S` | 57 (31/60) | 0.96 E | `GMGN_6505+Router_e9f8` | `—` |
| 25 | `0x00ed29085d1bc49245e32c155af853dc531078a2` | `PACK` | 45d | **5/5d** (100%) | **+$11,901** | +$847 | **68.6%** | **1.41x** | $410 | **+2.6m** | **16m** | `1B/1S` | 68 (53/64) | 6.31 E | `GMGN_6505` | `0x660e95(10), 0xbaf84d(9), 0x217464(6), 0x694f2e(2)` |
| 26 | `0x5acd5f40680de848153e7fe32c11108e99c75781` | `PACK` | 45d | **5/6d** (83%) | **+$8,992** | +$993 | **83.3%** | **2.24x** | $298 | **+42s** | **17m** | `1B/1S` | 9 (14/9) | 0.00 E | `0xd6d35b56` | `—` |
| 27 | `0x0fc735ce54de29d20aedef289e9f0c1551de2608` | `SOLO` | 45d | **5/8d** (62%) | **+$8,920** | +$2,266 | **85.7%** | **1.14x** | $246 | **+18m** | **4.0m** | `1B/1S` | 118 (730/134) | 3.22 E | `GMGN_6505` | `—` |
| 28 | `0xcf21d644071690591645e8c8a5d9c60f36584661` | `PACK` | 45d | **5/6d** (83%) | **+$7,927** | +$830 | **85.7%** | **1.92x** | $228 | **+48s** | **6.1m** | `1B/1S` | 11 (12/7) | 0.00 E | `0xd6d35b56` | `—` |
| 29 | `0x0ec2c400b9db045bab16996cd25d64a05be48752` | `PACK` | 45d | **5/5d** (100%) | **+$6,738** | +$3,111 | **76.9%** | **2.28x** | $420 | **+22m** | **22m** | `1B/5S` | 41 (17/40) | 4.58 E | `GMGN_6505` | `0x165b8a(6), 0x6552b4(6), 0x2647c6(2), 0x54901f(2), 0xd57b51(2)` |
| 30 | `0x165b8ac3dbc3221c9fc07359ab7ff9cefcaf0b1d` | `PACK` | 45d | **5/5d** (100%) | **+$4,650** | +$1,994 | **61.5%** | **1.84x** | $420 | **+22m** | **22m** | `1B/5S` | 38 (17/42) | 3.61 E | `0x190b452d+GMGN_6505` | `0x0ec2c4(6), 0x6552b4(6), 0x2647c6(2), 0x54901f(2), 0xd57b51(2)` |
| 31 | `0x6552b4906fdf73ec7f395a319d87fff6e65b775e` | `PACK` | 45d | **5/5d** (100%) | **+$4,408** | +$2,460 | **76.9%** | **2.06x** | $420 | **+22m** | **22m** | `1B/5S` | 37 (17/40) | 3.38 E | `GMGN_6505` | `0x0ec2c4(6), 0x165b8a(6), 0x2647c6(2), 0x54901f(2), 0xd57b51(2)` |
| 32 | `0x8958fc53bfc536d9d4368c94242c0bec7c87d526` | `PACK` | 13d | **5/7d** (71%) | **+$2,938** | +$1,791 | **61.2%** | **1.17x** | $149 | **+6s** | **5.6m** | `1B/2S` | 76 (50/189) | 0.40 E | `0xfd1b271f+GMGN_6505+PonsCurve_Direct+UnivRouter_8876` | `0xd4492c(10), 0x2bb956(5), 0x194a98(4), 0x3a2482(3), 0x40cbef(3)` |
| 33 | `0xd46547542b6ce6fa5113fbae928c15a4a6496045` | `PACK` | 30d | **5/5d** (100%) | **+$2,792** | +$14,905 | **100.0%** | **1.25x** | $1,694 | **+0s** | **10h 16m** | `2B/4S` | 5 (16/7) | 0.00 E | `Instant_caf6` | `—` |
| 34 | `0x2e5626bd438dfa7cbc7071914f070e9c2eda75ab` | `PACK` | 45d | **5/7d** (71%) | **+$2,622** | +$699 | **61.1%** | **1.08x** | $369 | **+1.2m** | **4.4m** | `1B/1S` | 33 (22/17) | 0.22 E | `0xb1000000+Bot_e91f` | `—` |
| 35 | `0x60acca94f0e3df771e28798d09045b3a1d438347` | `SOLO` | 28d | **5/6d** (83%) | **+$2,587** | +$1,593 | **69.6%** | **1.12x** | $152 | **+1.3m** | **12m** | `1B/1S` | 66 (39/66) | 0.66 E | `0xe9f89a76+GMGN_6505` | `—` |
| 36 | `0xa8603745beb925370089ec2af4e220d239b17466` | `DUO_TRIO` | 45d | **5/7d** (71%) | **+$1,222** | +$219 | **64.2%** | **1.07x** | $131 | **+2.8m** | **13m** | `1B/1S` | 78 (67/64) | 0.67 E | `GMGN_6505` | `0x3d31b1(8)` |
| 37 | `0x841b80c99b36f7dc72db20df9379e5a71fe4b1e0` | `PACK` | 29d | **5/5d** (100%) | **+$1,142** | +$1,185 | **83.3%** | **1.63x** | $250 | **+24h 35m** | **2h 37m** | `2B/2S` | 22 (14/10) | 1.13 E | `GMGN_6505` | `0x016b6f(2), 0x80355d(2), 0xc8b9f0(2)` |
| 38 | `0xa3e3376b2395d6e598dba44e3609310b0b6f90bc` | `PACK` | 42d | **4/4d** (100%) | **+$8,071** | +$2,567 | **58.8%** | **1.25x** | $635 | **+15m** | **4.9m** | `3B/2S` | 39 (43/36) | 4.36 E | `0x190b452d+Axiom_9689+GMGN_6505` | `—` |
| 39 | `0x565b120cfcc8d2ce8694b657fc55985379dcf1c7` | `PACK` | 42d | **4/4d** (100%) | **+$7,683** | +$2,524 | **62.5%** | **1.23x** | $641 | **+15m** | **4.9m** | `3B/2S` | 38 (43/36) | 4.26 E | `0x190b452d+Axiom_9689+GMGN_6505` | `—` |
| 40 | `0xc2aae8c8dd499828451e6fac921088ec16764e8c` | `SOLO` | 30d | **4/4d** (100%) | **+$2,762** | +$406 | **74.1%** | **1.50x** | $73 | **+3.5m** | **18s** | `1B/1S` | 35 (42/46) | 0.21 E | `Axiom_9689` | `—` |
| 41 | `0x9773f65fe9540371308ba17e61ec327ea642a23e` | `DUO_TRIO` | 15d | **4/5d** (80%) | **+$2,007** | +$2,559 | **70.7%** | **1.10x** | $108 | **+1.5m** | **10m** | `1B/1S` | 68 (66/67) | 0.55 E | `0xe9f89a76+GMGN_6505` | `0x7ac08f(2), 0xb2977c(2)` |
| 42 | `0xe85f838e20b020290d511b25600ba714f4670aba` | `DUO_TRIO` | 4d | **4/4d** (100%) | **+$1,808** | +$1,645 | **66.7%** | **1.07x** | $246 | **+16m** | **14m** | `1B/1S` | 53 (77/68) | 1.30 E | `GMGN_6505` | `0x0fc735(3)` |
| 43 | `0x9250780d9c0393e5cfff2b5e8ac6aec689895a56` | `PACK` | 24d | **4/4d** (100%) | **+$1,156** | +$296 | **87.5%** | **2.13x** | $85 | **+48s** | **35m** | `1B/1S` | 34 (11/9) | 1.40 E | `GMGN_6505` | `—` |
| 44 | `0x2f51873428660ced1d440d956b60e4481e43a194` | `SOLO` | 30d | **4/4d** (100%) | **+$1,053** | +$286 | **62.5%** | **1.13x** | $96 | **+45m** | **11m** | `2B/2S` | 30 (47/52) | 1.08 E | `Axiom_9689` | `—` |
| 45 | `0x0263f8bcdf82eed5ac047d828f4163238ae8b754` | `SOLO` | 29d | **3/4d** (75%) | **+$2,672** | +$662 | **70.0%** | **1.31x** | $495 | **+2.7d** | **10h 47m** | `2B/1S` | 32 (22/22) | 2.07 E | `GMGN_6505` | `—` |
| 46 | `0x1d84d4070ca111abfa12470097a9a193a113d7fe` | `SOLO` | 18d | **3/4d** (75%) | **+$2,561** | +$850 | **72.7%** | **1.18x** | $248 | **+7.5d** | **1h 4m** | `1B/1S` | 19 (61/32) | 0.89 E | `Router_b33d+Router_f0b7` | `—` |
| 47 | `0xda097b8b224fec44302f9126583276bcabf00d52` | `PACK` | 30d | **3/3d** (100%) | **+$1,767** | +$1,557 | **61.9%** | **1.25x** | $517 | **+0s** | **9.2m** | `3B/3S` | 49 (38/37) | 1.16 E | `GMGN_6505` | `—` |
| 48 | `0xdc9f80112d431e30df3063b107a1e490f04c8ec7` | `SOLO` | 30d | **3/3d** (100%) | **+$1,736** | +$294 | **60.0%** | **1.42x** | $369 | **+20m** | **51m** | `1B/3S` | 18 (11/22) | 1.17 E | `GMGN_6505` | `—` |
| 49 | `0xa14cff377244082d15850eff33a2c7bc584ef1d7` | `DUO_TRIO` | 30d | **3/3d** (100%) | **+$1,641** | +$695 | **62.5%** | **2.66x** | $156 | **+45m** | **43h 11m** | `1B/1S` | 13 (6/8) | 0.20 E | `Axiom_9689` | `0x720cba(2)` |
| 50 | `0xc2fa309ca20c1c8ff9fb3f084ac9759e4060ab4e` | `DUO_TRIO` | 15d | **3/3d** (100%) | **+$1,362** | +$528 | **100.0%** | **1.86x** | $235 | **+6s** | **21h 56m** | `1B/1S` | 25 (7/21) | 0.13 E | `GMGN_6505` | `0x54aca1(2), 0xb27635(2)` |
| 51 | `0xfe63af46b2b1ed710a6766d136a0337cc824ee77` | `SOLO` | 45d | **3/3d** (100%) | **+$1,355** | +$549 | **100.0%** | **2.50x** | $738 | **+45m** | **7.7m** | `3B/3S` | 10 (9/13) | 0.55 E | `Axiom_9689` | `—` |
| 52 | `0x457ede5cfe1a88a41f6b85646ed0a77f0bb6b39b` | `SOLO` | 30d | **3/3d** (100%) | **+$1,353** | +$109 | **66.7%** | **1.03x** | $200 | **+3.5m** | **6s** | `1B/1S` | 16 (9/9) | 1.00 E | `Axiom_9689` | `—` |
| 53 | `0x720cba4b6bdb4d95fd0d0f90fc6576d0f4d16c0b` | `PACK` | 40d | **3/3d** (100%) | **+$1,320** | +$877 | **83.3%** | **1.55x** | $241 | **+24s** | **3.8m** | `1B/1S` | 14 (13/13) | 0.00 E | `Axiom_9689` | `0xb088cf(3), 0x7503ca(2), 0xa14cff(2), 0xc77ed0(2)` |
| 54 | `0x32f8544de85b4e9d874c7aeada9493359d43502b` | `DUO_TRIO` | 5d | **3/3d** (100%) | **+$1,288** | +$963 | **83.3%** | **2.17x** | $248 | **+3.5m** | **1h 23m** | `1B/1S` | 22 (8/8) | 0.04 E | `0xe33e9e47+GMGN_6505` | `0x83055f(4)` |
| 55 | `0x3a2a63d6bf9123e1994e27c9a05dd44c9aa8702b` | `SOLO` | 45d | **3/3d** (100%) | **+$1,024** | +$433 | **60.0%** | **1.56x** | $496 | **+16m** | **7.0m** | `1B/1S` | 8 (5/5) | 2.36 E | `Router_f0b7` | `—` |

---

## 7. Reproducible Runbook (How to Refresh This Watchlist Anytime)

### Step 1: Execute the Dune SQL Queries
Run any of the 7d SQL queries (`dune_rh_swing_twins_7d.sql`, `dune_rh_copyable_7d_broad.sql`, or `dune_rh_all_routers_7d.sql`) against the Dune API:
```bash
python3 - << 'PY'
import json, os, time, urllib.request
from pathlib import Path

api_key = os.environ["DUNE_API_KEY"]

for name in ["dune_rh_copyable_7d_broad", "dune_rh_all_routers_7d", "dune_rh_swing_twins_7d"]:
    sql = Path(f"research/dune/{name}.sql").read_text()
    req = urllib.request.Request(
        "https://api.dune.com/api/v1/sql/execute",
        data=json.dumps({"sql": sql, "performance": "medium"}).encode(),
        headers={"X-DUNE-API-KEY": api_key, "Content-Type": "application/json"},
        method="POST",
    )
    eid = json.loads(urllib.request.urlopen(req).read())["execution_id"]
    print(f"{name} execution_id: {eid}")
    while True:
        time.sleep(3)
        r = json.loads(urllib.request.urlopen(
            urllib.request.Request(f"https://api.dune.com/api/v1/execution/{eid}/results", headers={"X-DUNE-API-KEY": api_key})
        ).read())
        if r.get("state") == "QUERY_STATE_COMPLETED":
            rows = r["result"]["rows"]
            Path(f"research/dune/out/{name}.json").write_text(json.dumps(rows, indent=2))
            print(f"{name} -> {len(rows)} rows saved")
            break
        elif r.get("state") in ("QUERY_STATE_FAILED", "QUERY_STATE_CANCELLED"):
            raise RuntimeError(r)
PY
```

### Step 2: Cross-Verify Candidates Against GMGN 7d Ground Truth
> **Rate-Limit Note:** Space `gmgn-cli` calls by `1.5s–2.0s` (with exponential backoff on HTTP 429) because `gmgn-cli` queries `/v1/user/wallet_stats` per wallet.
```bash
gmgn-cli portfolio stats --chain robinhood --period 7d --wallet <wallet_address>
```

### Step 3: Rebuild the Interactive HTML & JSON Watchlist
```bash
python3 research/rh-consistent/build.py
```
Outputs:
- `research/rh-consistent/wallets_rh_consistent.html`
- `research/rh-consistent/wallets_rh_consistent.json`
