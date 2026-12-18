-- dune_rh_fresh_independent_14d.sql — Robinhood 14d Fresh & Independent Consistent Winners across Routers
--
-- Finds solo/independent wallets AND fresh rotations on Robinhood that:
-- 1. Trade across public/terminal routers (GMGN 0x6505..., Bot 0x190b..., Universal Router 0x8876...,
--    Proxy 0x6861..., Bot 0x9689..., any router with >= 20 users) OR Pons v2 bonding curves.
-- 2. Have >= 3 green calendar days in the last 14 days (daily realized PnL > 0 on >= 3 distinct UTC dates).
-- 3. Are selective (3 to 40 tokens in 14d, quote_in >= $50, WR >= 65%, realized_pnl >= $500, pnl_ex_best > 0).
-- 4. Tracks:
--    - wallet_age_days (first-ever Robinhood trade date over the last 60 days -> flags fresh wallets <= 14d old)
--    - green_days / active_days
--    - n_routers_used & router_breakdown (flags wallets using multiple routers or specific terminals)
--    - pack_peers (0 = pure solo/independent trader, >= 1 = trades with peers)
--    - multi-clip execution (med_buys_per_tok, med_sells_per_tok, med_hold_min)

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

-- Public / terminal routers on Robinhood dex.trades (>= 20 distinct users in 14d, or known terminal routers)
public_routers AS (
    SELECT tx_to AS router, COUNT(DISTINCT tx_from) AS n_users
    FROM dex.trades
    WHERE blockchain = 'robinhood'
      AND block_month >= DATE_TRUNC('month', CURRENT_DATE - INTERVAL '14' DAY)
      AND block_time >= CURRENT_TIMESTAMP - INTERVAL '14' DAY
    GROUP BY 1
    HAVING COUNT(DISTINCT tx_from) >= 20
        OR tx_to IN (
            0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc,
            0x190b452d16e12e3beedd76a030ea991fe3856c33,
            0x8876789976decbfcbbbe364623c63652db8c0904,
            0x6861639c7b7e70021deb1786941afeb7659ddd45,
            0x9689992f5b5c09447f15906d8d11214944488341
        )
),

-- Check wallet first activity over the last 60 days to identify truly fresh wallets
prior_activity AS (
    SELECT tx_from AS wallet, MIN(block_time) AS first_dex_ts
    FROM dex.trades
    WHERE blockchain = 'robinhood'
      AND block_month >= DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY)
      AND block_time >= CURRENT_TIMESTAMP - INTERVAL '60' DAY
    GROUP BY 1
),

raw AS (
    SELECT
        t.tx_from AS wallet,
        t.tx_to AS router,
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
        'dex' AS src,
        CASE WHEN pr.router IS NOT NULL THEN 1 ELSE 0 END AS is_public_router
    FROM dex.trades t
    LEFT JOIN quotes qs ON t.token_sold_address = qs.addr
    LEFT JOIN quotes qb ON t.token_bought_address = qb.addr
    LEFT JOIN public_routers pr ON t.tx_to = pr.router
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
        c.contract_address AS router,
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
        'curve' AS src,
        1 AS is_public_router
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
    SELECT wallet, router, tx_hash, block_time, amount_usd, side, token, token_qty, quote_qty, quote_bucket, src, is_public_router FROM raw
    UNION ALL
    SELECT wallet, router, tx_hash, block_time, amount_usd, side, token, token_qty, quote_qty, quote_bucket, src, is_public_router FROM curve
),

