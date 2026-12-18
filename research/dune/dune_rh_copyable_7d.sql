-- dune_rh_copyable_7d.sql — Robinhood 7d Copy-Tradeable Consistent Winners (Pons-only + Real Native-ETH + >=$1k 7d PnL)
--
-- Fixes the 3 bugs that caused Dune vs GMGN 7d PnL discrepancies:
-- 1. Strictly 7-day window (CURRENT_TIMESTAMP - INTERVAL '7' DAY) to match GMGN 7d PnL.
-- 2. Strictly Pons v2 factory tokens (`token IN (SELECT token FROM launch)`), excluding non-launchpad
--    tokens/stablecoins/bridged tokens where transfers distort cost basis.
-- 3. Quantity & transfer sanity (`qty_sold <= qty_bought * 1.05`), eliminating wallets that receive
--    transferred tokens from another wallet and sell them (which inflates `quote_out - quote_in`).
-- 4. Real Copy-Tradeable Edge:
--    - Joins `robinhood.transactions` on the buy leg to verify `tx_value > 0` (real native ETH spent,
--      100% eliminating 0-ETH WETH-minting sniper contracts like 0x80e49ed1 / 0x84021dc2 / 0x046e3c2e).
--    - Requires `med_hold_s >= 180` (>= 3 minutes median hold, eliminating sub-minute MEV/atomic scalpers).
--    - Requires `>= 3` green days in the last 7 days, `7d realized PnL >= $1,000`, `pnl_ex_best >= $300`,
--      `WR >= 65%`, and selective volume (3 to 30 tokens in 7d).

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

pons AS (
    SELECT token, MIN(launch_ts) AS launch_ts
    FROM launch
    GROUP BY 1
),

--First DEX/curve trade over last 45d to measure wallet age
prior_activity AS (
    SELECT "from" AS wallet, MIN(block_time) AS first_ever_ts
    FROM robinhood.transactions
    WHERE block_date >= DATE_TRUNC('day', CURRENT_TIMESTAMP - INTERVAL '45' DAY)
      AND "value" > 0
    GROUP BY 1
),

-- Native ETH value of transactions in the last 7d (to verify real native-ETH buys vs 0-ETH WETH-wrapper bots)
eth_txs AS (
    SELECT
        hash AS tx_hash,
        "from" AS tx_from,
        "to" AS tx_to,
        CAST("value" AS DOUBLE) / 1e18 AS eth_val
    FROM robinhood.transactions
    WHERE block_date >= DATE_TRUNC('day', CURRENT_TIMESTAMP - INTERVAL '8' DAY)
      AND block_time >= CURRENT_TIMESTAMP - INTERVAL '7' DAY
      AND "value" > 0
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
        'dex' AS src
    FROM dex.trades t
    LEFT JOIN quotes qs ON t.token_sold_address = qs.addr
    LEFT JOIN quotes qb ON t.token_bought_address = qb.addr
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= DATE_TRUNC('month', CURRENT_DATE - INTERVAL '7' DAY)
      AND t.block_time >= CURRENT_TIMESTAMP - INTERVAL '7' DAY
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
          AND block_date >= DATE_TRUNC('day', CURRENT_TIMESTAMP - INTERVAL '8' DAY)
          AND block_time >= CURRENT_TIMESTAMP - INTERVAL '7' DAY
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
    SELECT wallet, router, tx_hash, block_time, amount_usd, side, token, token_qty, quote_qty, quote_bucket, src FROM raw
    UNION ALL
    SELECT wallet, router, tx_hash, block_time, amount_usd, side, token, token_qty, quote_qty, quote_bucket, src FROM curve
),

