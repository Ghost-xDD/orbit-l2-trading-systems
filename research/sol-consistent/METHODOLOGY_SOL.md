# Solana 7-Day Copy-Tradeable Low-Cap & Swing Winners Methodology

**Date:** October 19, 2026  
**Pipeline Artifacts:**
- **Single-Scan Dune 7d Solana SQL Query:** `research/dune/dune_sol_copyable_7d.sql` (`WHERE mode IN ('SOLO', 'LOOSE')`)
- **Live 7d Dune + GMGN Verification Puller:** `research/sol-consistent/pull_sol_7d.py`
- **Multi-Token & Zero-Pack Independence Builder:** `research/sol-consistent/build_sol_7d.py`
- **Interactive HTML Watchlist (`11` Verified Independent Wallets: `8` Live-Funded `QUALIFIED` + `3` `SWEPT_SOL_WATCHLIST`):** `research/sol-consistent/wallets_sol_copyable_7d.html`
- **Machine-Readable Dataset (`11` Verified Independent Wallets):** `research/sol-consistent/wallets_sol_copyable_7d.json`

---

## 1. Executive Summary: Hybrid Dune + Zero-Credit GMGN Discovery & Buy-Independence Audit

Finding genuinely copy-tradeable Solana wallets over a 7-day window requires solving three distinct failure modes that break naive leaderboards:
1. **3-Second Bonding-Curve Scalpers & Self-Pumpers:** Wallets that buy a `$15k` FDV curve, move the price `+20%` with their own clip, and dump `98%` of their bag within `10–90 seconds` into copy-traders while leaving a `2%` dust bag open for hours to fake a long `last_sell - first_buy` hold.
2. **Unfiltered Non-Legit Token Losses:** SQL queries that filter out low-volume or non-legit tokens *before* counting wallet losses make reckless 30-loss gamble bots look like `8W/1L` (`88.9%` WR) sharps when verified on GMGN.
3. **Staggered CEX-Funded Sybil Packs (`KURP` / `KnightDog` / `WAITIE` / `UNPLUG`):** A 51-wallet Kucoin / MEXC / Bitget / Gate.io cluster spaces its buys `2–90 minutes` apart across the exact same 35 pump tokens (`KURP`, `KnightDog`, `WAITIE`, `PLUS1`, `REPE`, `REPTILE`, `Biscuit`, `Marie`, `UNPLUG`, `EUROMIND`, `WIZCAT`, `FEDLIENS`, `123456`, `MGUY`, etc.). Narrow `15s` or `60s` co-buy windows misclassify the stragglers as `SOLO`.

Our updated pipeline eliminates all three failure modes while keeping Dune usage to a single scan:

---

## 2. Full-Book Episode Accounting & The 5 Low-Cap Anti-Dump Gates (`dune_sol_copyable_7d.sql`)

In `research/dune/dune_sol_copyable_7d.sql`, we scan `dex_solana.trades` **once** over 7 days and enforce:

1. **Full-Book Episode Loss Accounting (Zero Hidden Rugs):**
   - `wallet_prefilter` caps total 7d activity (`all_toks_7d BETWEEN 6 AND 42`, `total_buys_7d <= 160`) before token filtering.
   - `episodes` includes **every token the wallet bought in 7d** (not just `legit_mints`), so rugs and dead bags on non-legit tokens are counted in `n_losses`, `n_severe_losses`, `n_dead`, and the win-rate denominator (`wr = n_wins / n_resolved`).
   - Requires `legit_tok_share >= 0.75`, `med_mint_traders >= 140`, and `med_mint_active_hours >= 3` (blocking 20-minute sybil pump-and-dump tokens).
2. **Gate 1 — First-Sell Hold Duration (`med_first_sell_hold_s >= 120s` / `2m`):**
   - Measures `first_sell_ts - first_buy_ts` (not `last_sell_ts`), requiring median first-sell hold `>= 2 minutes`, `share_first_sell_under_120s <= 30%`, and `share_under_60s <= 20%`.
3. **Gate 2 — Winning Hold Duration (`med_win_hold_s >= 240s`) & Overall Hold (`>= 240s`):**
   - Both Dune median hold and live GMGN 7d `avg_holding_period` must be `>= 4–5 minutes`.
4. **Gate 3 — Return Multiple Cushion (`med_roi_x >= 1.10x`, `p75_roi_x >= 1.22x`):**
   - Ensures copy-traders entering `1–2 blocks` later still capture positive expectancy after priority fees and Jito tips.
5. **Gate 4 — Bonding-Curve Price-Impact Cap (`med_lowcap_fdv_impact <= 2.5%` on `<$45k` FDV):**
   - Blocks self-pumpers whose own buy order moves the bonding curve.
