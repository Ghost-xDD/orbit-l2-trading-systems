-- dune_rh_grinders_v3.sql — Robinhood, 60d. Tx-netted, integrity-gated,
-- token-first grinder generator. One run validates AND generates.
--
-- WHY THIS EXISTS (2026-09-11, dune_rh_quote_probe.csv):
-- Every prior query classified individual legs as buy/sell/swap against
-- three quotes and dropped txs that contained a memecoin->memecoin hop.
-- That produced four GMGN inversions (Dune 0.83-0.95, GMGN 0.10-0.28)
-- with three distinct causes, all visible in leg composition:
--   1. Off-DEX acquisition. 0xee92 sells 3x more than it buys; 0x652c
--      barely buys. Tokens arrive via launchpad/transfer, invisible to
--      dex.trades. A dust buy + real sell books as a 60x win.
--   2. Arb / MM bots. 0x4b82: 7k USDG<->WETH legs, 8k PONS legs both ways.
--   3. Multi-hop through stock tokens. gold 2a16 routes 92% of txs via
--      MEME->AMC, AI->NVDA hops; leg-level logic dropped its sells.
--
-- WHAT CHANGED:
--   * Trades are reconstructed per TRANSACTION by netting the wallet's
--     asset flows. Quote side = net USD of ETH/WETH/USDG flows. The one
--     non-quote asset with net inflow is the buy; net outflow is the
--     sell; one of each is a token->token swap (both recorded). Routing
--     hops cancel out. Nothing is dropped for being routed.
--   * Integrity gates BEFORE any quality metric is trusted:
--       buy_sell_ratio        buys/sells by tx count      (off-DEX supply)
--       sold_no_buy_share     tokens sold, never bought   (off-DEX supply)
--       oversold_share        tokens sold > 105% of bought (off-DEX supply)
--       qswap_share           quote<->quote txs            (arb bot)
--       top_token_share       one token's share of txs     (single-pool MM)
--       complex_share         txs netting couldn't resolve (coverage)
--   * Token-first quality layer on tier-A tokens (>= $5M vol, >= 1000
--     traders, >= 14 days) in GMGN's frame (per token, cash out > cash
--     in, dead bag = loss), plus weekly consistency, profit factor,
--     top-3 concentration, entry timing vs token maturity.
--
-- VALIDATION BUILT IN: the 3 golds and 13 GMGN-judged rejects are
-- force-included with labels and bypass all gates. Every gate column is
-- emitted, so the CSV shows exactly which gate each known reject fails.
-- If a labeled reject passes everything, the gates are still wrong.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month,
        CURRENT_TIMESTAMP - INTERVAL '30' DAY AS half_cut
),

known AS (
    SELECT addr, label
    FROM (
        VALUES
            (0x547dd6e4b0296446837d15776e1d9318ba20824f, 'gold_547dd6'),
            (0x2a16e2aaa49774d4446b1b5732872cf932396b00, 'gold_2a16'),
            (0x3a1345bc81e8479438234826f52e885f6817e4ef, 'gold_3a13'),
            (0x652c7044fc27da2cec992c9df4cdc69af35d6df0, 'reject_652c_gmgn10'),
            (0xee924367213ae3764b57d5b9a6214c8188d34060, 'reject_ee92_gmgn15'),
            (0x4b82847c82087ea19418bed079966810f64f39f4, 'reject_4b82_gmgn17'),
            (0x9729585607568dcbf1f5f3802afbf5b221702932, 'reject_9729_gmgn28'),
            (0x0cdf2e360f1405b9cc1811cf58b69aaf262ffcc1, 'reject_0cdf_gmgn23'),
            (0x0acacf8e0f6c2d647c0cfbf6ec1df13c742f2557, 'reject_0acac_gmgn29'),
            (0x6f5e2a95f8124bdb413a07d4ef1920bffa791f72, 'reject_6f5e_lumpy'),
            (0x029192736f089526f271f335773d07162fa29cbe, 'reject_0291'),
            (0x3806e3a3bf947f3f2c57c9e08e8d1cb3c5f13f8b, 'reject_3806_gmgn_lt50'),
            (0x500e152248ea542ab1b8daed3b8dd329d92a670a, 'reject_500e_small'),
            (0x4e58510159c15df4fc7335ae94f488c1c6d47b66, 'reject_4e58_unsold'),
            (0xbc3a21d8875152fbbd1fa8b017cace2d67705017, 'reject_bc3a_group'),
            (0x77016c16d79a8fb9f83b36dc112a6b7498776e5e, 'reject_77016c_pack')
    ) AS t(addr, label)
),