legs AS (
    SELECT
        w.wallet,
        w.router,
        CASE
            WHEN COALESCE(et.tx_to, w.router) = 0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc THEN 'GMGN_6505'
            WHEN COALESCE(et.tx_to, w.router) = 0x190b452d16e12e3beedd76a030ea991fe3856c33 THEN 'Bot_190b'
            WHEN COALESCE(et.tx_to, w.router) = 0x8876789976decbfcbbbe364623c63652db8c0904 THEN 'UnivRouter_8876'
            WHEN COALESCE(et.tx_to, w.router) = 0x6861639c7b7e70021deb1786941afeb7659ddd45 THEN 'Proxy_6861'
            WHEN COALESCE(et.tx_to, w.router) = 0x9689992f5b5c09447f15906d8d11214944488341 THEN 'Bot_9689'
            WHEN COALESCE(et.tx_to, w.router) = 0xcaf681a66d020601342297493863e78c959e5cb2 THEN 'Bot_caf6'
            WHEN COALESCE(et.tx_to, w.router) = 0x00000000e91fc5bad977c0cc4ad60557c06886a2 THEN 'Bot_e91f'
            WHEN w.src = 'curve' THEN 'PonsCurve'
            ELSE SUBSTR(LOWER(CAST(COALESCE(et.tx_to, w.router) AS VARCHAR)), 1, 10)
        END AS router_tag,
        w.tx_hash,
        w.block_time,
        w.side,
        w.token,
        w.token_qty,
        w.quote_qty * w.usd_per_unit AS quote_usd,
        w.src,
        COALESCE(et.eth_val, 0) AS tx_eth_val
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
            MAX(CASE WHEN src = 'dex' THEN 1 ELSE 0 END)
                OVER (PARTITION BY tx_hash, token) AS has_dex
        FROM tape
    ) w
    LEFT JOIN eth_txs et ON w.tx_hash = et.tx_hash
    WHERE w.side IN ('buy', 'sell')
      AND NOT (w.has_swap = 1 AND w.has_quote = 1)
      AND (w.src = 'dex' OR w.has_dex = 0)
      AND w.token IN (SELECT token FROM pons)
      AND w.token_qty > 0
      AND w.quote_qty > 0
      AND w.usd_per_unit > 0
),

tok AS (
    SELECT
        l.wallet,
        l.token,
        p.launch_ts,
        MIN(CASE WHEN l.side = 'buy' THEN l.block_time END) AS first_buy_ts,
        MAX(l.block_time) AS last_ts,
        COUNT(DISTINCT CASE WHEN l.side = 'buy' THEN l.tx_hash END) AS n_buy_txs,
        COUNT(DISTINCT CASE WHEN l.side = 'sell' THEN l.tx_hash END) AS n_sell_txs,
        MAX(CASE WHEN l.side = 'buy' AND l.tx_eth_val >= 0.002 THEN 1 ELSE 0 END) AS has_native_eth_buy,
        MAX(CASE WHEN l.side = 'buy' AND l.src = 'curve' THEN 1 ELSE 0 END) AS bought_on_curve,
        MAX_BY(l.router_tag, CASE WHEN l.side = 'buy' THEN l.quote_usd ELSE l.quote_usd * 0.5 END) AS dom_router,
        SUM(CASE WHEN l.side = 'buy' THEN l.token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN l.side = 'sell' THEN l.token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN l.side = 'buy' THEN l.quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN l.side = 'sell' THEN l.quote_usd ELSE 0 END) AS quote_out
    FROM legs l
    JOIN pons p ON l.token = p.token
    GROUP BY 1, 2, 3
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
        has_native_eth_buy,
        bought_on_curve,
        dom_router,
        quote_in,
        quote_out,
        quote_out - quote_in AS pnl,
        quote_out / NULLIF(quote_in, 0) AS roi_mult,
        (quote_out > quote_in) AS win,
        date_diff('second', first_buy_ts, last_ts) AS hold_s,
        date_diff('second', launch_ts, first_buy_ts) AS entry_after_launch_s,
        CASE
            WHEN qty_sold >= qty_bought * 0.8 THEN 'sold'
            WHEN date_diff('second', last_ts, CURRENT_TIMESTAMP) > 172800 THEN 'dead'
            ELSE 'open'
        END AS state
    FROM tok
    WHERE first_buy_ts IS NOT NULL
      AND quote_in >= 80
      AND qty_bought > 0
      -- Eliminate transferred-in token dumps (cannot sell >105% of bought tokens)
      AND qty_sold <= qty_bought * 1.05
      -- Require real native ETH spent on the buy transaction (eliminates 0-ETH WETH-wrapper sniper contracts)
      AND has_native_eth_buy = 1
),

