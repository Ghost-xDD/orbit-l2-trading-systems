-- dune_fifo_universe.sql — Robinhood FIFO first-sell FEATURE EXTRACTOR.
--
-- Emits features only. No WR gate, no WR sort. shortlist_fifo.py decides.
-- Spec: docs/superpowers/specs/2026-09-12-mirror-n1-1c66-leader-hunt-design.md
--
-- Not the 2a16 hunter. No lane C, no anchors, no clone_overlap.
-- Fingerprint (2026-09-12 CSV): 1c66 n_txs 12803, n_to 1 (100% GMGN
-- router 0x65050a9b…), med_dt_first_sell 248s, pct_first_sell_le_5s 0.111,
-- med_first_clip_usd 294. Recency and clip are columns, not WHERE.
-- n_to is a column (v2's n_to < 40 would be fine for this seed, but
-- other FIFO wallets may hit many tos; do not copy that gate).
--
-- Finding 8: v1 used `amount_usd BETWEEN 10 AND 150` on the tape and
-- deleted winning sell legs before judgement. Tape here is unfiltered.
-- Native ETH on this chain is 0x0, not 0xeee.
--
-- Seed bypass: 0x1c66ae54d5e4ee86980c90edbc55ddb29161b4ea must appear.
-- Do not paste the export into roster.json.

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
        l.wallet, l.tx_hash, l.evt_index, l.tx_to, l.block_time, l.side, l.token,
        l.token_qty, l.quote_bucket, l.amount_usd,
        l.quote_qty * r.usd_per_unit AS quote_usd
    FROM legs l
    JOIN qrate r ON l.quote_bucket = r.quote_bucket
    WHERE l.side IN ('buy', 'sell')
      AND NOT l.is_routed
      AND l.token IS NOT NULL
      AND l.token_qty > 0
      AND l.quote_qty > 0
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
        SUM(CASE WHEN side = 'buy' AND amount_usd > 0 THEN 1 ELSE 0 END) AS n_priced_buys,
        SUM(CASE WHEN side = 'buy'  THEN 1 ELSE 0 END) AS n_buy_legs,
        SUM(CASE WHEN side = 'sell' THEN 1 ELSE 0 END) AS n_sell_legs,
        approx_percentile(
            CASE WHEN side = 'buy' AND amount_usd > 0 THEN amount_usd END, 0.5
        ) AS med_buy_usd,
        MAX(block_time) AS last_ts
    FROM legs
    GROUP BY 1
),

eligible AS (
    SELECT w.*
    FROM wal w
    WHERE
        w.wallet = 0x1c66ae54d5e4ee86980c90edbc55ddb29161b4ea
        OR (
            NOT STARTS_WITH(LOWER(CAST(w.wallet AS VARCHAR)), '0x000000')
            AND w.days_active >= 18
            AND w.n_txs >= 160
            AND w.n_txs < 16000
            AND w.n_tokens >= 15
            AND w.swap_share <= 0.50
            AND w.n_priced_buys >= 20
        )
),

lagged AS (
    SELECT
        p.wallet, p.token, p.side, p.block_time, p.tx_hash, p.evt_index, p.tx_to,
        p.token_qty, p.quote_usd, p.amount_usd,
        LAG(p.side) OVER (
            PARTITION BY p.wallet, p.token
            ORDER BY p.block_time, p.tx_hash, p.evt_index
        ) AS prev_side
    FROM priced p
    JOIN eligible e ON p.wallet = e.wallet
),