quotes AS (
    SELECT addr
    FROM (
        VALUES
            (0x5fc5360d0400a0fd4f2af552add042d716f1d168),
            (0x0bd7d308f8e1639fab988df18a8011f41eacad73),
            (0x0000000000000000000000000000000000000000)
    ) AS t(addr)
),

raw AS (
    SELECT
        t.tx_from AS wallet,
        t.tx_to,
        t.tx_hash,
        t.block_time,
        t.block_date,
        t.amount_usd,
        t.token_sold_address,
        t.token_bought_address,
        t.token_sold_amount,
        t.token_bought_amount
    FROM dex.trades t
    CROSS JOIN bounds b
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
      AND t.token_sold_amount   > 0
      AND t.token_bought_amount > 0
),

-- USD per unit of each quote, from legs Dune priced
prate AS (
    SELECT addr, approx_percentile(r, 0.5) AS usd_per_unit
    FROM (
        SELECT token_sold_address AS addr, amount_usd / token_sold_amount AS r
        FROM raw WHERE amount_usd > 0 AND token_sold_address IN (SELECT addr FROM quotes)
        UNION ALL
        SELECT token_bought_address AS addr, amount_usd / token_bought_amount AS r
        FROM raw WHERE amount_usd > 0 AND token_bought_address IN (SELECT addr FROM quotes)
    ) x
    GROUP BY 1
),

-- cheap pre-filter so netting only runs on plausible wallets
wallet_pre AS (
    SELECT wallet
    FROM raw
    GROUP BY 1
    HAVING COUNT(DISTINCT block_date) >= 25
       AND COUNT(DISTINCT tx_hash) BETWEEN 150 AND 100000
    UNION
    SELECT addr FROM known
),

wraw AS (
    SELECT r.*
    FROM raw r
    JOIN wallet_pre w ON r.wallet = w.wallet
),

-- ---------- tx-level netting ----------
flows AS (
    SELECT wallet, tx_hash, token_sold_address   AS asset, -token_sold_amount  AS dq, amount_usd FROM wraw
    UNION ALL
    SELECT wallet, tx_hash, token_bought_address AS asset,  token_bought_amount AS dq, amount_usd FROM wraw
),

txasset AS (
    SELECT
        f.wallet, f.tx_hash, f.asset,
        SUM(f.dq) AS net_qty,
        MAX(f.amount_usd) AS leg_usd,
        p.usd_per_unit IS NOT NULL AS is_quote,
        SUM(f.dq) * COALESCE(p.usd_per_unit, 0) AS net_usd
    FROM flows f
    LEFT JOIN prate p ON f.asset = p.addr
    GROUP BY 1, 2, 3, p.usd_per_unit
),

txmeta AS (
    SELECT wallet, tx_hash, MIN(block_time) AS block_time, MIN(block_date) AS block_date,
           MIN(tx_to) AS tx_to, COUNT(*) AS n_legs, MAX(amount_usd) AS max_leg_usd
    FROM wraw
    GROUP BY 1, 2
),

