-- dune_rh_big_tokens.sql — Robinhood chain, 60d: which tokens became something?
--
-- Calibration view for the token-first generator
-- (dune_rh_big_token_traders.sql). One row per token with >= $100k of
-- quote-side volume in the window, so we can see the distribution and
-- decide where "larger cap" starts on this chain before gating on it.
--
-- Volume is quote-side USD (ETH/WETH/USDG qty x median rate), not
-- dex.trades.amount_usd, which is sparse for this chain's tokens.
--
-- Columns to look at:
--   vol_usd, traders, n_days, alive_days — the three candidate bars
--   tier — how many tokens clear the default bar
--          (vol >= $1M AND traders >= 500 AND n_days >= 7)

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month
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
    LEFT JOIN quotes qs ON t.token_sold_address = qs.addr
    LEFT JOIN quotes qb ON t.token_bought_address = qb.addr
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
),

legs AS (
    SELECT
        wallet, block_time, block_date, amount_usd,
        CASE
            WHEN sold_bucket <> 'other' AND bought_bucket =  'other' THEN 'buy'
            WHEN sold_bucket =  'other' AND bought_bucket <> 'other' THEN 'sell'
        END AS side,
        CASE
            WHEN sold_bucket <> 'other' AND bought_bucket =  'other' THEN token_bought_address
            WHEN sold_bucket =  'other' AND bought_bucket <> 'other' THEN token_sold_address
        END AS token,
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

qrate AS (
    SELECT
        quote_bucket,
        approx_percentile(amount_usd / quote_qty, 0.5) AS usd_per_unit
    FROM legs
    WHERE side IS NOT NULL
      AND amount_usd > 0
      AND quote_qty  > 0
    GROUP BY 1
),

plegs AS (
    SELECT
        l.wallet, l.block_time, l.block_date, l.side, l.token,
        l.quote_qty * r.usd_per_unit AS quote_usd
    FROM legs l
    JOIN qrate r ON l.quote_bucket = r.quote_bucket
    WHERE l.side IS NOT NULL
      AND l.token IS NOT NULL
      AND l.quote_qty > 0
),

token_stats AS (
    SELECT
        token,
        SUM(quote_usd) AS vol_usd,
        COUNT(DISTINCT wallet) AS traders,
        COUNT(*) AS n_trades,
        COUNT(DISTINCT block_date) AS n_days,
        MIN(block_time) AS first_ts,
        MAX(block_time) AS last_ts,
        approx_percentile(quote_usd, 0.5) AS med_trade_usd
    FROM plegs
    GROUP BY 1
)

SELECT
    CAST(token AS VARCHAR) AS token,
    ROUND(vol_usd, 0) AS vol_usd,
    traders,
    n_trades,
    n_days,
    DATE_DIFF('day', first_ts, last_ts) AS alive_days,
    first_ts,
    last_ts,
    DATE_DIFF('hour', last_ts, CURRENT_TIMESTAMP) AS hours_since_last,
    ROUND(med_trade_usd, 0) AS med_trade_usd,
    CASE
        WHEN vol_usd >= 5000000 AND traders >= 1000 AND n_days >= 14 THEN 'A_5M_1000t_14d'
        WHEN vol_usd >= 1000000 AND traders >= 500  AND n_days >= 7  THEN 'B_1M_500t_7d'
        WHEN vol_usd >= 500000  AND traders >= 300  AND n_days >= 5  THEN 'C_500k_300t_5d'
        ELSE 'D_below'
    END AS tier
FROM token_stats
WHERE vol_usd >= 100000
ORDER BY vol_usd DESC
LIMIT 5000
