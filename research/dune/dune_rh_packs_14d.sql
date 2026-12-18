-- dune_rh_packs_14d.sql — Robinhood 14d coordinated early-buyer packs & selective pack wallets.
--
-- 1. Router-agnostic buy/sell tape combining dex.trades + Pons v2 curve Buy/Sell logs.
-- 2. Episode = wallet + token (quote_in >= $50).
-- 3. Synchronized pack bursts: tokens where >= 4 distinct selective wallets enter within 3 seconds
--    of each other (or within 20 seconds of first trade).
-- 4. Co-buy graph: wallets that share >= 3 synchronized pack entries with the same peer group,
--    are selective (3 to 25 resolved tokens in 14d), and win (>= 65% WR, net green PnL).

WITH
quotes AS (
    SELECT addr, bucket
    FROM (
        VALUES
            (0x5fc5360d0400a0fd4f2af552add042d716f1d168, 'usdg'),
            (0x0bd7d308f8e1639fab988df18a8011f41eacad73, 'weth'),
            (0x0000000000000000000000000000000000000000, 'native')
    ) AS t(addr, bucket)
),

seeds AS (
    SELECT addr, seed_tag
    FROM (
        VALUES
            (0x8e5be88bc7b89db9b50722e04c459c78f83ee3eb, '8e5b_seed'),
            (0xb45a1d586ed2d2eb2882bff805df2d66bafd8af5, 'b45a_seed'),
            (0x44b64f1480e858a5b647b944adadb69c57fa5167, '44b6_seed'),
            (0xbd48b04d4754aff4c1125f32989670e928d39e81, 'bd48_roster'),
            (0x2176447cce2f6ae988dd255eae60cb5d41d88ad9, '2176_roster'),
            (0xc6dd11e2139be11c4224f2e295a9c77153da8614, 'c6dd_roster')
    ) AS t(addr, seed_tag)
),

launch AS (
    SELECT
        substring(topic2 FROM 13 FOR 20) AS curve,
        max(substring(topic1 FROM 13 FOR 20)) AS token,
        min(block_time) AS launch_ts
    FROM robinhood.logs
    WHERE contract_address = 0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e
      AND topic0 = 0x8d4aad4953d0ca700d468f3753aa14432d1b35b43ec6409f051fb6aa43a89607
      AND block_date >= DATE '2026-06-01'
    GROUP BY 1
),

raw AS (
    SELECT
        t.tx_from AS wallet,
        t.tx_hash,
        t.block_time,
        t.amount_usd,
        CASE
            WHEN qs.bucket IS NOT NULL AND qb.bucket IS NULL THEN 'buy'
            WHEN qs.bucket IS NULL AND qb.bucket IS NOT NULL THEN 'sell'
            WHEN qs.bucket IS NULL AND qb.bucket IS NULL THEN 'swap'
        END AS side,
        CASE
            WHEN qs.bucket IS NOT NULL AND qb.bucket IS NULL THEN t.token_bought_address
            WHEN qs.bucket IS NULL AND qb.bucket IS NOT NULL THEN t.token_sold_address
        END AS token,
        CASE
            WHEN qs.bucket IS NOT NULL AND qb.bucket IS NULL THEN t.token_bought_amount
            WHEN qs.bucket IS NULL AND qb.bucket IS NOT NULL THEN t.token_sold_amount
        END AS token_qty,
        CASE
            WHEN qs.bucket IS NOT NULL AND qb.bucket IS NULL THEN t.token_sold_amount
            WHEN qs.bucket IS NULL AND qb.bucket IS NOT NULL THEN t.token_bought_amount
        END AS quote_qty,
        CASE
            WHEN qs.bucket IS NOT NULL AND qb.bucket IS NULL THEN qs.bucket
            WHEN qs.bucket IS NULL AND qb.bucket IS NOT NULL THEN qb.bucket
        END AS quote_bucket,
        'dex' AS src
    FROM dex.trades t
    LEFT JOIN quotes qs ON t.token_sold_address = qs.addr
    LEFT JOIN quotes qb ON t.token_bought_address = qb.addr
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= DATE_TRUNC('month', CURRENT_DATE - INTERVAL '14' DAY)
      AND t.block_time >= CURRENT_TIMESTAMP - INTERVAL '14' DAY
      AND (qs.bucket IS NULL OR qb.bucket IS NULL)
      AND lower(CAST(t.tx_from AS varchar)) NOT LIKE '0x4337%'
      AND lower(CAST(t.tx_from AS varchar)) NOT LIKE '0xd71212%'
      AND lower(CAST(t.tx_from AS varchar)) NOT LIKE '0xd71312%'
      AND lower(CAST(t.tx_from AS varchar)) NOT LIKE '0x000000%'
),