txsum AS (
    SELECT
        a.wallet, a.tx_hash,
        SUM(CASE WHEN a.is_quote THEN a.net_usd ELSE 0 END) AS quote_usd,
        COUNT(*) FILTER (WHERE NOT a.is_quote AND a.net_qty > 0) AS n_pos,
        COUNT(*) FILTER (WHERE NOT a.is_quote AND a.net_qty < 0) AS n_neg,
        MAX_BY(a.asset, a.net_qty) FILTER (WHERE NOT a.is_quote AND a.net_qty > 0) AS asset_pos,
        MAX(a.net_qty)             FILTER (WHERE NOT a.is_quote AND a.net_qty > 0) AS qty_pos,
        MIN_BY(a.asset, a.net_qty) FILTER (WHERE NOT a.is_quote AND a.net_qty < 0) AS asset_neg,
        MIN(a.net_qty)             FILTER (WHERE NOT a.is_quote AND a.net_qty < 0) AS qty_neg,
        MAX(a.leg_usd) FILTER (WHERE NOT a.is_quote) AS nq_leg_usd
    FROM txasset a
    GROUP BY 1, 2
),

txkind AS (
    SELECT
        s.*,
        m.block_time, m.block_date, m.tx_to, m.n_legs, m.max_leg_usd,
        CASE
            WHEN n_pos = 0 AND n_neg = 0                       THEN 'qswap'
            WHEN n_pos = 1 AND n_neg = 0 AND quote_usd < 0     THEN 'buy'
            WHEN n_pos = 0 AND n_neg = 1 AND quote_usd > 0     THEN 'sell'
            WHEN n_pos = 1 AND n_neg = 1                       THEN 'swap'
            ELSE 'complex'
        END AS kind
    FROM txsum s
    JOIN txmeta m ON s.wallet = m.wallet AND s.tx_hash = m.tx_hash
),

-- one row per (tx, side). swaps emit a sell and a buy.
trades AS (
    SELECT wallet, tx_hash, block_time, block_date, 'buy' AS side,
           asset_pos AS token, qty_pos AS qty, -quote_usd AS usd
    FROM txkind WHERE kind = 'buy'
    UNION ALL
    SELECT wallet, tx_hash, block_time, block_date, 'sell' AS side,
           asset_neg AS token, -qty_neg AS qty, quote_usd AS usd
    FROM txkind WHERE kind = 'sell'
    UNION ALL
    SELECT wallet, tx_hash, block_time, block_date, 'sell' AS side,
           asset_neg AS token, -qty_neg AS qty,
           CASE WHEN ABS(quote_usd) > 1 THEN ABS(quote_usd) ELSE COALESCE(nq_leg_usd, max_leg_usd) END AS usd
    FROM txkind WHERE kind = 'swap'
    UNION ALL
    SELECT wallet, tx_hash, block_time, block_date, 'buy' AS side,
           asset_pos AS token, qty_pos AS qty,
           CASE WHEN ABS(quote_usd) > 1 THEN ABS(quote_usd) ELSE COALESCE(nq_leg_usd, max_leg_usd) END AS usd
    FROM txkind WHERE kind = 'swap'
),

-- ---------- integrity ----------
tok_all AS (
    SELECT
        wallet, token,
        SUM(CASE WHEN side = 'buy'  THEN qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN usd ELSE 0 END) AS quote_out,
        COUNT(*) FILTER (WHERE side = 'buy')  AS n_buys,
        COUNT(*) FILTER (WHERE side = 'sell') AS n_sells,
        COUNT(*) FILTER (WHERE usd IS NULL OR usd <= 0) AS n_unpriced,
        COUNT(*) AS n_tx,
        MIN(CASE WHEN side = 'buy' THEN block_time END) AS first_buy_ts,
        MAX(block_time) AS last_ts
    FROM trades
    GROUP BY 1, 2
),

integrity AS (
    SELECT
        k.wallet,
        COUNT(*) AS n_tx,
        COUNT(*) FILTER (WHERE kind = 'qswap')   * 1.0 / COUNT(*) AS qswap_share,
        COUNT(*) FILTER (WHERE kind = 'complex') * 1.0 / COUNT(*) AS complex_share,
        COUNT(*) FILTER (WHERE kind = 'swap')    * 1.0 / COUNT(*) AS swap_share,
        COUNT(*) FILTER (WHERE kind = 'buy')  * 1.0
            / NULLIF(COUNT(*) FILTER (WHERE kind = 'sell'), 0) AS buy_sell_ratio,
        COUNT(DISTINCT block_date) AS days_active,
        COUNT(DISTINCT tx_to) AS n_to,
        MAX(block_time) AS last_ts,
        approx_percentile(CASE WHEN kind = 'buy' THEN -quote_usd END, 0.5) AS med_buy_usd
    FROM txkind k
    GROUP BY 1
),