numbered AS (
    SELECT
        wallet, token, side, block_time, tx_hash, evt_index, tx_to,
        token_qty, quote_usd, amount_usd,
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

buys AS (
    SELECT
        wallet, token, session_id, block_time, tx_to, quote_usd, amount_usd,
        ROW_NUMBER() OVER (
            PARTITION BY wallet, token, session_id
            ORDER BY block_time, tx_hash, evt_index
        ) AS buy_rn
    FROM numbered
    WHERE side = 'buy'
      AND session_id > 0
),

sells AS (
    SELECT
        wallet, token, session_id, block_time,
        ROW_NUMBER() OVER (
            PARTITION BY wallet, token, session_id
            ORDER BY block_time, tx_hash, evt_index
        ) AS sell_rn
    FROM numbered
    WHERE side = 'sell'
      AND session_id > 0
),

clips AS (
    SELECT
        b.wallet,
        CASE
            WHEN b.amount_usd > 0 THEN b.amount_usd
            ELSE b.quote_usd
        END AS first_clip_usd,
        DATE_DIFF('second', b.block_time, s.block_time) AS dt_first_sell,
        DATE_DIFF('second', b.block_time, a.block_time) AS dt_first_add,
        CASE
            WHEN a.block_time IS NOT NULL AND a.block_time < s.block_time
            THEN 1 ELSE 0
        END AS spray_before_sell
    FROM buys b
    JOIN sells s
      ON b.wallet = s.wallet
     AND b.token = s.token
     AND b.session_id = s.session_id
     AND s.sell_rn = 1
    LEFT JOIN buys a
      ON b.wallet = a.wallet
     AND b.token = a.token
     AND b.session_id = a.session_id
     AND a.buy_rn = 2
    WHERE b.buy_rn = 1
),

clip_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_first_sell_sessions,
        approx_percentile(first_clip_usd, 0.5) AS med_first_clip_usd,
        approx_percentile(dt_first_sell, 0.5) AS med_dt_first_sell,
        SUM(CASE WHEN dt_first_sell <= 5   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_first_sell_le_5s,
        SUM(CASE WHEN dt_first_sell <= 300 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_first_sell_le_300s,
        approx_percentile(dt_first_add, 0.5) AS med_dt_first_add,
        SUM(spray_before_sell) * 1.0 / COUNT(*) AS pct_spray_before_first_sell,
        SUM(CASE WHEN dt_first_add IS NOT NULL AND dt_first_add <= 3 THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN dt_first_add IS NOT NULL THEN 1 ELSE 0 END), 0) AS pct_add_le_3s
    FROM clips
    GROUP BY 1
),

routers AS (
    SELECT
        t.wallet,
        t.tx_to,
        COUNT(DISTINCT t.tx_hash) AS n_txs,
        ROW_NUMBER() OVER (
            PARTITION BY t.wallet
            ORDER BY COUNT(DISTINCT t.tx_hash) DESC, CAST(t.tx_to AS VARCHAR)
        ) AS rk
    FROM tape t
    JOIN eligible e ON t.wallet = e.wallet
    GROUP BY 1, 2
),

router_top AS (
    SELECT
        r1.wallet,
        CAST(r1.tx_to AS VARCHAR) AS top1_to,
        r1.n_txs AS top1_n,
        CAST(r2.tx_to AS VARCHAR) AS top2_to,
        r2.n_txs AS top2_n,
        CAST(r3.tx_to AS VARCHAR) AS top3_to,
        r3.n_txs AS top3_n
    FROM routers r1
    LEFT JOIN routers r2 ON r1.wallet = r2.wallet AND r2.rk = 2
    LEFT JOIN routers r3 ON r1.wallet = r3.wallet AND r3.rk = 3
    WHERE r1.rk = 1
)

SELECT
    CAST(s.wallet AS VARCHAR) AS wallet,
    s.wallet = 0x1c66ae54d5e4ee86980c90edbc55ddb29161b4ea AS is_seed,
    w.days_active,
    w.n_txs,
    w.n_fills,
    w.n_tokens,
    w.n_to,
    ROUND(w.swap_share, 4) AS swap_share,
    ROUND(w.routed_share, 4) AS routed_share,
    ROUND(w.med_buy_usd, 2) AS med_buy_usd,
    DATE_DIFF('hour', w.last_ts, CURRENT_TIMESTAMP) AS hours_since_last,
    COALESCE(cs.n_first_sell_sessions, 0) AS n_first_sell_sessions,
    ROUND(cs.med_first_clip_usd, 2) AS med_first_clip_usd,
    ROUND(cs.med_dt_first_sell, 0) AS med_dt_first_sell,
    ROUND(cs.pct_first_sell_le_5s, 4) AS pct_first_sell_le_5s,
    ROUND(cs.pct_first_sell_le_300s, 4) AS pct_first_sell_le_300s,
    ROUND(cs.med_dt_first_add, 0) AS med_dt_first_add,
    ROUND(cs.pct_spray_before_first_sell, 4) AS pct_spray_before_first_sell,
    ROUND(cs.pct_add_le_3s, 4) AS pct_add_le_3s,
    rt.top1_to,
    ROUND(rt.top1_n * 1.0 / NULLIF(w.n_txs, 0), 4) AS top1_share
FROM eligible s
JOIN wal w ON s.wallet = w.wallet
LEFT JOIN clip_stats cs ON s.wallet = cs.wallet
LEFT JOIN router_top rt ON s.wallet = rt.wallet
WHERE
    s.wallet = 0x1c66ae54d5e4ee86980c90edbc55ddb29161b4ea
    OR w.n_txs >= 400
ORDER BY
    is_seed DESC,
    w.days_active DESC,
    w.n_txs DESC
LIMIT 5000
