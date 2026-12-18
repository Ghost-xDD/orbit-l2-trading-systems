-- dune_gold_token_wr.sql — VALIDATION query, 16 wallets, no universe.
--
-- Round 3 (dune_grinders_gold_v2) gated on session-level WR with
-- unresolved sessions excluded. Four wallets cleared 0.83-0.95 on Dune
-- and read 10-28% on GMGN. The three golds did not invert (0.86-0.90
-- both places). So the metric is blind to a specific wallet type, not
-- noisy.
--
-- Mechanism, visible in the v2 CSV: 0x652c.. has 225 tokens but only
-- 166 resolved sessions (124 wins). ~15-20 winning tokens traded 6-10
-- times each = ~124 "wins"; ~180 tokens bought once, never sold, never
-- counted. unresolved_cost_share (0.08) missed it because it is a
-- DOLLAR share: 180 dead tokens at ~$30 is ~$5k against tens of $k of
-- churn on the winners.
--
-- GMGN win rate is per TOKEN and counts a held/dead bag as a loss.
-- This query measures that frame, plus two things nothing so far has
-- measured: how many tokens a wallet abandons (count share, not $), and
-- what the token looked like when the wallet bought it (age since first
-- trade, traders/volume in the prior 24h) — the on-chain proxy for
-- "trades 100k+ mc, not launch snipes".
--
-- Labels carry GMGN 30d WR where the operator reported one.
-- Pass condition: tok_wr_allin puts every gold above every reject with
-- a wide gap, and the reject ordering roughly tracks the GMGN numbers.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '180' DAY) AS birth_month,
        CURRENT_TIMESTAMP - INTERVAL '30' DAY AS half_cut
),

wallets AS (
    SELECT addr, label, is_gold
    FROM (
        VALUES
            (0x547dd6e4b0296446837d15776e1d9318ba20824f, 'gold_547dd6', true),
            (0x2a16e2aaa49774d4446b1b5732872cf932396b00, 'gold_2a16', true),
            (0x3a1345bc81e8479438234826f52e885f6817e4ef, 'gold_3a13', true),
            -- round 3 rejects (dune wr_recent -> gmgn wr30)
            (0x652c7044fc27da2cec992c9df4cdc69af35d6df0, 'r3_652c_gmgn10', false),
            (0xee924367213ae3764b57d5b9a6214c8188d34060, 'r3_ee92_gmgn15', false),
            (0x4b82847c82087ea19418bed079966810f64f39f4, 'r3_4b82_gmgn17', false),
            (0x9729585607568dcbf1f5f3802afbf5b221702932, 'r3_9729_gmgn28', false),
            -- round 2 rejects
            (0x0cdf2e360f1405b9cc1811cf58b69aaf262ffcc1, 'r2_0cdf_gmgn23', false),
            (0x0acacf8e0f6c2d647c0cfbf6ec1df13c742f2557, 'r2_0acac_gmgn29', false),
            (0x6f5e2a95f8124bdb413a07d4ef1920bffa791f72, 'r2_6f5e_lumpy', false),
            (0x029192736f089526f271f335773d07162fa29cbe, 'r2_0291_no', false),
            -- round 1 rejects
            (0x3806e3a3bf947f3f2c57c9e08e8d1cb3c5f13f8b, 'r1_3806_gmgn_lt50', false),
            (0x500e152248ea542ab1b8daed3b8dd329d92a670a, 'r1_500e_small', false),
            (0x4e58510159c15df4fc7335ae94f488c1c6d47b66, 'r1_4e58_unsold', false),
            (0xbc3a21d8875152fbbd1fa8b017cace2d67705017, 'r1_bc3a_group', false),
            (0x77016c16d79a8fb9f83b36dc112a6b7498776e5e, 'r1_77016c_pack', false)
    ) AS t(addr, label, is_gold)
),

quotes AS (
    SELECT addr, bucket
    FROM (
        VALUES
            (0x5fc5360d0400a0fd4f2af552add042d716f1d168, 'usdg'),
            (0x0bd7d308f8e1639fab988df18a8011f41eacad73, 'weth'),
            (0x0000000000000000000000000000000000000000, 'native')
    ) AS t(addr, bucket)
),