legs AS (
    SELECT
        wallet,
        router,
        CASE
            WHEN router = 0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc THEN 'GMGN_6505'
            WHEN router = 0x190b452d16e12e3beedd76a030ea991fe3856c33 THEN 'Bot_190b'
            WHEN router = 0x8876789976decbfcbbbe364623c63652db8c0904 THEN 'UnivRouter_8876'
            WHEN router = 0x6861639c7b7e70021deb1786941afeb7659ddd45 THEN 'Proxy_6861'
            WHEN router = 0x9689992f5b5c09447f15906d8d11214944488341 THEN 'Bot_9689'
            WHEN src = 'curve' THEN 'PonsCurve'
            ELSE SUBSTR(LOWER(CAST(router AS VARCHAR)), 1, 10)
        END AS router_tag,
        tx_hash,
        block_time,
        side,
        token,
        token_qty,
        quote_qty * usd_per_unit AS quote_usd,
        src,
        is_public_router
    FROM (
        SELECT
            wallet,
            router,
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
            is_public_router,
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
        MAX(CASE WHEN side = 'buy' AND is_public_router = 1 THEN 1 ELSE 0 END) AS has_public_buy,
        MAX(CASE WHEN side = 'buy' AND src = 'curve' THEN 1 ELSE 0 END) AS bought_on_curve,
        MAX_BY(router_tag, CASE WHEN side = 'buy' THEN quote_usd ELSE quote_usd * 0.5 END) AS dom_router,
        COUNT(DISTINCT router_tag) AS n_routers_tok,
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
        DATE_TRUNC('day', first_buy_ts) AS buy_day,
        n_buy_txs,
        n_sell_txs,
        has_public_buy,
        bought_on_curve,
        dom_router,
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
      AND has_public_buy = 1
),

-- Daily realized PnL per wallet to count green days
daily_pnl AS (
    SELECT
        wallet,
        buy_day,
        COUNT(*) AS day_tokens,
        SUM(CASE WHEN state <> 'open' THEN pnl ELSE 0 END) AS day_realized_pnl
    FROM eps
    WHERE state <> 'open'
    GROUP BY 1, 2
),

day_stats AS (
    SELECT
        wallet,
        COUNT(*) AS active_days,
        COUNT(CASE WHEN day_realized_pnl > 0 THEN 1 END) AS green_days,
        COUNT(CASE WHEN day_realized_pnl < 0 THEN 1 END) AS red_days,
        MIN(day_realized_pnl) AS worst_day_pnl
    FROM daily_pnl
    GROUP BY 1
),

-- Distinct routers used per wallet across all buy/sell legs
router_stats AS (
    SELECT
        wallet,
        COUNT(DISTINCT router_tag) AS n_routers_used,
        COUNT(DISTINCT CASE WHEN router_tag <> 'PonsCurve' THEN router_tag END) AS n_dex_routers,
        ARRAY_JOIN(
            SLICE(
                ARRAY_AGG(DISTINCT router_tag ORDER BY router_tag),
                1, 5
            ),
            '+'
        ) AS routers_used
    FROM legs
    GROUP BY 1
),

wallet_stats AS (
    SELECT
        e.wallet,
        COUNT(*) AS total_tokens,
        COUNT(CASE WHEN e.state <> 'open' THEN 1 END) AS n_resolved,
        COUNT(CASE WHEN e.state = 'open' THEN 1 END) AS n_open,
        COUNT(CASE WHEN e.state = 'sold' THEN 1 END) AS n_sold,
        COUNT(CASE WHEN e.state <> 'open' AND e.win THEN 1 END) AS n_win,
        COUNT(CASE WHEN e.bought_on_curve = 1 THEN 1 END) AS curve_tokens,
        SUM(CASE WHEN e.state <> 'open' THEN e.pnl ELSE 0 END) AS realized_pnl,
        MAX(CASE WHEN e.state <> 'open' THEN e.pnl ELSE 0 END) AS best_pnl,
        approx_percentile(e.quote_in, 0.5) AS med_cost_usd,
        approx_percentile(CASE WHEN e.state = 'sold' THEN e.hold_s END, 0.5) AS med_hold_s,
        approx_percentile(e.n_buy_txs, 0.5) AS med_buys_per_tok,
        approx_percentile(e.n_sell_txs, 0.5) AS med_sells_per_tok,
        MAX_BY(e.dom_router, e.quote_in) AS primary_router,
        MIN(e.first_buy_ts) AS first_14d_ts,
        MAX(e.last_ts) AS last_ts
    FROM eps e
    GROUP BY 1
),

--Filter to consistent winners with >= 3 green days
candidates AS (
    SELECT
        ws.*,
        ds.active_days,
        ds.green_days,
        ds.red_days,
        ds.worst_day_pnl,
        rs.n_routers_used,
        rs.n_dex_routers,
        rs.routers_used,
        GREATEST(
            COALESCE(date_diff('day', pa.first_dex_ts, CURRENT_TIMESTAMP), 0),
            date_diff('day', ws.first_14d_ts, CURRENT_TIMESTAMP)
        ) AS wallet_age_days
    FROM wallet_stats ws
    JOIN day_stats ds ON ws.wallet = ds.wallet
    JOIN router_stats rs ON ws.wallet = rs.wallet
    LEFT JOIN prior_activity pa ON ws.wallet = pa.wallet
    WHERE ws.total_tokens BETWEEN 3 AND 40
      AND ws.n_resolved >= 3
      AND ds.green_days >= 3
      AND ws.n_win * 1.0 / ws.n_resolved >= 0.65
      AND ws.realized_pnl >= 500
      AND (ws.realized_pnl - ws.best_pnl) > 0
),

-- Check whether each candidate is a solo/independent trader or part of a synchronized pack
cand_eps AS (
    SELECT e.wallet, e.token, e.first_buy_ts
    FROM eps e
    JOIN wallet_stats ws ON e.wallet = ws.wallet
    WHERE ws.total_tokens BETWEEN 3 AND 40
      AND ws.n_resolved >= 3
      AND ws.n_win * 1.0 / ws.n_resolved >= 0.60
      AND ws.realized_pnl > 0
),

peer_links AS (
    SELECT
        a.wallet AS w1,
        COUNT(DISTINCT b.wallet) AS sync_peers,
        MAX(shared_toks) AS max_shared_sync
    FROM (
        SELECT
            a.wallet,
            b.wallet AS peer,
            COUNT(DISTINCT a.token) AS shared_toks
        FROM cand_eps a
        JOIN cand_eps b
          ON a.token = b.token
         AND a.wallet <> b.wallet
         AND ABS(date_diff('second', a.first_buy_ts, b.first_buy_ts)) <= 5
        GROUP BY 1, 2
        HAVING COUNT(DISTINCT a.token) >= 2
    ) a
    LEFT JOIN (SELECT DISTINCT wallet FROM cand_eps) b ON a.peer = b.wallet
    GROUP BY 1
)

SELECT
    LOWER(CAST(c.wallet AS VARCHAR)) AS wallet,
    CASE
        WHEN COALESCE(pl.sync_peers, 0) = 0 THEN 'SOLO_INDEPENDENT'
        WHEN COALESCE(pl.sync_peers, 0) <= 2 THEN 'SMALL_DUO_TRIO'
        ELSE 'PACK_MEMBER'
    END AS trader_mode,
    CASE
        WHEN c.wallet_age_days <= 7 THEN 'FRESH_7D'
        WHEN c.wallet_age_days <= 14 THEN 'FRESH_14D'
        ELSE 'ESTABLISHED'
    END AS freshness,
    c.wallet_age_days,
    c.green_days,
    c.active_days,
    c.red_days,
    c.primary_router,
    c.n_routers_used,
    c.routers_used,
    COALESCE(pl.sync_peers, 0) AS sync_peers,
    COALESCE(pl.max_shared_sync, 0) AS max_shared_sync,
    c.total_tokens,
    c.curve_tokens,
    c.n_resolved,
    c.n_open,
    ROUND(c.n_win * 1.0 / c.n_resolved, 3) AS wr,
    ROUND(c.realized_pnl, 0) AS realized_pnl_usd,
    ROUND(c.realized_pnl - c.best_pnl, 0) AS pnl_ex_best_usd,
    ROUND(c.worst_day_pnl, 0) AS worst_day_pnl_usd,
    ROUND(c.med_cost_usd, 0) AS med_cost_usd,
    ROUND(c.med_hold_s / 60.0, 1) AS med_hold_min,
    c.med_buys_per_tok,
    c.med_sells_per_tok,
    date_diff('hour', c.last_ts, CURRENT_TIMESTAMP) AS hours_since_last
FROM candidates c
LEFT JOIN peer_links pl ON c.wallet = pl.w1
ORDER BY
    CASE WHEN COALESCE(pl.sync_peers, 0) = 0 THEN 0 ELSE 1 END,
    c.green_days DESC,
    c.realized_pnl DESC
LIMIT 200
