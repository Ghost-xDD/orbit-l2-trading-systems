-- dune_bsc_ref_probe.sql — Gate 1 gold-three reference tape.
-- Not the extractor. No universe. No LIMIT 5000.
--
-- Three wallets only, last 60 days, dex.trades on bnb. Force-includes
-- a gold wallet with zero rows. Candidate quotes are BSC WBNB / USDT /
-- USDC plus both native sentinels (0x0 and 0xeee) so a miss is visible.
-- Clip is a wallet-level median buy after the tape. No win-rate column,
-- sort, or gate. Do not invent a skip-from list from this file.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month
),

gold AS (
    SELECT addr
    FROM (
        VALUES
            (0xe90c0a6c84125e82b1f8f5f3167953e73338f964),
            (0x2a16e2aaa49774d4446b1b5732872cf932396b00),
            (0x547dd6e4b0296446837d15776e1d9318ba20824f)
    ) AS t(addr)
),

quotes AS (
    SELECT addr, bucket
    FROM (
        VALUES
            (0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c, 'wbnb'),
            (0x55d398326f99059ff775485246999027b3197955, 'usdt'),
            (0x8ac76a51cc950d9822d68b83fe1ad97b32cd580d, 'usdc'),
            (0x0000000000000000000000000000000000000000, 'native_zero'),
            (0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee, 'native_eee')
    ) AS t(addr, bucket)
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
        t.token_sold_symbol,
        t.token_bought_symbol
    FROM dex.trades t
    CROSS JOIN bounds b
    JOIN gold g ON t.tx_from = g.addr
    WHERE t.blockchain = 'bnb'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
),

legs0 AS (
    SELECT
        t.wallet,
        t.tx_hash,
        t.evt_index,
        t.block_time,
        t.amount_usd,
        t.token_sold_address,
        t.token_bought_address,
        qs.bucket AS sold_bucket,
        qb.bucket AS bought_bucket,
        CASE
            WHEN qs.bucket IS NOT NULL AND qb.bucket IS NULL THEN 'buy'
            WHEN qs.bucket IS NULL AND qb.bucket IS NOT NULL THEN 'sell'
            WHEN qs.bucket IS NULL AND qb.bucket IS NULL THEN 'swap'
        END AS side,
        CASE
            WHEN qs.bucket IS NOT NULL AND qb.bucket IS NULL THEN t.token_bought_address
            WHEN qs.bucket IS NULL AND qb.bucket IS NOT NULL THEN t.token_sold_address
        END AS token
    FROM tape t
    LEFT JOIN quotes qs ON t.token_sold_address = qs.addr
    LEFT JOIN quotes qb ON t.token_bought_address = qb.addr
),

wal AS (
    SELECT
        l.wallet,
        COUNT(DISTINCT l.tx_hash) AS n_txs,
        COUNT(*) AS n_fills,
        COUNT(DISTINCT DATE_TRUNC('day', l.block_time)) AS days_active,
        COUNT(DISTINCT t.tx_to) AS n_to,
        COUNT(DISTINCT CASE WHEN l.side IN ('buy', 'sell') THEN l.token END) AS n_tokens,
        approx_percentile(CASE WHEN l.side = 'buy' THEN l.amount_usd END, 0.5) AS med_buy_usd,
        MIN(l.block_time) AS first_ts,
        MAX(l.block_time) AS last_ts,
        SUM(CASE
            WHEN l.token_sold_address = 0x0000000000000000000000000000000000000000
              OR l.token_bought_address = 0x0000000000000000000000000000000000000000
            THEN 1 ELSE 0 END) AS n_native_zero,
        SUM(CASE
            WHEN l.token_sold_address = 0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee
              OR l.token_bought_address = 0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee
            THEN 1 ELSE 0 END) AS n_native_eee
    FROM legs0 l
    JOIN tape t
      ON l.wallet = t.wallet
     AND l.tx_hash = t.tx_hash
     AND l.evt_index = t.evt_index
    GROUP BY 1
),