tok_integrity AS (
    SELECT
        wallet,
        COUNT(*) AS n_tokens_all,
        COUNT(*) FILTER (WHERE n_buys = 0 AND n_sells > 0) * 1.0 / COUNT(*) AS sold_no_buy_share,
        COUNT(*) FILTER (WHERE qty_bought > 0 AND qty_sold > qty_bought * 1.05) * 1.0 / COUNT(*) AS oversold_share,
        SUM(n_unpriced) * 1.0 / SUM(n_tx) AS unpriced_share,
        MAX(n_tx) * 1.0 / SUM(n_tx) AS top_token_share,
        SUM(n_tx) * 1.0 / COUNT(*) AS txs_per_token,
        -- GMGN-frame totals across ALL tokens with a real buy
        COUNT(*) FILTER (WHERE quote_in > 0) AS n_tok_judged,
        COUNT(*) FILTER (WHERE quote_in > 0 AND quote_out > quote_in) * 1.0
            / NULLIF(COUNT(*) FILTER (WHERE quote_in > 0), 0) AS wr_all,
        SUM(CASE WHEN quote_in > 0 THEN quote_out - quote_in ELSE 0 END) AS pnl_all
    FROM tok_all
    GROUP BY 1
),

-- ---------- token set (chain-wide, from ALL wallets, primary-quote legs) ----------
token_stats AS (
    SELECT
        token,
        SUM(usd) AS vol_usd,
        COUNT(DISTINCT wallet) AS traders,
        COUNT(DISTINCT block_date) AS n_days,
        MIN(block_time) AS first_ts
    FROM (
        SELECT r.wallet, r.block_time, r.block_date,
               r.token_bought_address AS token, r.token_sold_amount * p.usd_per_unit AS usd
        FROM raw r JOIN prate p ON r.token_sold_address = p.addr
        WHERE r.token_bought_address NOT IN (SELECT addr FROM quotes)
        UNION ALL
        SELECT r.wallet, r.block_time, r.block_date,
               r.token_sold_address AS token, r.token_bought_amount * p.usd_per_unit AS usd
        FROM raw r JOIN prate p ON r.token_bought_address = p.addr
        WHERE r.token_sold_address NOT IN (SELECT addr FROM quotes)
    ) x
    GROUP BY 1
),

big_tokens AS (
    SELECT token, first_ts
    FROM token_stats
    WHERE vol_usd >= 5000000 AND traders >= 1000 AND n_days >= 14
),

-- ---------- quality on big tokens ----------
stream AS (
    SELECT
        t.*, bt.first_ts AS token_first_ts,
        COALESCE(SUM(t.usd) OVER (
            PARTITION BY t.token ORDER BY t.block_time, t.tx_hash, t.side
            ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING
        ), 0) AS cum_vol_before
    FROM trades t
    JOIN big_tokens bt ON t.token = bt.token
    WHERE t.usd > 0
),

wtok AS (
    SELECT
        wallet, token,
        MIN(CASE WHEN side = 'buy' THEN block_time END) AS first_buy_ts,
        MIN_BY(cum_vol_before, block_time) FILTER (WHERE side = 'buy') AS entry_cum_vol,
        MIN(token_first_ts) AS token_first_ts,
        SUM(CASE WHEN side = 'buy'  THEN qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN usd ELSE 0 END) AS quote_out,
        MAX(block_time) AS last_ts
    FROM stream
    GROUP BY 1, 2
    HAVING SUM(CASE WHEN side = 'buy' THEN qty ELSE 0 END) > 0
       AND SUM(CASE WHEN side = 'buy' THEN usd ELSE 0 END) > 0
),

