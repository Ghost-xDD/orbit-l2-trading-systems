-- dune_gold_discipline.sql — VALIDATION query, not a universe.
--
-- Prior two rounds ranked candidates by dollars / hold / token-count /
-- Dune win rate. 24 opened, 0 golds, and the misses were not random:
-- operator flagged wallets with occasional wins and huge losses (one
-- day -$20k) and GMGN 30d WR of 23-29% against a Dune 60d token WR of
-- 0.46-0.51. A flat 60-day average cannot see either problem:
--   1. Blowup risk: one oversized loss can erase weeks of grind.
--   2. Recency collapse: 60d average hides a wallet that curdled in
--      the last 2-4 weeks (GMGN wr30 is much more recency-weighted
--      than our 60d proportional WR, which is the likely source of
--      the 0.46 Dune vs 0.23-0.29 GMGN gap).
--
-- This query does not rank by dollars, tokens, or WR. It measures:
--   clip_cv              stdev/mean of buy size. Loose sizing = no risk unit.
--   p95_to_med_buy        does the wallet ever swing size 5-10x for a "sure thing"?
--   max_loss_to_clip      worst single closed loss, in units of the median clip.
--                         A grinder's worst trade is a few clips. A gambler's
--                         worst trade is tens of clips (rode a bag down, or
--                         doubled into a loser).
--   loss_concentration    |worst loss| / |sum of all losses|. High means one
--                         trade IS the loss record, not death by a thousand cuts.
--   dca_loser_ratio       avg buy-legs per LOSING session / avg buy-legs per
--                         WINNING session. >1 means the wallet adds to red
--                         positions more than to green ones (averaging down).
--   wr_recent / wr_older  session WR for sessions closed in the last 30d vs
--                         the 31-60d-ago half. A gold should not cliff.
--   worst_day_pnl         single worst realized-PnL day (matches operator's
--                         "-$20k day" complaint directly).
--
-- Twelve wallets only: the three golds, plus the nine already-judged
-- rejects from the last two GMGN rounds. No LIMIT, no universe scan.
-- Pass condition: golds cluster on one side of every metric, rejects
-- on the other. If they do not separate cleanly, this is not the
-- discriminator either and should be reported, not shipped as a filter.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month,
        CURRENT_DATE - INTERVAL '30' DAY AS half_cut
),

