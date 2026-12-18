-- dune_grinders_gold_v2.sql — Robinhood universe, WR-gated.
--
-- Supersedes dune_grinders_gold.sql's selection logic. That file's
-- envelope (days_active, n_tokens, scale, quote mix) is still correct —
-- validated in dune_gold_fingerprint.sql and kept unchanged in the
-- `eligible` CTE below. What changed is the FINAL gate.
--
-- dune_gold_discipline.sql (2026-09-11) validated against the 3 golds
-- plus 9 GMGN-rejected candidates from round 1/2:
--   - Shape rails (med_hold_s, pct_le_60s/300s, tx-gap percentiles,
--     spray metrics, clip_cv, loss_concentration, dca_loser_ratio,
--     max_loss_to_clip, worst_day_pnl) DID NOT separate golds from
--     rejects. Several inverted (golds had the widest clip variance
--     and the highest dca_loser_ratio of all 12 wallets). Dropped as
--     hard gates.
--   - Session win rate, split into "closed in the last 30d" vs "closed
--     31-60d ago" and computed the SAME way for every wallet, DID
--     separate them cleanly: golds sat at 0.71-0.90 in both halves,
--     every clean reject sat at 0.43-0.65 in both halves. This is the
--     hard gate below (wr_recent, wr_older).
--   - Round 1's top-20-by-flat-WR queue never exceeded 0.72 — below
--     even 3a13's weaker half (0.707). The 540-row universe's ceiling
--     on a flat 60d WR undersells wallets that are gold-tier when you
--     split by recency. That's why sorting a flat metric and eyeballing
--     top-20 failed twice: the pool's top wasn't actually near gold-tier,
--     and nothing forced a hard floor.
--
-- Also new: pnl_recent floor (kills "too small returns" — 500e case,
-- which had decent WR but ~$300/day). unresolved_cost_share kept from
-- v1 (kills "big unsold losses" — bc3a/4e58 case: mostly-closed WR
-- looks fine while a big bag sits open and underwater).
--
-- Light anti-bot rails kept (med_tx_gap_s, pct_same_second) but loosened
-- from v1 — those were never falsified, just not re-tested here. Not
-- reintroducing the disproven shape rails.
--
-- Expect this to shrink the ~540-row v1 pool by 10-20x. That is the
-- point: the gate should do the work, not a human eyeballing a top-20.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month,
        CURRENT_DATE - INTERVAL '30' DAY AS half_cut
),