6. **Gate 5 — Non-Block-0 Post-Launch Entry Delay (`med_entry_after_launch_s >= 45s`):**
   - Blocks creator bundlers and block-0 launch snipers.

---

## 3. Zero-Credit GMGN Expansion & Pairwise Buy-History Independence Audit

To maximize candidate coverage at **zero Dune credit cost**, we combined:
- **Dune 7d Single-Scan Candidates** (`dune_7d_solo_v2.json` + `dune_7d_candidates_v3.json`),
- **GMGN Smart-Money, Signal, Trenches, and Organic Trending Token Top Traders** (`22` non-wash-traded organic tokens with `>= 180–250` holders and `$18k–$25k+` liquidity), and
- **Birdeye 7d Wallet Summary Cache** (`research/birdeye-GPMa/wallet_summary_7d.json`),

screening **3,005 unique Solana wallets** in 100-wallet batches via `gmgn-cli portfolio profits --chain sol --period 7d`, verifying **311 wallets** via `gmgn-cli portfolio stats --chain sol --period 7d`, and pulling **84 full 100-buy activity histories** (`gmgn_buys_7d.json`).

### Forensic Rejection of the 51-Wallet Kucoin / MEXC / Bitget Staggered Pack

Across the 84 audited buy histories in `gmgn_buys_7d.json`, we defined `pack_mints` as any token mint bought by **`>= 4` audited wallets within a 2-hour window**. This identified **35 synchronized pack tokens**, led by:
- `KURP` (`xpobox1HU5...` — bought by **44** audited wallets)
- `KnightDog` (`ocjMSsFzMf...` — **38** wallets)
- `WAITIE` (`kpw3mRFBxz...` — **37** wallets)
- `PLUS1` (`F4dfnxRpH4...` — **35** wallets)
- `REPE` (`Z6V4cNsmXS...` — **32** wallets)
- `REPTILE` (`1323pwZSJG...` — **30** wallets)
- `Biscuit` (`138F7a7dxd...` — **29** wallets)
- `UNPLUG` (`NBaZPSMgpz...` / `Hv9QigiPfZ...` — **26** wallets)
- `Marie` (`zYVTftiKKa...` — **26** wallets)
- `EUROMIND` (`KDqKrzV9aS...` — **24** wallets)

Any wallet with `pack_mints_hit >= 1`, `max_shared_mints_with_any_peer >= 3`, or `synced_120s_peers >= 1` is **strictly rejected**. Furthermore, to prevent 1–2 token DCA bundlers (e.g., `2sQkK4Ag...` buying `FTR` 16 times or `Do3jKBiX...` only buying 2 tokens), we require **`distinct_bought_mints >= 3`** in `gmgn_buys_7d.json`.

---

## 4. Dual-Track Qualifying Cohort (`FRESH_SHARP` + `CONSISTENT_7D` + `SWEPT_SOL_WATCHLIST`)

### Primary Cohort (`QUALIFIED` — Live Funded `>= 1.0 SOL`, `0` Pack Mints, `>= 3` Bought Mints)

- **Track A — `FRESH_SHARP` (`4` Wallets):** Newly active or selective sharps (`5–9` tokens traded in 7d, `0–2` losses, `0` severe rugs, `60.0%–100.0%` WR, `+$1,254 – +$6,530` 7d realized profit, `+38.7% – +311.6%` ROI, `19.5 – 699.7 SOL` live balance).
- **Track B — `CONSISTENT_7D` (`4` Wallets):** Multi-token 7d grinders (`11–30` tokens traded in 7d, `2–4` losses, `0–1` severe rugs, `58.3%–77.8%` WR, `+$1,223 – +$14,564` 7d realized profit, `+28.8% – +84.5%` ROI, `5.7 – 129.7 SOL` live balance).

### Secondary Watchlist (`SWEPT_SOL_WATCHLIST` — `3` Wallets)

Ultra-clean, multi-token independent winners (`8–19` tokens, `62.5%–75.0%` WR, `+$3,540 – +$27,266` 7d realized profit, `0` pack mints) that recently swept their SOL balance to `0.00 SOL` and should be monitored for re-funding alerts.