wallets AS (
    SELECT addr, label, is_gold
    FROM (
        VALUES
            -- golds
            (0x547dd6e4b0296446837d15776e1d9318ba20824f, '547dd6', true),
            (0x2a16e2aaa49774d4446b1b5732872cf932396b00, '2a16', true),
            (0x3a1345bc81e8479438234826f52e885f6817e4ef, '3a13', true),
            -- round 1 rejects
            (0x500e152248ea542ab1b8daed3b8dd329d92a670a, '500e_reject', false),
            (0x4e58510159c15df4fc7335ae94f488c1c6d47b66, '4e58_reject', false),
            (0xbc3a21d8875152fbbd1fa8b017cace2d67705017, 'bc3a_reject', false),
            (0x3806e3a3bf947f3f2c57c9e08e8d1cb3c5f13f8b, '3806_reject', false),
            (0x77016c16d79a8fb9f83b36dc112a6b7498776e5e, '77016c_reject', false),
            -- round 2 rejects
            (0x6f5e2a95f8124bdb413a07d4ef1920bffa791f72, '6f5e_reject', false),
            (0x0acacf8e0f6c2d647c0cfbf6ec1df13c742f2557, '0acac_reject', false),
            (0x029192736f089526f271f335773d07162fa29cbe, '0291_reject', false),
            (0x0cdf2e360f1405b9cc1811cf58b69aaf262ffcc1, '0cdf_reject', false)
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
        t.block_date,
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
        wallet, tx_hash, evt_index, block_time, block_date, amount_usd,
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
        l.wallet, l.tx_hash, l.evt_index, l.block_time, l.block_date,
        l.side, l.token, l.token_qty, l.quote_bucket, l.amount_usd,
        l.quote_qty * r.usd_per_unit AS quote_usd
    FROM legs l
    JOIN qrate r ON l.quote_bucket = r.quote_bucket
    WHERE l.side IN ('buy', 'sell')
      AND NOT l.is_routed
      AND l.token IS NOT NULL
      AND l.token_qty > 0
      AND l.quote_qty > 0
),

-- Clip discipline: does the wallet size buys consistently, or does it
-- flex up hard for "conviction" plays? amount_usd is the raw priced leg,
-- not the quote-converted figure, so this is comparable across quotes.
clip AS (
    SELECT
        wallet,
        AVG(amount_usd) AS mean_buy_usd,
        STDDEV_SAMP(amount_usd) AS sd_buy_usd,
        approx_percentile(amount_usd, 0.5) AS med_buy_usd,
        approx_percentile(amount_usd, 0.95) AS p95_buy_usd
    FROM priced
    WHERE side = 'buy'
      AND amount_usd > 0
    GROUP BY 1
),

lagged AS (
    SELECT
        wallet, token, side, block_time, block_date, tx_hash, evt_index,
        token_qty, quote_usd,
        LAG(side) OVER (
            PARTITION BY wallet, token
            ORDER BY block_time, tx_hash, evt_index
        ) AS prev_side
    FROM priced
),

numbered AS (
    SELECT
        wallet, token, side, block_time, block_date, token_qty, quote_usd,
        SUM(
            CASE WHEN side = 'buy' AND COALESCE(prev_side, 'sell') = 'sell'
                 THEN 1 ELSE 0 END
        ) OVER (
            PARTITION BY wallet, token
            ORDER BY block_time, tx_hash, evt_index
            ROWS UNBOUNDED PRECEDING
        ) AS session_id
    FROM lagged
),

sessions AS (
    SELECT
        wallet, token, session_id,
        MIN(CASE WHEN side = 'buy'  THEN block_date END) AS open_day,
        MAX(CASE WHEN side = 'sell' THEN block_date END) AS close_day,
        SUM(CASE WHEN side = 'buy'  THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out,
        SUM(CASE WHEN side = 'buy'  THEN 1 ELSE 0 END) AS n_buy_legs
    FROM numbered
    WHERE session_id > 0
    GROUP BY 1, 2, 3
),

judged AS (
    SELECT
        wallet,
        close_day,
        n_buy_legs,
        quote_in,
        quote_out - quote_in * LEAST(1.0, qty_sold / qty_bought) AS pnl_usd,
        quote_out > quote_in * LEAST(1.0, qty_sold / qty_bought) AS is_win
    FROM sessions
    WHERE qty_bought > 0
      AND quote_in   > 0
      AND open_day IS NOT NULL
      AND qty_sold / qty_bought >= 0.80
),

-- Loss shape: worst single loss, and how much of total losses it is.
loss_shape AS (
    SELECT
        wallet,
        MIN(CASE WHEN NOT is_win THEN pnl_usd END) AS max_loss_usd,
        SUM(CASE WHEN NOT is_win THEN pnl_usd END) AS sum_losses_usd,
        SUM(CASE WHEN is_win THEN pnl_usd END) AS sum_wins_usd,
        COUNT(*) AS n_resolved
    FROM judged
    GROUP BY 1
),

-- Do they add more to red positions than to green ones?
dca AS (
    SELECT
        wallet,
        AVG(CASE WHEN is_win THEN n_buy_legs END) AS avg_buys_win,
        AVG(CASE WHEN NOT is_win THEN n_buy_legs END) AS avg_buys_loss
    FROM judged
    GROUP BY 1
),

-- Half-split: does performance cliff in the most recent 30d vs the
-- prior 30d? GMGN wr30 is far more recency-weighted than a flat 60d
-- average, so a wallet curdling recently shows up here, not in wr60.
halves AS (
    SELECT
        wallet,
        SUM(CASE WHEN close_day >= b.half_cut THEN 1 ELSE 0 END) AS n_recent,
        SUM(CASE WHEN close_day >= b.half_cut AND is_win THEN 1 ELSE 0 END) AS w_recent,
        SUM(CASE WHEN close_day <  b.half_cut THEN 1 ELSE 0 END) AS n_older,
        SUM(CASE WHEN close_day <  b.half_cut AND is_win THEN 1 ELSE 0 END) AS w_older,
        SUM(CASE WHEN close_day >= b.half_cut THEN pnl_usd ELSE 0 END) AS pnl_recent,
        SUM(CASE WHEN close_day <  b.half_cut THEN pnl_usd ELSE 0 END) AS pnl_older
    FROM judged
    CROSS JOIN bounds b
    GROUP BY 1
),

-- Realized PnL attributed to the day a session closed. This is what
-- the operator meant by "a particular day was -$20k" — a single day's
-- worth of closes, not an unsold mark-to-market bag.
day_pnl AS (
    SELECT
        wallet,
        close_day,
        SUM(pnl_usd) AS pnl_usd
    FROM judged
    GROUP BY 1, 2
),

worst_day AS (
    SELECT
        wallet,
        MIN(pnl_usd) AS worst_day_pnl,
        SUM(CASE WHEN pnl_usd <= -5000  THEN 1 ELSE 0 END) AS n_days_le_minus5k,
        SUM(CASE WHEN pnl_usd <= -10000 THEN 1 ELSE 0 END) AS n_days_le_minus10k,
        COUNT(*) AS n_days
    FROM day_pnl
    GROUP BY 1
)

SELECT
    w.label,
    CAST(w.addr AS VARCHAR) AS wallet,
    w.is_gold,
    ROUND(c.med_buy_usd, 2) AS med_buy_usd,
    ROUND(c.sd_buy_usd / NULLIF(c.mean_buy_usd, 0), 3) AS clip_cv,
    ROUND(c.p95_buy_usd / NULLIF(c.med_buy_usd, 0), 2) AS p95_to_med_buy,
    ls.n_resolved,
    ROUND(ABS(ls.max_loss_usd) / NULLIF(c.med_buy_usd, 0), 2) AS max_loss_to_clip,
    ROUND(ABS(ls.max_loss_usd) / NULLIF(ABS(ls.sum_losses_usd), 0), 3) AS loss_concentration,
    ROUND(ls.sum_wins_usd + ls.sum_losses_usd, 0) AS net_realized_pnl,
    ROUND(dc.avg_buys_loss / NULLIF(dc.avg_buys_win, 0), 3) AS dca_loser_ratio,
    h.n_older,
    ROUND(h.w_older * 1.0 / NULLIF(h.n_older, 0), 3) AS wr_older,
    ROUND(h.pnl_older, 0) AS pnl_older,
    h.n_recent,
    ROUND(h.w_recent * 1.0 / NULLIF(h.n_recent, 0), 3) AS wr_recent,
    ROUND(h.pnl_recent, 0) AS pnl_recent,
    ROUND(
        (h.w_recent * 1.0 / NULLIF(h.n_recent, 0))
        - (h.w_older * 1.0 / NULLIF(h.n_older, 0)),
        3
    ) AS wr_trend,
    ROUND(wd.worst_day_pnl, 0) AS worst_day_pnl,
    wd.n_days_le_minus5k,
    wd.n_days_le_minus10k,
    wd.n_days
FROM wallets w
LEFT JOIN clip       c  ON w.addr = c.wallet
LEFT JOIN loss_shape ls ON w.addr = ls.wallet
LEFT JOIN dca        dc ON w.addr = dc.wallet
LEFT JOIN halves     h  ON w.addr = h.wallet
LEFT JOIN worst_day  wd ON w.addr = wd.wallet
ORDER BY w.is_gold DESC, w.label