gold AS (
    SELECT addr, label
    FROM (
        VALUES
            (0x547dd6e4b0296446837d15776e1d9318ba20824f, '547dd6'),
            (0x2a16e2aaa49774d4446b1b5732872cf932396b00, '2a16'),
            (0x3a1345bc81e8479438234826f52e885f6817e4ef, '3a13')
    ) AS t(addr, label)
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

skip_from AS (
    SELECT addr
    FROM (
        VALUES
            (0x8366a39cc670b4001a1121b8f6a443a643e40951),
            (0xe492912f37c2a4eca45d42dc67548f4c6cd7ce2b),
            (0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc)
    ) AS t(addr)
),

tape AS (
    SELECT
        t.tx_from AS wallet,
        t.tx_to,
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
    LEFT JOIN quotes qs ON t.token_sold_address = qs.addr
    LEFT JOIN quotes qb ON t.token_bought_address = qb.addr
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
      AND t.tx_from NOT IN (SELECT addr FROM skip_from)
),

legs0 AS (
    SELECT
        wallet, tx_to, tx_hash, evt_index, block_time, block_date, amount_usd,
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

wal AS (
    SELECT
        wallet,
        COUNT(*) AS n_fills,
        COUNT(DISTINCT tx_hash) AS n_txs,
        COUNT(DISTINCT block_date) AS days_active,
        COUNT(DISTINCT tx_to) AS n_to,
        COUNT(DISTINCT token) AS n_tokens,
        SUM(CASE WHEN side = 'swap' THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS swap_share,
        SUM(CASE WHEN is_routed     THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS routed_share,
        SUM(CASE WHEN side = 'buy'  THEN 1 ELSE 0 END) AS n_buy_legs,
        SUM(CASE WHEN side = 'sell' THEN 1 ELSE 0 END) AS n_sell_legs,
        SUM(CASE WHEN side = 'buy' AND amount_usd > 0 THEN 1 ELSE 0 END) AS n_priced_buys,
        approx_percentile(
            CASE WHEN side = 'buy' AND amount_usd > 0 THEN amount_usd END, 0.5
        ) AS med_buy_usd,
        SUM(CASE WHEN quote_bucket = 'usdg'   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS usdg_share,
        SUM(CASE WHEN quote_bucket = 'weth'   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS weth_share,
        SUM(CASE WHEN quote_bucket = 'native' THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS native_share,
        SUM(CASE WHEN quote_bucket IS NULL    THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS other_share,
        MAX(block_time) AS last_ts
    FROM legs
    GROUP BY 1
),

-- Unchanged from v1. This is scale/persistence, not quality, and it
-- correctly contains all 3 golds. Not the thing that was broken.
eligible AS (
    SELECT w.*
    FROM wal w
    WHERE
        w.wallet IN (SELECT addr FROM gold)
        OR (
            NOT STARTS_WITH(LOWER(CAST(w.wallet AS VARCHAR)), '0x000000')
            AND w.days_active >= 40
            AND w.n_txs >= 800
            AND w.n_txs < 80000
            AND w.n_tokens >= 200
            AND w.n_to <= 30
            AND w.swap_share <= 0.45
            AND w.n_priced_buys >= 40
            AND w.med_buy_usd BETWEEN 50 AND 350
            AND w.n_sell_legs * 1.0 / NULLIF(w.n_buy_legs, 0) >= 0.55
            AND DATE_DIFF('hour', w.last_ts, CURRENT_TIMESTAMP) <= 336
        )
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

slegs AS (
    SELECT
        l.wallet, l.tx_hash, l.evt_index, l.block_time, l.block_date, l.side,
        l.token, l.token_qty, l.quote_bucket, l.is_routed,
        l.quote_qty * r.usd_per_unit AS quote_usd
    FROM legs l
    JOIN eligible e ON l.wallet = e.wallet
    JOIN qrate r ON l.quote_bucket = r.quote_bucket
    WHERE l.side IN ('buy', 'sell')
      AND NOT l.is_routed
      AND l.token IS NOT NULL
      AND l.token_qty > 0
      AND l.quote_qty > 0
),

etape AS (
    SELECT t.wallet, t.tx_hash, t.block_time, t.block_date
    FROM tape t
    JOIN eligible e ON t.wallet = e.wallet
),

tx_ord AS (
    SELECT
        wallet, tx_hash, block_time,
        LAG(block_time) OVER (
            PARTITION BY wallet
            ORDER BY block_time, tx_hash
        ) AS prev_ts
    FROM (SELECT DISTINCT wallet, tx_hash, block_time FROM etape) d
),

gap_stats AS (
    SELECT
        wallet,
        approx_percentile(gap_s, 0.5) AS med_tx_gap_s
    FROM (
        SELECT wallet, DATE_DIFF('second', prev_ts, block_time) AS gap_s
        FROM tx_ord
        WHERE prev_ts IS NOT NULL
    ) g
    GROUP BY 1
),

same_sec AS (
    SELECT
        wallet,
        SUM(CASE WHEN n_txs > 1 THEN n_txs ELSE 0 END) * 1.0
            / SUM(n_txs) AS pct_same_second
    FROM (
        SELECT wallet, DATE_TRUNC('second', block_time) AS ts, COUNT(DISTINCT tx_hash) AS n_txs
        FROM etape
        GROUP BY 1, 2
    ) s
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
    FROM slegs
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
        MIN(CASE WHEN side = 'buy'  THEN block_time END) AS open_ts,
        MAX(CASE WHEN side = 'sell' THEN block_time END) AS close_ts,
        MAX(CASE WHEN side = 'sell' THEN block_date END) AS close_day,
        SUM(CASE WHEN side = 'buy'  THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out
    FROM numbered
    WHERE session_id > 0
    GROUP BY 1, 2, 3
),

-- The new hard gate. wr_recent / wr_older computed identically, split
-- at 30 days back, resolved (>=80% cost-basis closed) sessions only.
sess_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_sessions,
        SUM(resolved) AS n_resolved,
        SUM(resolved * is_win) AS n_wins,
        SUM(pnl_usd) AS session_pnl_usd,
        SUM(CASE WHEN close_day >= b.half_cut THEN pnl_usd ELSE 0 END) AS pnl_recent,
        SUM(CASE WHEN resolved = 1 AND close_day >= b.half_cut THEN 1 ELSE 0 END) AS n_recent,
        SUM(CASE WHEN resolved = 1 AND close_day >= b.half_cut AND is_win = 1 THEN 1 ELSE 0 END) AS w_recent,
        SUM(CASE WHEN resolved = 1 AND close_day <  b.half_cut THEN 1 ELSE 0 END) AS n_older,
        SUM(CASE WHEN resolved = 1 AND close_day <  b.half_cut AND is_win = 1 THEN 1 ELSE 0 END) AS w_older
    FROM (
        SELECT
            wallet,
            close_day,
            CASE WHEN qty_sold / qty_bought >= 0.80 THEN 1 ELSE 0 END AS resolved,
            CASE WHEN quote_out > quote_in * LEAST(1.0, qty_sold / qty_bought) THEN 1 ELSE 0 END AS is_win,
            quote_out - quote_in * LEAST(1.0, qty_sold / qty_bought) AS pnl_usd
        FROM sessions
        WHERE qty_bought > 0
          AND quote_in   > 0
          AND open_ts IS NOT NULL
    ) j
    CROSS JOIN bounds b
    GROUP BY 1
),

tok_stats AS (
    SELECT
        wallet,
        SUM(CASE WHEN rf < 0.80 THEN quote_in ELSE 0 END) * 1.0
            / NULLIF(SUM(quote_in), 0) AS unresolved_cost_share
    FROM (
        SELECT
            wallet, quote_in,
            qty_sold / qty_bought AS rf
        FROM (
            SELECT
                wallet, token,
                SUM(CASE WHEN side = 'buy'  THEN token_qty ELSE 0 END) AS qty_bought,
                SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
                SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in
            FROM slegs
            GROUP BY 1, 2
        ) tok
        WHERE qty_bought > 0 AND quote_in > 0
    ) tj
    GROUP BY 1
),

gold_buys AS (
    SELECT token, DATE_TRUNC('second', block_time) AS ts
    FROM slegs
    WHERE side = 'buy' AND wallet IN (SELECT addr FROM gold)
),

clone AS (
    SELECT p.wallet, COUNT(*) AS gold_same_second
    FROM slegs p
    JOIN gold_buys g
      ON p.token = g.token
     AND DATE_TRUNC('second', p.block_time) = g.ts
    WHERE p.side = 'buy'
      AND p.wallet NOT IN (SELECT addr FROM gold)
    GROUP BY 1
)

SELECT
    CAST(e.wallet AS VARCHAR) AS wallet,
    e.wallet IN (SELECT addr FROM gold) AS is_gold,
    g.label,
    e.days_active,
    e.n_txs,
    e.n_tokens,
    ROUND(e.med_buy_usd, 2) AS med_buy_usd,
    ROUND(e.weth_share, 4) AS weth_share,
    ROUND(e.usdg_share, 4) AS usdg_share,
    DATE_DIFF('hour', e.last_ts, CURRENT_TIMESTAMP) AS hours_since_last,
    ROUND(gs.med_tx_gap_s, 0) AS med_tx_gap_s,
    ROUND(ssc.pct_same_second, 4) AS pct_same_second,
    COALESCE(ss.n_older, 0) AS n_older,
    ROUND(ss.w_older * 1.0 / NULLIF(ss.n_older, 0), 4) AS wr_older,
    COALESCE(ss.n_recent, 0) AS n_recent,
    ROUND(ss.w_recent * 1.0 / NULLIF(ss.n_recent, 0), 4) AS wr_recent,
    ROUND(ss.pnl_recent, 0) AS pnl_recent,
    ROUND(ss.session_pnl_usd, 0) AS session_pnl_usd,
    ROUND(ts.unresolved_cost_share, 4) AS unresolved_cost_share,
    COALESCE(cl.gold_same_second, 0) AS gold_same_second
FROM eligible e
LEFT JOIN gold      g   ON e.wallet = g.addr
LEFT JOIN gap_stats gs  ON e.wallet = gs.wallet
LEFT JOIN same_sec  ssc ON e.wallet = ssc.wallet
LEFT JOIN sess_stats ss ON e.wallet = ss.wallet
LEFT JOIN tok_stats  ts ON e.wallet = ts.wallet
LEFT JOIN clone      cl ON e.wallet = cl.wallet
WHERE
    e.wallet IN (SELECT addr FROM gold)
    OR (
        COALESCE(ss.n_older, 0)  >= 25
        AND COALESCE(ss.n_recent, 0) >= 25
        AND ss.w_older  * 1.0 / NULLIF(ss.n_older, 0)  >= 0.60
        AND ss.w_recent * 1.0 / NULLIF(ss.n_recent, 0) >= 0.75
        AND COALESCE(ts.unresolved_cost_share, 1) <= 0.15
        AND COALESCE(ss.pnl_recent, 0) >= 5000
        AND COALESCE(cl.gold_same_second, 0) < 8
        AND COALESCE(gs.med_tx_gap_s, 0) >= 20
        AND COALESCE(ssc.pct_same_second, 1) <= 0.15
        -- Farm/wash-trading tell, found in this run's own output: three
        -- wallets (0x4a438c7c.., 0x772890c6.., 0x1e9891b9..) cleared every
        -- gate above with $5.9-6.1M pnl_recent on 54-55k txs / ~270 tokens
        -- (~200-206 txs/token). All three golds sit at 8.8-48 txs/token.
        -- Cap well above the gold ceiling, well below the farm floor.
        AND e.n_txs * 1.0 / NULLIF(e.n_tokens, 0) <= 100
    )
ORDER BY
    CASE WHEN e.wallet IN (SELECT addr FROM gold) THEN 1 ELSE 0 END DESC,
    ss.w_recent * 1.0 / NULLIF(ss.n_recent, 0) DESC
LIMIT 5000