wtokj AS (
    SELECT
        w.*,
        qty_sold / qty_bought AS rf,
        quote_out - quote_in AS realized_pnl,
        (quote_out > quote_in) AS win_allin,
        (last_ts >= b.half_cut) AS active_recent,
        DATE_DIFF('minute', token_first_ts, first_buy_ts) AS entry_age_min
    FROM wtok w
    CROSS JOIN bounds b
),

ranked AS (
    SELECT wallet, realized_pnl,
           ROW_NUMBER() OVER (PARTITION BY wallet ORDER BY realized_pnl DESC) AS rn
    FROM wtokj WHERE realized_pnl > 0
),

top3 AS (
    SELECT wallet,
           SUM(CASE WHEN rn <= 3 THEN realized_pnl ELSE 0 END) / NULLIF(SUM(realized_pnl), 0) AS top3_win_share
    FROM ranked GROUP BY 1
),

wbig AS (
    SELECT
        wallet,
        COUNT(*) AS n_big,
        COUNT(*) FILTER (WHERE win_allin) * 1.0 / COUNT(*) AS wr_big,
        COUNT(*) FILTER (WHERE active_recent) AS n_big_30,
        COUNT(*) FILTER (WHERE active_recent AND win_allin) * 1.0
            / NULLIF(COUNT(*) FILTER (WHERE active_recent), 0) AS wr_big_30,
        COUNT(*) FILTER (WHERE NOT active_recent AND win_allin) * 1.0
            / NULLIF(COUNT(*) FILTER (WHERE NOT active_recent), 0) AS wr_big_older,
        SUM(realized_pnl) AS pnl_big,
        SUM(CASE WHEN realized_pnl > 0 THEN realized_pnl ELSE 0 END)
            / NULLIF(ABS(SUM(CASE WHEN realized_pnl < 0 THEN realized_pnl ELSE 0 END)), 0) AS profit_factor_big,
        COUNT(*) FILTER (WHERE rf < 0.20) * 1.0 / COUNT(*) AS pct_dead_big,
        approx_percentile(quote_in, 0.5) AS med_cost_per_token,
        approx_percentile(realized_pnl / quote_in, 0.5) AS med_ret_per_token,
        approx_percentile(entry_cum_vol, 0.5) AS med_entry_cum_vol,
        COUNT(*) FILTER (WHERE entry_cum_vol >= 250000) * 1.0 / COUNT(*) AS pct_entry_after_250k,
        COUNT(*) FILTER (WHERE entry_age_min < 30) * 1.0 / COUNT(*) AS pct_entry_lt_30m,
        approx_percentile(entry_age_min * 1.0 / 60, 0.5) AS med_entry_age_h
    FROM wtokj
    GROUP BY 1
),

cands AS (
    SELECT w.wallet
    FROM wbig w
    JOIN integrity i ON w.wallet = i.wallet
    WHERE w.wallet IN (SELECT addr FROM known)
       OR (w.n_big >= 15 AND w.pnl_big > 0 AND i.days_active >= 25)
),

-- sessions on big tokens for cands: hold + weekly
clegs AS (
    SELECT s.wallet, s.token, s.side, s.block_time, s.tx_hash, s.qty, s.usd
    FROM stream s JOIN cands c ON s.wallet = c.wallet
),

lagged AS (
    SELECT *, LAG(side) OVER (PARTITION BY wallet, token ORDER BY block_time, tx_hash, side) AS prev_side
    FROM clegs
),

numbered AS (
    SELECT wallet, token, side, block_time, qty, usd,
           SUM(CASE WHEN side = 'buy' AND COALESCE(prev_side, 'sell') = 'sell' THEN 1 ELSE 0 END)
               OVER (PARTITION BY wallet, token ORDER BY block_time, tx_hash, side ROWS UNBOUNDED PRECEDING) AS session_id
    FROM lagged
),

sessions AS (
    SELECT
        wallet, token, session_id,
        MIN(CASE WHEN side = 'buy'  THEN block_time END) AS open_ts,
        MAX(CASE WHEN side = 'sell' THEN block_time END) AS close_ts,
        SUM(CASE WHEN side = 'buy'  THEN qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN usd ELSE 0 END) AS quote_out
    FROM numbered
    WHERE session_id > 0
    GROUP BY 1, 2, 3
),