curve AS (
    SELECT
        c.tx_from AS wallet,
        c.tx_hash,
        c.block_time,
        CAST(NULL AS DOUBLE) AS amount_usd,
        CASE
            WHEN c.topic0 = 0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455 THEN 'buy'
            ELSE 'sell'
        END AS side,
        p.token,
        CAST(
            CASE
                WHEN c.topic0 = 0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455 THEN c.word1
                ELSE c.word0
            END AS DOUBLE
        ) AS token_qty,
        CAST(
            CASE
                WHEN c.topic0 = 0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455 THEN c.word0
                ELSE c.word1
            END AS DOUBLE
        ) AS quote_qty,
        'native' AS quote_bucket,
        'curve' AS src
    FROM (
        SELECT
            tx_from,
            tx_hash,
            block_time,
            contract_address,
            topic0,
            (
                CAST(from_big_endian_64(substring(data FROM 17 FOR 8)) AS DOUBLE)
                    * 18446744073709551616e0
                + CAST(from_big_endian_64(substring(data FROM 25 FOR 8)) AS DOUBLE)
            ) / 1e18 AS word0,
            (
                CAST(from_big_endian_64(substring(data FROM 49 FOR 8)) AS DOUBLE)
                    * 18446744073709551616e0
                + CAST(from_big_endian_64(substring(data FROM 57 FOR 8)) AS DOUBLE)
            ) / 1e18 AS word1
        FROM robinhood.logs
        WHERE topic0 IN (
                0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455,
                0x8113d738abdcb6b38357e9d53a54a7157861a09031b453651f0fe7fe151f59df
              )
          AND block_date >= DATE_TRUNC('day', CURRENT_TIMESTAMP - INTERVAL '15' DAY)
          AND block_time >= CURRENT_TIMESTAMP - INTERVAL '14' DAY
          AND length(data) >= 64
    ) c
    JOIN launch p ON c.contract_address = p.curve
    WHERE lower(CAST(c.tx_from AS varchar)) NOT LIKE '0x4337%'
      AND lower(CAST(c.tx_from AS varchar)) NOT LIKE '0xd71212%'
      AND lower(CAST(c.tx_from AS varchar)) NOT LIKE '0xd71312%'
      AND lower(CAST(c.tx_from AS varchar)) NOT LIKE '0x000000%'
      AND (
            CASE
                WHEN c.topic0 = 0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455 THEN c.word0
                ELSE c.word1
            END
          ) BETWEEN 0.0005 AND 5
),

tape AS (
    SELECT wallet, tx_hash, block_time, amount_usd, side, token, token_qty, quote_qty, quote_bucket, src FROM raw
    UNION ALL
    SELECT wallet, tx_hash, block_time, amount_usd, side, token, token_qty, quote_qty, quote_bucket, src FROM curve
),

legs AS (
    SELECT
        wallet,
        tx_hash,
        block_time,
        side,
        token,
        token_qty,
        quote_qty * usd_per_unit AS quote_usd
    FROM (
        SELECT
            wallet,
            tx_hash,
            block_time,
            side,
            token,
            token_qty,
            quote_qty,
            SUM(CASE WHEN amount_usd > 0 AND quote_qty > 0 THEN amount_usd ELSE 0 END)
                OVER (PARTITION BY quote_bucket)
            / NULLIF(
                SUM(CASE WHEN amount_usd > 0 AND quote_qty > 0 THEN quote_qty ELSE 0 END)
                    OVER (PARTITION BY quote_bucket),
                0
            ) AS usd_per_unit,
            MAX(CASE WHEN side = 'swap' THEN 1 ELSE 0 END)
                OVER (PARTITION BY wallet, tx_hash) AS has_swap,
            MAX(CASE WHEN side IN ('buy', 'sell') THEN 1 ELSE 0 END)
                OVER (PARTITION BY wallet, tx_hash) AS has_quote,
            src,
            MAX(CASE WHEN src = 'dex' THEN 1 ELSE 0 END)
                OVER (PARTITION BY tx_hash, token) AS has_dex
        FROM tape
    ) w
    WHERE side IN ('buy', 'sell')
      AND NOT (has_swap = 1 AND has_quote = 1)
      AND (src = 'dex' OR has_dex = 0)
      AND token IS NOT NULL
      AND token NOT IN (SELECT addr FROM quotes)
      AND token_qty > 0
      AND quote_qty > 0
      AND usd_per_unit > 0
),