lagged AS (
    SELECT
        wallet, token, side, block_time, tx_hash, evt_index,
        LAG(side) OVER (
            PARTITION BY wallet, token
            ORDER BY block_time, tx_hash, evt_index
        ) AS prev_side
    FROM legs0
    WHERE side IN ('buy', 'sell')
      AND token IS NOT NULL
),

numbered AS (
    SELECT
        wallet, token, side, block_time,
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
        MAX(CASE WHEN side = 'sell' THEN block_time END) AS close_ts
    FROM numbered
    WHERE session_id > 0
    GROUP BY 1, 2, 3
),

holds AS (
    SELECT
        wallet,
        approx_percentile(DATE_DIFF('second', open_ts, close_ts), 0.5) AS med_hold_s,
        COUNT(*) AS n_hold_sessions,
        SUM(CASE WHEN DATE_DIFF('second', open_ts, close_ts) <=  60 THEN 1 ELSE 0 END) * 1.0
            / COUNT(*) AS pct_le_60s,
        SUM(CASE WHEN DATE_DIFF('second', open_ts, close_ts) <= 300 THEN 1 ELSE 0 END) * 1.0
            / COUNT(*) AS pct_le_300s
    FROM sessions
    WHERE open_ts IS NOT NULL
      AND close_ts IS NOT NULL
      AND close_ts >= open_ts
    GROUP BY 1
),

tok_hits AS (
    SELECT
        wallet,
        token,
        symbol,
        SUM(n_sold) AS n_as_sold,
        SUM(n_bought) AS n_as_bought
    FROM (
        SELECT
            wallet,
            token_sold_address AS token,
            token_sold_symbol AS symbol,
            1 AS n_sold,
            0 AS n_bought
        FROM tape
        UNION ALL
        SELECT
            wallet,
            token_bought_address AS token,
            token_bought_symbol AS symbol,
            0 AS n_sold,
            1 AS n_bought
        FROM tape
    ) u
    GROUP BY 1, 2, 3
),

quote_keep AS (
    SELECT
        wallet, token, symbol, n_as_sold, n_as_bought,
        ROW_NUMBER() OVER (
            PARTITION BY wallet
            ORDER BY n_as_sold + n_as_bought DESC
        ) AS rk
    FROM tok_hits
    UNION
    SELECT
        h.wallet, h.token, h.symbol, h.n_as_sold, h.n_as_bought,
        0 AS rk
    FROM tok_hits h
    JOIN quotes q ON h.token = q.addr
),

quote_ranked AS (
    SELECT
        wallet, token, symbol, n_as_sold, n_as_bought,
        ROW_NUMBER() OVER (
            PARTITION BY wallet
            ORDER BY n_as_sold + n_as_bought DESC, CAST(token AS VARCHAR)
        ) AS rk
    FROM (
        SELECT DISTINCT wallet, token, symbol, n_as_sold, n_as_bought
        FROM quote_keep
        WHERE rk <= 10 OR rk = 0
    ) d
),

routers AS (
    SELECT
        wallet,
        tx_to,
        COUNT(DISTINCT tx_hash) AS n_router_txs,
        ROW_NUMBER() OVER (
            PARTITION BY wallet
            ORDER BY COUNT(DISTINCT tx_hash) DESC, CAST(tx_to AS VARCHAR)
        ) AS rk
    FROM tape
    GROUP BY 1, 2
),

wallet_rows AS (
    SELECT
        'wallet' AS section,
        CAST(g.addr AS VARCHAR) AS wallet,
        COALESCE(w.n_txs, 0) AS n_txs,
        COALESCE(w.n_fills, 0) AS n_fills,
        COALESCE(w.days_active, 0) AS days_active,
        DATE_DIFF('hour', w.last_ts, CURRENT_TIMESTAMP) AS hours_since_last,
        COALESCE(w.n_to, 0) AS n_to,
        COALESCE(w.n_tokens, 0) AS n_tokens,
        w.med_buy_usd,
        h.med_hold_s,
        COALESCE(h.n_hold_sessions, 0) AS n_hold_sessions,
        h.pct_le_60s,
        h.pct_le_300s,
        COALESCE(w.n_native_zero, 0) AS n_native_zero,
        COALESCE(w.n_native_eee, 0) AS n_native_eee,
        CAST(NULL AS VARCHAR) AS token,
        CAST(NULL AS VARCHAR) AS symbol,
        CAST(NULL AS BIGINT) AS n_as_sold,
        CAST(NULL AS BIGINT) AS n_as_bought,
        CAST(NULL AS VARCHAR) AS tx_to,
        CAST(NULL AS BIGINT) AS n_router_txs,
        CAST(0 AS BIGINT) AS rank_in_section
    FROM gold g
    LEFT JOIN wal w ON g.addr = w.wallet
    LEFT JOIN holds h ON g.addr = h.wallet
),

