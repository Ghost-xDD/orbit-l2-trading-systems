-- dune_gold_daily_pnl.sql — gold vs lumpy reject, daily PnL.
--
-- Not a universe. Four wallets only:
--   golds 547dd6 / 2a16 / 3a13
--   reject 0x6f5e2a95… (operator: one day -$20k)
--
-- Question: do the golds ever print a day like that, or is worst-day
-- a new rail the 60d shape envelope never had?
--
-- Pass: four rows, all n_days > 0. Then compare min_day_pnl.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month
),

wallets AS (
    SELECT addr, label, is_gold
    FROM (
        VALUES
            (0x547dd6e4b0296446837d15776e1d9318ba20824f, '547dd6', true),
            (0x2a16e2aaa49774d4446b1b5732872cf932396b00, '2a16', true),
            (0x3a1345bc81e8479438234826f52e885f6817e4ef, '3a13', true),
            (0x6f5e2a95f8124bdb413a07d4ef1920bffa791f72, '6f5e_reject', false)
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
        l.side, l.token, l.token_qty, l.quote_bucket,
        l.quote_qty * r.usd_per_unit AS quote_usd
    FROM legs l
    JOIN qrate r ON l.quote_bucket = r.quote_bucket
    WHERE l.side IN ('buy', 'sell')
      AND NOT l.is_routed
      AND l.token IS NOT NULL
      AND l.token_qty > 0
      AND l.quote_qty > 0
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
        SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END)
            / NULLIF(SUM(CASE WHEN side = 'buy' THEN token_qty ELSE 0 END), 0) AS resolved_frac
    FROM numbered
    WHERE session_id > 0
    GROUP BY 1, 2, 3
),

-- Attribute PnL to the close day. Open bags that never sell do not
-- book a day. That matches "huge realized loss day", not unsold bags.
day_pnl AS (
    SELECT
        wallet,
        close_day AS day,
        SUM(quote_out - quote_in * LEAST(1.0, resolved_frac)) AS pnl_usd,
        COUNT(*) AS n_closed
    FROM sessions
    WHERE close_day IS NOT NULL
      AND quote_in > 0
      AND resolved_frac >= 0.80
    GROUP BY 1, 2
)

SELECT
    w.label,
    CAST(w.addr AS VARCHAR) AS wallet,
    w.is_gold,
    COUNT(*) AS n_days,
    ROUND(SUM(d.pnl_usd), 0) AS pnl_60d,
    ROUND(approx_percentile(d.pnl_usd, 0.5), 0) AS med_day_pnl,
    ROUND(approx_percentile(d.pnl_usd, 0.1), 0) AS p10_day_pnl,
    ROUND(MIN(d.pnl_usd), 0) AS min_day_pnl,
    ROUND(MAX(d.pnl_usd), 0) AS max_day_pnl,
    ROUND(SUM(CASE WHEN d.pnl_usd < 0 THEN 1 ELSE 0 END) * 1.0 / COUNT(*), 3) AS pct_red_days,
    ROUND(SUM(CASE WHEN d.pnl_usd <= -5000 THEN 1 ELSE 0 END) * 1.0 / COUNT(*), 3) AS pct_days_le_minus5k,
    ROUND(SUM(CASE WHEN d.pnl_usd <= -10000 THEN 1 ELSE 0 END) * 1.0 / COUNT(*), 3) AS pct_days_le_minus10k
FROM wallets w
LEFT JOIN day_pnl d ON w.addr = d.wallet
GROUP BY w.label, w.addr, w.is_gold
ORDER BY w.is_gold DESC, w.label