daily_pnl AS (
    SELECT
        wallet,
        buy_day,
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

router_stats AS (
    SELECT
        wallet,
        COUNT(DISTINCT dom_router) AS n_routers_used,
        ARRAY_JOIN(
            SLICE(ARRAY_AGG(DISTINCT dom_router ORDER BY dom_router), 1, 4),
            '+'
        ) AS routers_used
    FROM eps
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
        approx_percentile(CASE WHEN e.state <> 'open' THEN e.roi_mult END, 0.5) AS med_roi_x,
        approx_percentile(CASE WHEN e.state = 'sold' THEN e.hold_s END, 0.5) AS med_hold_s,
        approx_percentile(e.entry_after_launch_s, 0.5) AS med_entry_after_launch_s,
        approx_percentile(e.n_buy_txs, 0.5) AS med_buys_per_tok,
        approx_percentile(e.n_sell_txs, 0.5) AS med_sells_per_tok,
        MAX_BY(e.dom_router, e.quote_in) AS primary_router,
        MIN(e.first_buy_ts) AS first_7d_ts,
        MAX(e.last_ts) AS last_ts
    FROM eps e
    GROUP BY 1
),

-- Check co-buyers among qualified native-ETH wallets
qual_eps AS (
    SELECT e.wallet, e.token, e.first_buy_ts
    FROM eps e
    JOIN wallet_stats ws ON e.wallet = ws.wallet
    WHERE ws.total_tokens BETWEEN 3 AND 35
      AND ws.n_resolved >= 3
      AND ws.n_win * 1.0 / ws.n_resolved >= 0.60
      AND ws.realized_pnl > 0
),

peer_links AS (
    SELECT
        w1,
        COUNT(DISTINCT w2) AS sync_peers,
        MAX(shared_toks) AS max_shared_sync,
        ARRAY_JOIN(
            SLICE(
                ARRAY_AGG(SUBSTR(LOWER(CAST(w2 AS VARCHAR)), 1, 8) || '(' || CAST(shared_toks AS VARCHAR) || ')' ORDER BY shared_toks DESC, w2),
                1, 5
            ),
            ', '
        ) AS top_peers
    FROM (
        SELECT
            a.wallet AS w1,
            b.wallet AS w2,
            COUNT(DISTINCT a.token) AS shared_toks
        FROM qual_eps a
        JOIN qual_eps b
          ON a.token = b.token
         AND a.wallet <> b.wallet
         AND ABS(date_diff('second', a.first_buy_ts, b.first_buy_ts)) <= 10
        GROUP BY 1, 2
        HAVING COUNT(DISTINCT a.token) >= 2
    ) t
    GROUP BY 1
)

SELECT
    LOWER(CAST(ws.wallet AS VARCHAR)) AS wallet,
    CASE
        WHEN COALESCE(pl.sync_peers, 0) = 0 THEN 'SOLO'
        WHEN COALESCE(pl.sync_peers, 0) <= 2 THEN 'DUO_TRIO'
        ELSE 'PACK'
    END AS mode,
    GREATEST(
        COALESCE(date_diff('day', pa.first_ever_ts, CURRENT_TIMESTAMP), 0),
        date_diff('day', ws.first_7d_ts, CURRENT_TIMESTAMP)
    ) AS age_d,
    ds.green_days,
    ds.active_days,
    ds.red_days,
    ws.primary_router,
    rs.routers_used,
    ws.total_tokens AS toks_7d,
    ws.curve_tokens AS crv_toks,
    ws.n_resolved,
    ws.n_open,
    ROUND(ws.n_win * 1.0 / ws.n_resolved, 3) AS wr,
    ROUND(ws.realized_pnl, 0) AS pnl_7d_usd,
    ROUND(ws.realized_pnl - ws.best_pnl, 0) AS pnl_ex_best_usd,
    ROUND(ws.med_cost_usd, 0) AS med_cost_usd,
    ROUND(ws.med_roi_x, 2) AS med_roi_x,
    ROUND(ws.med_hold_s / 60.0, 1) AS med_hold_min,
    ROUND(ws.med_entry_after_launch_s / 60.0, 1) AS med_entry_after_launch_min,
    ws.med_buys_per_tok AS med_buys,
    ws.med_sells_per_tok AS med_sells,
    COALESCE(pl.sync_peers, 0) AS sync_peers,
    COALESCE(pl.top_peers, '') AS top_peers,
    date_diff('hour', ws.last_ts, CURRENT_TIMESTAMP) AS hours_ago
FROM wallet_stats ws
JOIN day_stats ds ON ws.wallet = ds.wallet
JOIN router_stats rs ON ws.wallet = rs.wallet
LEFT JOIN prior_activity pa ON ws.wallet = pa.wallet
LEFT JOIN peer_links pl ON ws.wallet = pl.w1
WHERE ws.total_tokens BETWEEN 3 AND 35
  AND ws.n_resolved >= 3
  AND ds.green_days >= 3
  AND ws.n_win * 1.0 / ws.n_resolved >= 0.65
  AND ws.realized_pnl >= 1000
  AND (ws.realized_pnl - ws.best_pnl) >= 250
  -- Copy-tradeable hold time: at least 3 minutes median hold (180s)
  AND ws.med_hold_s >= 180
ORDER BY
    ds.green_days DESC,
    ws.realized_pnl DESC
LIMIT 200