quote_rows AS (
    SELECT
        'quote' AS section,
        CAST(wallet AS VARCHAR) AS wallet,
        CAST(NULL AS BIGINT) AS n_txs,
        CAST(NULL AS BIGINT) AS n_fills,
        CAST(NULL AS BIGINT) AS days_active,
        CAST(NULL AS BIGINT) AS hours_since_last,
        CAST(NULL AS BIGINT) AS n_to,
        CAST(NULL AS BIGINT) AS n_tokens,
        CAST(NULL AS DOUBLE) AS med_buy_usd,
        CAST(NULL AS DOUBLE) AS med_hold_s,
        CAST(NULL AS BIGINT) AS n_hold_sessions,
        CAST(NULL AS DOUBLE) AS pct_le_60s,
        CAST(NULL AS DOUBLE) AS pct_le_300s,
        CAST(NULL AS BIGINT) AS n_native_zero,
        CAST(NULL AS BIGINT) AS n_native_eee,
        CAST(token AS VARCHAR) AS token,
        CAST(symbol AS VARCHAR) AS symbol,
        n_as_sold,
        n_as_bought,
        CAST(NULL AS VARCHAR) AS tx_to,
        CAST(NULL AS BIGINT) AS n_router_txs,
        CAST(rk AS BIGINT) AS rank_in_section
    FROM quote_ranked
    WHERE rk <= 12
),

router_rows AS (
    SELECT
        'router' AS section,
        CAST(wallet AS VARCHAR) AS wallet,
        CAST(NULL AS BIGINT) AS n_txs,
        CAST(NULL AS BIGINT) AS n_fills,
        CAST(NULL AS BIGINT) AS days_active,
        CAST(NULL AS BIGINT) AS hours_since_last,
        CAST(NULL AS BIGINT) AS n_to,
        CAST(NULL AS BIGINT) AS n_tokens,
        CAST(NULL AS DOUBLE) AS med_buy_usd,
        CAST(NULL AS DOUBLE) AS med_hold_s,
        CAST(NULL AS BIGINT) AS n_hold_sessions,
        CAST(NULL AS DOUBLE) AS pct_le_60s,
        CAST(NULL AS DOUBLE) AS pct_le_300s,
        CAST(NULL AS BIGINT) AS n_native_zero,
        CAST(NULL AS BIGINT) AS n_native_eee,
        CAST(NULL AS VARCHAR) AS token,
        CAST(NULL AS VARCHAR) AS symbol,
        CAST(NULL AS BIGINT) AS n_as_sold,
        CAST(NULL AS BIGINT) AS n_as_bought,
        CAST(tx_to AS VARCHAR) AS tx_to,
        n_router_txs,
        CAST(rk AS BIGINT) AS rank_in_section
    FROM routers
    WHERE rk <= 15
),

out AS (
    SELECT * FROM wallet_rows
    UNION ALL
    SELECT * FROM quote_rows
    UNION ALL
    SELECT * FROM router_rows
)

SELECT
    section,
    wallet,
    n_txs,
    n_fills,
    days_active,
    hours_since_last,
    n_to,
    n_tokens,
    med_buy_usd,
    med_hold_s,
    n_hold_sessions,
    pct_le_60s,
    pct_le_300s,
    n_native_zero,
    n_native_eee,
    token,
    symbol,
    n_as_sold,
    n_as_bought,
    tx_to,
    n_router_txs,
    rank_in_section
FROM out
WHERE 1 = 1
ORDER BY
    CASE section WHEN 'wallet' THEN 1 WHEN 'quote' THEN 2 ELSE 3 END,
    wallet,
    rank_in_section
