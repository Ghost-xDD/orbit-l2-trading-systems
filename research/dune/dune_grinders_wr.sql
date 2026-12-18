-- Unlabeled Robinhood grinders + session WR / hold / clone.
-- Cadence + bot caps, no USDG mix gate. Dune WR is a COLUMN, not the sort.
-- Style gates (except seed): hold 3m–6h, ≥8 closed sessions, ≥200 txs,
-- ≤25% sub-60s flips, clone < 3. Rank days × txs.
-- Sanity: seed is row 1, is_seed = true. Dune WR ≠ GMGN WR (seed ~52% here
-- vs ~86% on GMGN) — do not filter or sort on wr30.
--
-- Session ≈ score.py reconstruct. Win = sell_usd > buy_usd (Dune USD, noisy).
-- Clone = same UTC second + same token as a seed buy.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '30' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '30' DAY) AS start_month
),

quotes AS (
    SELECT addr, bucket
    FROM (
        VALUES
            (0x5fc5360d0400a0fd4f2af552add042d716f1d168, 'usdg'),
            (0x0bd7d308f8e1639fab988df18a8011f41eacad73, 'weth'),
            (0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee, 'native')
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
        t.tx_from,
        t.tx_to,
        t.tx_hash,
        t.block_time,
        t.block_date,
        t.amount_usd,
        t.token_sold_address,
        t.token_bought_address,
        COALESCE(qs.bucket, 'other') AS sold_bucket,
        COALESCE(qb.bucket, 'other') AS bought_bucket
    FROM dex.trades t
    CROSS JOIN bounds b
    LEFT JOIN quotes qs
        ON t.token_sold_address = qs.addr
    LEFT JOIN quotes qb
        ON t.token_bought_address = qb.addr
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
      AND t.amount_usd BETWEEN 10 AND 150
      AND t.tx_from NOT IN (SELECT addr FROM skip_from)
),

agg AS (
    SELECT
        tx_from AS wallet,
        COUNT(*) AS n_fills,
        COUNT(DISTINCT tx_hash) AS n_txs,
        COUNT(DISTINCT block_date) AS days_active,
        COUNT(DISTINCT tx_to) AS n_to,
        COUNT(DISTINCT
            CASE
                WHEN sold_bucket IN ('usdg', 'weth', 'native') THEN token_bought_address
                ELSE token_sold_address
            END
        ) AS n_tokens,
        approx_percentile(amount_usd, 0.5) AS med_clip_usd,
        AVG(amount_usd) AS avg_clip_usd,
        SUM(amount_usd) AS volume_usd,
        SUM(CASE WHEN sold_bucket = 'usdg'   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS usdg_share,
        SUM(CASE WHEN sold_bucket = 'weth'   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS weth_share,
        SUM(CASE WHEN sold_bucket = 'native' THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS native_share,
        SUM(CASE WHEN sold_bucket = 'other'  THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS other_share
    FROM tape
    GROUP BY 1
),

seed_mix AS (
    SELECT usdg_share, weth_share, native_share, other_share
    FROM agg
    WHERE wallet = 0x2a16e2aaa49774d4446b1b5732872cf932396b00
),

eligible AS (
    SELECT
        a.*,
        a.wallet = 0x2a16e2aaa49774d4446b1b5732872cf932396b00 AS is_seed,
        ABS(a.usdg_share   - COALESCE(s.usdg_share,   0.70))
      + ABS(a.weth_share   - COALESCE(s.weth_share,   0.20))
      + ABS(a.native_share - COALESCE(s.native_share, 0.10))
      + ABS(a.other_share  - COALESCE(s.other_share,  0.00)) AS fund_l1
    FROM agg a
    LEFT JOIN seed_mix s ON TRUE
    WHERE
        a.wallet = 0x2a16e2aaa49774d4446b1b5732872cf932396b00
        OR (
            NOT STARTS_WITH(LOWER(CAST(a.wallet AS VARCHAR)), '0x000000')
            AND a.days_active >= 18
            AND a.n_txs >= 80
            AND a.n_txs < 3000
            AND a.n_tokens >= 15
            AND a.n_to < 20
        )
),

labeled AS (
    SELECT
        t.tx_from AS wallet,
        t.tx_hash,
        t.block_time,
        t.amount_usd,
        CASE
            WHEN t.sold_bucket IN ('usdg', 'weth', 'native')
             AND t.bought_bucket = 'other'
                THEN t.token_bought_address
            WHEN t.bought_bucket IN ('usdg', 'weth', 'native')
             AND t.sold_bucket = 'other'
                THEN t.token_sold_address
        END AS token,
        CASE
            WHEN t.sold_bucket IN ('usdg', 'weth', 'native')
             AND t.bought_bucket = 'other'
                THEN 'buy'
            WHEN t.bought_bucket IN ('usdg', 'weth', 'native')
             AND t.sold_bucket = 'other'
                THEN 'sell'
        END AS side
    FROM tape t
    INNER JOIN eligible e
        ON t.tx_from = e.wallet
),

legs AS (
    SELECT
        wallet,
        token,
        tx_hash,
        block_time,
        amount_usd,
        side,
        LAG(side) OVER (
            PARTITION BY wallet, token
            ORDER BY block_time, tx_hash
        ) AS prev_side
    FROM labeled
    WHERE token IS NOT NULL
      AND side IS NOT NULL
),

numbered AS (
    SELECT
        wallet,
        token,
        tx_hash,
        block_time,
        amount_usd,
        side,
        SUM(
            CASE
                WHEN side = 'buy' AND COALESCE(prev_side, 'sell') = 'sell' THEN 1
                ELSE 0
            END
        ) OVER (
            PARTITION BY wallet, token
            ORDER BY block_time, tx_hash
            ROWS UNBOUNDED PRECEDING
        ) AS session_id
    FROM legs
),

sessions AS (
    SELECT
        wallet,
        token,
        session_id,
        MIN(CASE WHEN side = 'buy'  THEN block_time END) AS open_ts,
        MAX(CASE WHEN side = 'sell' THEN block_time END) AS close_ts,
        SUM(CASE WHEN side = 'buy'  THEN amount_usd ELSE 0 END) AS buy_usd,
        SUM(CASE WHEN side = 'sell' THEN amount_usd ELSE 0 END) AS sell_usd
    FROM numbered
    WHERE session_id > 0
    GROUP BY 1, 2, 3
),

closed AS (
    SELECT
        wallet,
        buy_usd,
        sell_usd,
        DATE_DIFF('second', open_ts, close_ts) AS hold_s,
        sell_usd > buy_usd AS is_win
    FROM sessions
    WHERE close_ts IS NOT NULL
      AND sell_usd > 0
      AND open_ts IS NOT NULL
),

session_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_closed,
        SUM(CASE WHEN is_win THEN 1 ELSE 0 END) AS n_wins,
        SUM(CASE WHEN is_win THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS wr30,
        approx_percentile(hold_s, 0.5) AS med_hold_s,
        SUM(CASE WHEN hold_s <= 60  THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_le_60s,
        SUM(CASE WHEN hold_s <= 300 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_le_300s,
        SUM(sell_usd - buy_usd) AS session_pnl_usd
    FROM closed
    GROUP BY 1
),

open_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_sessions,
        SUM(CASE WHEN close_ts IS NULL OR sell_usd = 0 THEN 1 ELSE 0 END) AS n_open_bags
    FROM sessions
    GROUP BY 1
),

seed_buys AS (
    SELECT DISTINCT
        token,
        DATE_TRUNC('second', block_time) AS ts
    FROM labeled
    WHERE wallet = 0x2a16e2aaa49774d4446b1b5732872cf932396b00
      AND side = 'buy'
      AND token IS NOT NULL
),

clone AS (
    SELECT
        l.wallet,
        COUNT(*) AS clone_overlap
    FROM labeled l
    INNER JOIN seed_buys b
        ON l.token = b.token
       AND DATE_TRUNC('second', l.block_time) = b.ts
    WHERE l.side = 'buy'
      AND l.wallet <> 0x2a16e2aaa49774d4446b1b5732872cf932396b00
    GROUP BY 1
)

SELECT
    CAST(e.wallet AS VARCHAR) AS wallet,
    e.is_seed,
    COALESCE(ss.n_closed, 0) >= 8
        AND ss.med_hold_s BETWEEN 180 AND 21600
        AND COALESCE(ss.pct_le_60s, 1) <= 0.25
        AND e.n_txs >= 200
        AND COALESCE(cl.clone_overlap, 0) < 3 AS looks_grinder,
    e.days_active,
    e.n_txs,
    e.n_fills,
    e.n_tokens,
    e.n_to,
    COALESCE(os.n_sessions, 0) AS n_sessions,
    COALESCE(ss.n_closed, 0) AS n_closed,
    COALESCE(os.n_open_bags, 0) AS n_open_bags,
    ROUND(ss.wr30, 3) AS wr30,
    ROUND(ss.med_hold_s, 0) AS med_hold_s,
    ROUND(ss.pct_le_60s, 3) AS pct_le_60s,
    ROUND(ss.pct_le_300s, 3) AS pct_le_300s,
    COALESCE(cl.clone_overlap, 0) AS clone_overlap,
    ROUND(e.med_clip_usd, 2) AS med_clip_usd,
    ROUND(e.usdg_share, 3) AS usdg_share,
    ROUND(e.weth_share, 3) AS weth_share,
    ROUND(e.native_share, 3) AS native_share,
    ROUND(e.other_share, 3) AS other_share,
    ROUND(e.fund_l1, 3) AS fund_l1,
    ROUND(ss.session_pnl_usd, 0) AS session_pnl_usd
FROM eligible e
LEFT JOIN session_stats ss
    ON e.wallet = ss.wallet
LEFT JOIN open_stats os
    ON e.wallet = os.wallet
LEFT JOIN clone cl
    ON e.wallet = cl.wallet
WHERE
    e.is_seed
    OR (
        COALESCE(ss.n_closed, 0) >= 8
        AND ss.med_hold_s BETWEEN 180 AND 21600
        AND COALESCE(ss.pct_le_60s, 1) <= 0.25
        AND e.n_txs >= 200
        AND COALESCE(cl.clone_overlap, 0) < 3
    )
ORDER BY
    e.is_seed DESC,
    e.days_active DESC,
    e.n_txs DESC
LIMIT 5000