sess_j AS (
    SELECT wallet,
           DATE_DIFF('second', open_ts, close_ts) AS hold_s,
           DATE_TRUNC('week', close_ts) AS wk,
           quote_out - quote_in * LEAST(1.0, qty_sold / qty_bought) AS pnl_usd,
           qty_sold / qty_bought AS rf
    FROM sessions
    WHERE qty_bought > 0 AND quote_in > 0 AND open_ts IS NOT NULL AND close_ts IS NOT NULL
),

hold AS (
    SELECT wallet,
           COUNT(*) AS n_sessions,
           approx_percentile(CASE WHEN rf >= 0.8 THEN hold_s END, 0.5) AS med_hold_s,
           COUNT(*) FILTER (WHERE rf >= 0.8 AND hold_s <= 60) * 1.0
               / NULLIF(COUNT(*) FILTER (WHERE rf >= 0.8), 0) AS pct_hold_le_60s
    FROM sess_j GROUP BY 1
),

weekly AS (
    SELECT wallet,
           COUNT(*) AS n_weeks,
           COUNT(*) FILTER (WHERE wk_pnl > 0) * 1.0 / COUNT(*) AS pct_weeks_green,
           approx_percentile(wk_pnl, 0.5) AS med_week_pnl,
           MIN(wk_pnl) AS worst_week_pnl
    FROM (SELECT wallet, wk, SUM(pnl_usd) AS wk_pnl FROM sess_j GROUP BY 1, 2) w
    GROUP BY 1
),

tx_ord AS (
    SELECT k.wallet, k.block_time,
           LAG(k.block_time) OVER (PARTITION BY k.wallet ORDER BY k.block_time, k.tx_hash) AS prev_ts
    FROM txkind k JOIN cands c ON k.wallet = c.wallet
),

tempo AS (
    SELECT wallet,
           approx_percentile(DATE_DIFF('second', prev_ts, block_time), 0.5) AS med_tx_gap_s,
           COUNT(*) FILTER (WHERE DATE_DIFF('second', prev_ts, block_time) = 0) * 1.0 / COUNT(*) AS pct_same_second
    FROM tx_ord WHERE prev_ts IS NOT NULL
    GROUP BY 1
),