| # | Wallet | Track | 7d Tokens (`W/L`, Rugs) | GMGN 7d WR | 7d Realized PnL | 7d ROI | Avg Hold | Med Buy (`B/S`) | Bought Mints (`MaxShared`) | Live SOL | Sample Traded Tokens |
| :-: | :--- | :--- | :---: | --: | --: | --: | --: | --: | :---: | --: | :--- |
| 1 | `GPfiRvak6DPs5c6bXdDf9MfX8YvCkcromSMx5CZC5jDR` | `FRESH_SHARP` | `5` (`5W/0L`, `0` rug) | `100.0%` | `+$5,337` | `+311.6%` | `9h 25m` | `$101` (`23B/47S`) | `3` (`maxSh=1`) | `62.85 SOL` | `Mimi, PIERRE` |
| 2 | `D4BrAUCcJz9ekWiHzN8gfMvNQu5kJgmw9kuK3xdJrxP7` | `FRESH_SHARP` | `6` (`5W/1L`, `0` rug) | `75.0%` | `+$5,849` | `+38.7%` | `2.3d` | `$76` (`21B/17S`) | `4` (`maxSh=0`) | `111.60 SOL` | `Dacity, TTWO, AudaCity, CYBERLEEK` |
| 3 | `9DVyABxNF52RvCZVsPNybae6UQSboVVi85yGP7JrmcGo` | `FRESH_SHARP` | `9` (`8W/1L`, `0` rug) | `66.7%` | `+$6,530` | `+111.3%` | `2.8d` | `$225` (`7B/9S`) | `4` (`maxSh=1`) | `699.71 SOL` | `WILDCAT, WLD, FTR, SHINJUKU` |
| 4 | `J8VVFyTVDgqozijuwN2kNR9ECVQrW146FbtozmZtpJFe` | `FRESH_SHARP` | `5` (`3W/2L`, `0` rug) | `60.0%` (Dune `80%`) | `+$1,254` | `+177.0%` | `12h 9m` | `$103` (`7B/23S`) | `31` (`maxSh=2`) | `19.52 SOL` | `FAG, Fartdoge, あずま, DOWNTOWN, DICKBUTTIFIER` |
| 5 | `DVT9L7Z4DtHWCn4JShSGbiUD4nb1scuT76speJwh178E` | `CONSISTENT_7D` | `14` (`12W/2L`, `0` rug) | `77.8%` (Dune `87.5%`) | `+$2,758` | `+63.2%` | `4.6d` | `$101` (`58B/26S`) | `5` (`maxSh=1`) | `38.50 SOL` | `PIERRE, HelloWorld, RIOTTER, Pingus, HUGO` |
| 6 | `EEVor9EYBtBNsmszJnuqrT9mpohyox72aA1K8gozkevn` | `CONSISTENT_7D` | `11` (`8W/3L`, `0` rug) | `70.0%` (Dune `80%`) | `+$1,223` | `+84.5%` | `4h 24m` | `$51` (`27B/24S`) | `9` (`maxSh=2`) | `5.73 SOL` | `MARKETS, AgenH, AgenC, AURORA, Cellules` |
| 7 | `5nfHyFA3pfTDGXhh1hknm82zSCVwUooGPn57pX8NqEnM` | `CONSISTENT_7D` | `15` (`11W/4L`, `0` rug) | `61.5%` | `+$2,742` | `+28.8%` | `1h 44m` | `$181` (`26B/59S`) | `8` (`maxSh=2`) | `37.86 SOL` | `monkboard, onboard, HAWK, onboardinu, PUMP` |
| 8 | `4ELJiHdoF4jUdDyabEzPDAAqydfHUS9WyrDUVsv7MTMU` | `CONSISTENT_7D` | `30` (`26W/4L`, `1` rug) | `58.3%` | `+$14,564` | `+62.7%` | `28h 7m` | `$882` (`31B/26S`) | `16` (`maxSh=1`) | `129.68 SOL` | `XBT, LUKE, XMR, bananaguy, Macrojak` |
| 9 | `9wuakq7EDKysNCgj1E3RpT5sYstYtJ26KQWqBskv4XZr` | `SWEPT_SOL_WATCHLIST` | `8` (`7W/1L`, `0` rug) | `75.0%` | `+$7,301` | `+60.7%` | `2.8d` | `$522` (`27B/25S`) | `4` (`maxSh=2`) | `0.00 SOL` | `Gato, PUMP, onboard, Normie` |
| 10 | `DGW2NH9FM36Kq6jypj3fgv9tnqaa5WVU4e2eBxHxhsxt` | `SWEPT_SOL_WATCHLIST` | `13` (`10W/3L`, `0` rug) | `62.5%` | `+$27,266` | `+122.9%` | `3.9d` | `$175` (`35B/24S`) | `6` (`maxSh=2`) | `0.00 SOL` | `Perro, Gato, PUMP, Pingus, HeyGrok` |
| 11 | `8RxJr9p6oZVXiv9f4R8jQgjeJimhHAZqi8mSJXdzLxm9` | `SWEPT_SOL_WATCHLIST` | `19` (`14W/5L`, `1` rug) | `72.2%` | `+$3,540` | `+70.1%` | `1h 4m` | `$205` (`26B/21S`) | `11` (`maxSh=2`) | `0.00 SOL` | `RGPU, BLINDSPOT, MCP, GRAVI, HYPER` |