tape AS (
    SELECT
        t.tx_from AS wallet,
        t.tx_hash,
        t.evt_index,
        t.block_time,
        t.amount_usd,
        t.token_sold_address,
        t.token_bought_address,
        t.token_sold_amount,
        t.token_bought_amount,
        COALESCE(qs.bucket, 'other') AS sold_bucket,
        COALESCE(qb.bucket, 'other') AS bought_bucket
    FROM dex.trades t
    CROSS JOIN bounds b
    JOIN wallets w ON t.tx_from = w.addr
    LEFT JOIN quotes qs ON t.token_sold_address = qs.addr
    LEFT JOIN quotes qb ON t.token_bought_address = qb.addr
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
),

legs0 AS (
    SELECT
        wallet, tx_hash, evt_index, block_time, amount_usd,
        CASE
            WHEN sold_bucket <> 'other' AND bought_bucket =  'other' THEN 'buy'
            WHEN sold_bucket =  'other' AND bought_bucket <> 'other' THEN 'sell'
            WHEN sold_bucket =  'other' AND bought_bucket =  'other' THEN 'swap'
        END AS side,
        CASE
            WHEN sold_bucket <> 'other' AND bought_bucket =  'other' THEN token_bought_address
            WHEN sold_bucket =  'other' AND bought_bucket <> 'other' THEN token_sold_address
        END AS token,
        CASE
            WHEN sold_bucket <> 'other' AND bought_bucket =  'other' THEN token_bought_amount
            WHEN sold_bucket =  'other' AND bought_bucket <> 'other' THEN token_sold_amount
        END AS token_qty,
        CASE
            WHEN sold_bucket <> 'other' AND bought_bucket =  'other' THEN token_sold_amount
            WHEN sold_bucket =  'other' AND bought_bucket <> 'other' THEN token_bought_amount
        END AS quote_qty,
        CASE
            WHEN sold_bucket <> 'other' AND bought_bucket =  'other' THEN sold_bucket
            WHEN sold_bucket =  'other' AND bought_bucket <> 'other' THEN bought_bucket
        END AS quote_bucket
    FROM tape
),

txleg AS (
    SELECT
        wallet, tx_hash,
        MAX(CASE WHEN side = 'swap'           THEN 1 ELSE 0 END) AS has_swap,
        MAX(CASE WHEN side IN ('buy', 'sell') THEN 1 ELSE 0 END) AS has_quote_leg
    FROM legs0
    GROUP BY 1, 2
),

legs AS (
    SELECT
        l.*,
        (x.has_swap = 1 AND x.has_quote_leg = 1) AS is_routed
    FROM legs0 l
    JOIN txleg x ON l.wallet = x.wallet AND l.tx_hash = x.tx_hash
),

qrate AS (
    SELECT
        quote_bucket,
        approx_percentile(amount_usd / quote_qty, 0.5) AS usd_per_unit
    FROM legs
    WHERE side IN ('buy', 'sell')
      AND amount_usd > 0
      AND quote_qty  > 0
    GROUP BY 1
),

priced AS (
    SELECT
        l.wallet, l.block_time, l.side, l.token, l.token_qty,
        l.quote_qty * r.usd_per_unit AS quote_usd
    FROM legs l
    JOIN qrate r ON l.quote_bucket = r.quote_bucket
    WHERE l.side IN ('buy', 'sell')
      AND NOT l.is_routed
      AND l.token IS NOT NULL
      AND l.token_qty > 0
      AND l.quote_qty > 0
),