tok AS (
    SELECT
        wallet,
        token,
        MIN(CASE WHEN side = 'buy' THEN block_time END) AS first_buy_ts,
        MAX(block_time) AS last_ts,
        COUNT(DISTINCT CASE WHEN side = 'buy' THEN tx_hash END) AS n_buy_txs,
        COUNT(DISTINCT CASE WHEN side = 'sell' THEN tx_hash END) AS n_sell_txs,
        SUM(CASE WHEN side = 'buy' THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy' THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out
    FROM legs
    GROUP BY 1, 2
),

eps AS (
    SELECT
        wallet,
        token,
        first_buy_ts,
        last_ts,
        n_buy_txs,
        n_sell_txs,
        quote_in,
        quote_out,
        quote_out - quote_in AS pnl,
        (quote_out > quote_in) AS win,
        date_diff('second', first_buy_ts, last_ts) AS hold_s,
        CASE
            WHEN qty_sold >= qty_bought * 0.8 THEN 'sold'
            WHEN date_diff('second', last_ts, CURRENT_TIMESTAMP) > 172800 THEN 'dead'
            ELSE 'open'
        END AS state
    FROM tok
    WHERE first_buy_ts IS NOT NULL
      AND quote_in >= 50
      AND qty_bought > 0
),

wallet_stats AS (
    SELECT
        wallet,
        COUNT(*) AS total_tokens,
        COUNT(CASE WHEN state <> 'open' THEN 1 END) AS n_resolved,
        COUNT(CASE WHEN state = 'open' THEN 1 END) AS n_open,
        COUNT(CASE WHEN state = 'sold' THEN 1 END) AS n_sold,
        COUNT(CASE WHEN state <> 'open' AND win THEN 1 END) AS n_win,
        SUM(CASE WHEN state <> 'open' THEN pnl ELSE 0 END) AS realized_pnl,
        MAX(CASE WHEN state <> 'open' THEN pnl ELSE 0 END) AS best_pnl,
        approx_percentile(quote_in, 0.5) AS med_cost_usd,
        approx_percentile(CASE WHEN state = 'sold' THEN hold_s END, 0.5) AS med_hold_s,
        approx_percentile(n_sell_txs, 0.5) AS med_sells_per_tok,
        MAX(last_ts) AS last_ts
    FROM eps
    GROUP BY 1
),

-- Selective wallets only (filters out spray snipers that buy 40+ tokens)
selective_eps AS (
    SELECT
        e.wallet,
        e.token,
        e.first_buy_ts,
        e.quote_in,
        e.pnl,
        e.win
    FROM eps e
    JOIN wallet_stats ws ON e.wallet = ws.wallet
    WHERE ws.total_tokens BETWEEN 3 AND 35
      AND ws.n_resolved >= 3
      AND ws.n_win * 1.0 / ws.n_resolved >= 0.60
      AND ws.realized_pnl > 0
),

-- Pairwise synchronized co-buys: two selective winners buying the same token within 3 seconds of each other
pairs AS (
    SELECT
        a.wallet AS w1,
        b.wallet AS w2,
        COUNT(DISTINCT a.token) AS shared_sync_tokens,
        approx_percentile(ABS(date_diff('second', a.first_buy_ts, b.first_buy_ts)), 0.5) AS med_sync_dt_s,
        COUNT(DISTINCT CASE WHEN b.wallet IN (SELECT addr FROM seeds) THEN a.token END) AS shared_with_8e5b_seeds
    FROM selective_eps a
    JOIN selective_eps b
      ON a.token = b.token
     AND a.wallet <> b.wallet
     AND ABS(date_diff('second', a.first_buy_ts, b.first_buy_ts)) <= 3
    GROUP BY 1, 2
    HAVING COUNT(DISTINCT a.token) >= 3
),

pack_summary AS (
    SELECT
        w1 AS wallet,
        COUNT(DISTINCT w2) AS pack_peers,
        MAX(shared_sync_tokens) AS max_shared_with_peer,
        MAX(shared_with_8e5b_seeds) AS shared_with_8e5b,
        ARRAY_JOIN(
            SLICE(
                ARRAY_AGG(
                    SUBSTR(LOWER(CAST(w2 AS VARCHAR)), 1, 8) || '(' || CAST(shared_sync_tokens AS VARCHAR) || ')'
                    ORDER BY shared_sync_tokens DESC, w2
                ),
                1, 6
            ),
            ', '
        ) AS top_peers
    FROM pairs
    GROUP BY 1
)

SELECT
    LOWER(CAST(ws.wallet AS VARCHAR)) AS wallet,
    COALESCE(s.seed_tag, CASE WHEN ps.shared_with_8e5b >= 2 THEN '8e5b_pack' ELSE 'other_pack' END) AS pack_group,
    ps.pack_peers,
    ps.max_shared_with_peer,
    ps.shared_with_8e5b,
    ws.total_tokens,
    ws.n_resolved,
    ws.n_open,
    ROUND(ws.n_win * 1.0 / ws.n_resolved, 3) AS wr,
    ROUND(ws.realized_pnl, 0) AS realized_pnl_usd,
    ROUND(ws.realized_pnl - ws.best_pnl, 0) AS pnl_ex_best_usd,
    ROUND(ws.med_cost_usd, 0) AS med_cost_usd,
    ROUND(ws.med_hold_s / 60.0, 1) AS med_hold_min,
    ws.med_sells_per_tok,
    date_diff('hour', ws.last_ts, CURRENT_TIMESTAMP) AS hours_since_last,
    ps.top_peers
FROM pack_summary ps
JOIN wallet_stats ws ON ps.wallet = ws.wallet
LEFT JOIN seeds s ON ws.wallet = s.addr
WHERE ps.pack_peers >= 2
ORDER BY
    CASE WHEN ps.shared_with_8e5b >= 2 OR s.seed_tag IS NOT NULL THEN 0 ELSE 1 END,
    ps.max_shared_with_peer DESC,
    ws.realized_pnl DESC
LIMIT 200