final AS (
    SELECT
        CAST(c.wallet AS VARCHAR) AS wallet,
        kn.label,
        -- integrity
        i.n_tx,
        ROUND(i.buy_sell_ratio, 2) AS buy_sell_ratio,
        ROUND(ti.sold_no_buy_share, 3) AS sold_no_buy_share,
        ROUND(ti.oversold_share, 3) AS oversold_share,
        ROUND(i.qswap_share, 3) AS qswap_share,
        ROUND(i.swap_share, 3) AS swap_share,
        ROUND(i.complex_share, 3) AS complex_share,
        ROUND(ti.unpriced_share, 3) AS unpriced_share,
        ROUND(ti.top_token_share, 3) AS top_token_share,
        ROUND(ti.txs_per_token, 1) AS txs_per_token,
        -- big-token quality
        b.n_big, b.n_big_30,
        ROUND(b.wr_big, 3) AS wr_big,
        ROUND(b.wr_big_30, 3) AS wr_big_30,
        ROUND(b.wr_big_older, 3) AS wr_big_older,
        ROUND(b.pnl_big, 0) AS pnl_big,
        ROUND(b.profit_factor_big, 2) AS profit_factor_big,
        ROUND(b.med_ret_per_token, 3) AS med_ret_per_token,
        ROUND(b.pct_dead_big, 3) AS pct_dead_big,
        ROUND(t3.top3_win_share, 3) AS top3_win_share,
        ROUND(b.med_cost_per_token, 0) AS med_cost_per_token,
        ROUND(b.med_entry_cum_vol, 0) AS med_entry_cum_vol,
        ROUND(b.pct_entry_after_250k, 3) AS pct_entry_after_250k,
        ROUND(b.pct_entry_lt_30m, 3) AS pct_entry_lt_30m,
        ROUND(b.med_entry_age_h, 1) AS med_entry_age_h,
        -- consistency
        wk.n_weeks,
        ROUND(wk.pct_weeks_green, 3) AS pct_weeks_green,
        ROUND(wk.med_week_pnl, 0) AS med_week_pnl,
        ROUND(wk.worst_week_pnl, 0) AS worst_week_pnl,
        -- tempo
        h.n_sessions,
        ROUND(h.med_hold_s, 0) AS med_hold_s,
        ROUND(h.pct_hold_le_60s, 3) AS pct_hold_le_60s,
        ROUND(tp.med_tx_gap_s, 0) AS med_tx_gap_s,
        ROUND(tp.pct_same_second, 3) AS pct_same_second,
        -- all-token totals
        ti.n_tokens_all,
        ROUND(b.n_big * 1.0 / NULLIF(ti.n_tokens_all, 0), 3) AS big_share,
        ROUND(ti.wr_all, 3) AS wr_all,
        ROUND(ti.pnl_all, 0) AS pnl_all,
        -- activity
        i.days_active,
        i.n_to,
        ROUND(i.med_buy_usd, 0) AS med_buy_usd,
        DATE_DIFF('hour', i.last_ts, CURRENT_TIMESTAMP) AS hours_since_last,
        -- gate verdicts (so the CSV explains itself)
        (
            i.buy_sell_ratio BETWEEN 0.6 AND 1.7
            AND ti.sold_no_buy_share <= 0.15
            AND ti.oversold_share <= 0.10
            AND i.qswap_share <= 0.15
            AND i.complex_share <= 0.10
            AND ti.unpriced_share <= 0.15
            AND ti.top_token_share <= 0.30
            AND ti.txs_per_token <= 100
        ) AS pass_integrity,
        (
            b.n_big >= 15
            AND COALESCE(b.wr_big_30, 0) >= 0.60
            AND COALESCE(b.wr_big_older, 0) >= 0.55
            AND COALESCE(wk.pct_weeks_green, 0) >= 0.80
            AND COALESCE(wk.n_weeks, 0) >= 6
            AND COALESCE(t3.top3_win_share, 1) <= 0.50
            AND COALESCE(b.profit_factor_big, 0) >= 2
            AND b.pnl_big >= 5000
            AND ti.pnl_all > 0
        ) AS pass_quality,
        (
            COALESCE(h.med_hold_s, 0) BETWEEN 120 AND 86400
            AND COALESCE(h.pct_hold_le_60s, 1) <= 0.20
            AND COALESCE(tp.pct_same_second, 1) <= 0.10
            AND b.pct_entry_after_250k >= 0.70
            AND b.pct_entry_lt_30m <= 0.15
        ) AS pass_tempo,
        (
            i.days_active >= 25
            AND DATE_DIFF('hour', i.last_ts, CURRENT_TIMESTAMP) <= 72
            AND COALESCE(i.med_buy_usd, 0) >= 40
            AND NOT STARTS_WITH(LOWER(CAST(c.wallet AS VARCHAR)), '0x000000')
        ) AS pass_activity
    FROM cands c
    LEFT JOIN known         kn ON c.wallet = kn.addr
    LEFT JOIN integrity     i  ON c.wallet = i.wallet
    LEFT JOIN tok_integrity ti ON c.wallet = ti.wallet
    LEFT JOIN wbig          b  ON c.wallet = b.wallet
    LEFT JOIN top3          t3 ON c.wallet = t3.wallet
    LEFT JOIN hold          h  ON c.wallet = h.wallet
    LEFT JOIN weekly        wk ON c.wallet = wk.wallet
    LEFT JOIN tempo         tp ON c.wallet = tp.wallet
)

SELECT *
FROM final
WHERE label IS NOT NULL
   OR (pass_integrity AND pass_quality AND pass_tempo AND pass_activity)
ORDER BY
    CASE WHEN label LIKE 'gold%' THEN 0 WHEN label LIKE 'reject%' THEN 1 ELSE 2 END,
    pct_weeks_green DESC,
    wr_big DESC
LIMIT 1000