-- One row per (wallet, token). This is GMGN's unit of account.
tok AS (
    SELECT
        wallet, token,
        MIN(CASE WHEN side = 'buy' THEN block_time END) AS first_buy_ts,
        MAX(block_time) AS last_ts,
        SUM(CASE WHEN side = 'buy'  THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out,
        SUM(CASE WHEN side = 'buy'  THEN 1 ELSE 0 END) AS n_buys,
        SUM(CASE WHEN side = 'sell' THEN 1 ELSE 0 END) AS n_sells
    FROM priced
    GROUP BY 1, 2
    HAVING SUM(CASE WHEN side = 'buy' THEN token_qty ELSE 0 END) > 0
       AND SUM(CASE WHEN side = 'buy' THEN quote_usd ELSE 0 END) > 0
),

tokj AS (
    SELECT
        t.*,
        qty_sold / qty_bought AS rf,
        quote_out - quote_in AS realized_pnl,
        -- GMGN frame: token is a win only if realized cash out exceeds
        -- total cash in. Dead/held bag => quote_out small => loss.
        (quote_out > quote_in) AS win_allin,
        -- Old frame, kept for side-by-side: proportional basis, only
        -- judged if >=80% of qty was sold.
        (quote_out > quote_in * LEAST(1.0, qty_sold / qty_bought)) AS win_prop,
        (first_buy_ts >= b.half_cut) AS entered_recent,
        (last_ts      >= b.half_cut) AS active_recent
    FROM tok t
    CROSS JOIN bounds b
),

ranked AS (
    SELECT
        wallet, realized_pnl,
        ROW_NUMBER() OVER (PARTITION BY wallet ORDER BY realized_pnl DESC) AS rn
    FROM tokj
    WHERE realized_pnl > 0
),

pnl_conc AS (
    SELECT
        wallet,
        SUM(CASE WHEN rn <= 3 THEN realized_pnl ELSE 0 END)
            / NULLIF(SUM(realized_pnl), 0) AS top3_win_share
    FROM ranked
    GROUP BY 1
),

wr AS (
    SELECT
        wallet,
        COUNT(*) AS n_tokens,
        -- abandonment, by COUNT not dollars
        SUM(CASE WHEN qty_sold = 0 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_tok_never_sold,
        SUM(CASE WHEN rf < 0.20   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_tok_dead,
        SUM(CASE WHEN rf >= 0.80  THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_tok_r80,
        -- old metric
        SUM(CASE WHEN rf >= 0.80 AND win_prop THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN rf >= 0.80 THEN 1 ELSE 0 END), 0) AS tok_wr_r80_old,
        -- new metric, 60d
        SUM(CASE WHEN win_allin THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS tok_wr_allin,
        -- new metric, tokens active in last 30d (closest to GMGN wr30)
        SUM(CASE WHEN active_recent THEN 1 ELSE 0 END) AS n_tok_active30,
        SUM(CASE WHEN active_recent AND win_allin THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN active_recent THEN 1 ELSE 0 END), 0) AS tok_wr_allin_30,
        -- new metric, tokens active 31-60d ago
        SUM(CASE WHEN NOT active_recent THEN 1 ELSE 0 END) AS n_tok_older,
        SUM(CASE WHEN NOT active_recent AND win_allin THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN NOT active_recent THEN 1 ELSE 0 END), 0) AS tok_wr_allin_older,
        -- spray-then-concentrate tell: cost of a dead token vs a closed one
        approx_percentile(CASE WHEN rf < 0.20  THEN quote_in END, 0.5) AS med_dead_cost_usd,
        approx_percentile(CASE WHEN rf >= 0.80 THEN quote_in END, 0.5) AS med_closed_cost_usd,
        approx_percentile(n_buys + n_sells, 0.5) AS med_legs_per_token,
        SUM(realized_pnl) AS realized_pnl_60d,
        SUM(CASE WHEN realized_pnl < 0 THEN quote_in ELSE 0 END) * 1.0
            / NULLIF(SUM(quote_in), 0) AS losing_cost_share
    FROM tokj
    GROUP BY 1
),

-- ---------- token quality at entry ----------
tokset AS (
    SELECT DISTINCT token FROM tok
),

-- every robinhood trade of any token these wallets touched, 180d back,
-- normalized to (token, block_time, trader, usd)
tok_trades AS (
    SELECT t.token_bought_address AS token, t.block_time, t.tx_from AS trader, t.amount_usd
    FROM dex.trades t
    CROSS JOIN bounds b
    JOIN tokset s ON t.token_bought_address = s.token
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.birth_month
    UNION ALL
    SELECT t.token_sold_address AS token, t.block_time, t.tx_from AS trader, t.amount_usd
    FROM dex.trades t
    CROSS JOIN bounds b
    JOIN tokset s ON t.token_sold_address = s.token
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.birth_month
),

birth AS (
    SELECT token, MIN(block_time) AS birth_ts
    FROM tok_trades
    GROUP BY 1
),

-- traction in the 24h before this wallet's first buy of the token
pre24 AS (
    SELECT
        k.wallet, k.token,
        COUNT(*) AS pre_trades,
        COUNT(DISTINCT tt.trader) AS pre_traders,
        SUM(COALESCE(tt.amount_usd, 0)) AS pre_vol_usd
    FROM tok k
    JOIN tok_trades tt
      ON tt.token = k.token
     AND tt.block_time <  k.first_buy_ts
     AND tt.block_time >= k.first_buy_ts - INTERVAL '24' HOUR
    GROUP BY 1, 2
),

entry AS (
    SELECT
        k.wallet,
        DATE_DIFF('minute', bi.birth_ts, k.first_buy_ts) AS age_min,
        COALESCE(p.pre_trades, 0) AS pre_trades,
        COALESCE(p.pre_traders, 0) AS pre_traders,
        COALESCE(p.pre_vol_usd, 0) AS pre_vol_usd
    FROM tok k
    JOIN birth bi ON k.token = bi.token
    LEFT JOIN pre24 p ON k.wallet = p.wallet AND k.token = p.token
),

entry_stats AS (
    SELECT
        wallet,
        approx_percentile(age_min * 1.0 / 60, 0.5) AS med_token_age_h,
        SUM(CASE WHEN age_min <  30   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_entry_age_lt_30m,
        SUM(CASE WHEN age_min >= 1440 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_entry_age_ge_24h,
        approx_percentile(pre_traders * 1.0, 0.5) AS med_pre24h_traders,
        approx_percentile(pre_vol_usd, 0.5) AS med_pre24h_vol_usd,
        SUM(CASE WHEN pre_vol_usd >= 50000 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_entry_pre24h_vol_ge_50k,
        SUM(CASE WHEN pre_traders <  10   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_entry_lt_10_traders
    FROM entry
    GROUP BY 1
)

SELECT
    w.label,
    CAST(w.addr AS VARCHAR) AS wallet,
    w.is_gold,
    x.n_tokens,
    ROUND(x.pct_tok_never_sold, 3) AS pct_tok_never_sold,
    ROUND(x.pct_tok_dead, 3) AS pct_tok_dead,
    ROUND(x.pct_tok_r80, 3) AS pct_tok_r80,
    ROUND(x.tok_wr_r80_old, 3) AS tok_wr_r80_old,
    ROUND(x.tok_wr_allin, 3) AS tok_wr_allin,
    x.n_tok_older,
    ROUND(x.tok_wr_allin_older, 3) AS tok_wr_allin_older,
    x.n_tok_active30,
    ROUND(x.tok_wr_allin_30, 3) AS tok_wr_allin_30,
    ROUND(x.med_dead_cost_usd, 0) AS med_dead_cost_usd,
    ROUND(x.med_closed_cost_usd, 0) AS med_closed_cost_usd,
    ROUND(x.med_closed_cost_usd / NULLIF(x.med_dead_cost_usd, 0), 2) AS closed_to_dead_cost,
    ROUND(x.med_legs_per_token, 1) AS med_legs_per_token,
    ROUND(x.realized_pnl_60d, 0) AS realized_pnl_60d,
    ROUND(x.losing_cost_share, 3) AS losing_cost_share,
    ROUND(pc.top3_win_share, 3) AS top3_win_share,
    ROUND(es.med_token_age_h, 1) AS med_token_age_h,
    ROUND(es.pct_entry_age_lt_30m, 3) AS pct_entry_age_lt_30m,
    ROUND(es.pct_entry_age_ge_24h, 3) AS pct_entry_age_ge_24h,
    ROUND(es.med_pre24h_traders, 0) AS med_pre24h_traders,
    ROUND(es.med_pre24h_vol_usd, 0) AS med_pre24h_vol_usd,
    ROUND(es.pct_entry_pre24h_vol_ge_50k, 3) AS pct_entry_pre24h_vol_ge_50k,
    ROUND(es.pct_entry_lt_10_traders, 3) AS pct_entry_lt_10_traders
FROM wallets w
LEFT JOIN wr          x  ON w.addr = x.wallet
LEFT JOIN pnl_conc    pc ON w.addr = pc.wallet
LEFT JOIN entry_stats es ON w.addr = es.wallet
ORDER BY w.is_gold DESC, x.tok_wr_allin DESC
