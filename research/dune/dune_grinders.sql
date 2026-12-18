-- Unlabeled Robinhood grinders (2a16-shaped). No USDG-mix gate.
-- Rank cadence, not $ PnL. Bot caps so 18–26d humans survive LIMIT.
-- Sanity: 0x2a16e2aa…6b00 must appear with is_seed = true.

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
        t.block_date,
        t.amount_usd,
        t.token_sold_address,
        t.token_bought_address,
        COALESCE(q.bucket, 'other') AS sold_bucket
    FROM dex.trades t
    CROSS JOIN bounds b
    LEFT JOIN quotes q
        ON t.token_sold_address = q.addr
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

scored AS (
    SELECT
        a.*,
        a.wallet = 0x2a16e2aaa49774d4446b1b5732872cf932396b00 AS is_seed,
        ABS(a.usdg_share   - COALESCE(s.usdg_share,   0.70))
      + ABS(a.weth_share   - COALESCE(s.weth_share,   0.20))
      + ABS(a.native_share - COALESCE(s.native_share, 0.10))
      + ABS(a.other_share  - COALESCE(s.other_share,  0.00)) AS fund_l1,
        NOT STARTS_WITH(LOWER(CAST(a.wallet AS VARCHAR)), '0x000000')
        AND a.days_active >= 18
        AND a.n_txs >= 80
        AND a.n_txs < 3000
        AND a.n_tokens >= 15
        AND a.n_to < 20 AS passes_gates
    FROM agg a
    LEFT JOIN seed_mix s ON TRUE
)

SELECT
    CAST(wallet AS VARCHAR) AS wallet,
    is_seed,
    passes_gates,
    days_active,
    n_txs,
    n_fills,
    n_tokens,
    n_to,
    ROUND(med_clip_usd, 2) AS med_clip_usd,
    ROUND(avg_clip_usd, 2) AS avg_clip_usd,
    ROUND(volume_usd, 0)   AS volume_usd,
    ROUND(usdg_share, 3)   AS usdg_share,
    ROUND(weth_share, 3)   AS weth_share,
    ROUND(native_share, 3) AS native_share,
    ROUND(other_share, 3)  AS other_share,
    ROUND(fund_l1, 3)     AS fund_l1
FROM scored
WHERE passes_gates OR is_seed
ORDER BY
    is_seed DESC,
    days_active DESC,
    n_txs DESC
LIMIT 5000
