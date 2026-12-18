-- dune_grinders_v2.sql — Robinhood grinder FEATURE EXTRACTOR (v2).
--
-- Emits features only. No WR gate, no WR sort. rank.py decides.
-- Spec: docs/superpowers/specs/2026-09-02-mirror-n1-leader-discovery-parent.md
--       section "v2 method". Findings 8-13 justify every choice here.
--
-- v1 (dune_grinders_wr.sql) applied `amount_usd BETWEEN 10 AND 150` inside
-- the tape that sessions were rebuilt from, so every sell leg over $150 was
-- deleted before win/loss was judged -- exactly what a winner looks like
-- (finding 8). Here the tape is unfiltered and the clip band is a
-- wallet-level median BUY clip.
--
-- Outcomes use a proportional cost basis: a position that sold 80% of its
-- quantity is charged 80% of what was paid (finding 11). Closure is a
-- confidence filter only, emitted at five thresholds (rt70..rt100) so the
-- threshold can be swept in rank.py without re-running Dune.
--
-- Routed transactions are excluded from the outcome path. A tx that holds
-- both a memecoin->memecoin 'swap' leg and a quote leg is a multi-hop
-- route (X -> Y -> WETH): the sell leg books X's proceeds onto Y's
-- position as a free win, and because the entry and exit sit in different
-- quote assets it surfaces as a mixed-quote session. The 30-day export
-- showed exactly that fingerprint: every wallet whose Dune WR agreed with
-- GMGN had swap_share 0 and mixed_quote_share 0; every wallet that
-- diverged (Dune 90%+, GMGN <35%) had both. Standalone rotations (one
-- swap leg, nothing else in the tx) are untouched, which is what keeps
-- the seed (swap_share 0.35, mixed 0.03) whole. `routed_share` reports
-- how much of a wallet's tape was set aside.
--
-- Window is 60 days (was 30). The n_txs floors and ceiling are scaled
-- 2x to match; days_active floors are minimums and stay as they were.
--
-- Recency (A-list 2 and 3): last fill 14 days ago still passed
-- days_active. `hours_since_last` is DATE_DIFF from wal.last_ts; the
-- final WHERE drops anyone silent more than 7 days (168h) so they do
-- not consume LIMIT 5000. Seed bypass stays.
--
-- Last-14d honest WR (A-list 5): 60-day honest printed 61%, GMGN showed
-- 42% with dumps. tok14 is slegs in the last 14 days; tok14_j requires
-- a buy (orphan sells of older bags are not free wins); wr_last14 is
-- wins / n_token_pos_14 so open bags in that window count as losses.
-- Emitted, not gated — rank.py decides.
--
-- GATE MODE: to run the finding-8 gate, comment out the whole `OR ( ... )`
-- block in `eligible` so the run is scoped to the seed, then read wr_session
-- and tw80/rt80 off the single row. Restore it before the full export.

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
            -- Native ETH on this chain is the zero address in dex.trades,
            -- not the 0xeeee… sentinel. That sentinel measured exactly
            -- 0.000 native_share; do not "tidy" this back to a more
            -- conventional placeholder.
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

-- GMGN wr30 >= 0.80 as measured 2026-09-01/02 (20 wallets, seed included).
-- Used for clone detection and as lane-C co-trade anchors.
anchors AS (
    SELECT addr
    FROM (
        VALUES
            (0x73a4503a719d0f348ed474aba8915698113c68da),
            (0xf32c4cfc6d9ab56e64267ef0f88e99345e5367c3),
            (0xf7d128a89cdcb2c8a81d0201609fb9217ab24f49),
            (0x8dab8efa3a5f84e7ddf1037744fad0f0db86aede),
            (0x6921853e57ed8214c3b5862a8f82394a53997855),
            (0xa2d9bc3c7a78b964c71ac22a33a53329d452d000),
            (0x4366e7ec027f93c9c84250ac480fc092dbbdc13b),
            (0x2a16e2aaa49774d4446b1b5732872cf932396b00),
            (0x3b5dfcf3c7a7486a7a3a2b2227ba9623e1702d65),
            (0x6ce8fc06f02eefafd150345770a6d8546ec7c22b),
            (0x4205bae03694b1c2a50b9474f17befeafb2eab62),
            (0x547dd6e4b0296446837d15776e1d9318ba20824f),
            (0x19bbfb9277957e67d6324243aeacfc96b68fd52f),
            (0xcdc107a009fa760341142b3b08767a112ff59e6a),
            (0x80c9faf6ee0538f7a11be306e73b365bb092b56f),
            (0x0bbaf9ddcf7775231aadb8ef87618619efa53404),
            (0x1d30c9a006561f6a1b67f5a72ba358c234832d7e),
            (0x62b19c35483f18fb3eda15b50f13e07c8ad3345e),
            (0xae1f07689071029fd617fc3d48c655bec8cb52e9),
            (0x31c8aeaa5adca521157d971fcf922d05f4a4c2a4)
    ) AS t(addr)
),

-- 1. Unfiltered tape. No USD predicate (finding 8).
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

-- 2. One row per leg: side, memecoin qty, quote qty, quote asset.
--    'swap' is memecoin -> memecoin, the signature of routing / arb bots.
--    Quote -> quote (e.g. USDG -> WETH) is neither and gets a NULL side.
legs0 AS (
    SELECT
        wallet, tx_hash, evt_index, block_time, block_date, tx_to, amount_usd,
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

-- 2b. Routed txs: a swap leg AND a quote leg in the same tx_hash is a
--     multi-hop route (see header). Flag the whole tx; the outcome path
--     drops it, the shape path (wal) keeps it and reports routed_share.
--     A quote -> quote hop has a NULL side and never trips this.
txleg AS (
    SELECT
        wallet, tx_hash,
        MAX(CASE WHEN side = 'swap'            THEN 1 ELSE 0 END) AS has_swap,
        MAX(CASE WHEN side IN ('buy', 'sell')  THEN 1 ELSE 0 END) AS has_quote_leg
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

-- 3. One USD rate per quote asset, median-derived from the tape itself.
--    No prices.usd dependency, and immune to per-leg amount_usd NULLs.
--    Scaling a single-quote session by a constant cannot change
--    `quote_out > quote_in * frac`, so single-quote verdicts are identical
--    to raw quote units. This only makes mixed-quote sessions comparable.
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
        l.wallet, l.tx_hash, l.evt_index, l.block_time, l.side, l.token,
        l.token_qty, l.quote_bucket,
        l.quote_qty * r.usd_per_unit AS quote_usd
    FROM legs l
    JOIN qrate r ON l.quote_bucket = r.quote_bucket
    WHERE l.side IN ('buy', 'sell')
      AND NOT l.is_routed
      AND l.token IS NOT NULL
      AND l.token_qty > 0
      AND l.quote_qty > 0
),

-- 4. Wallet shape, over ALL legs including swaps.
wal AS (
    SELECT
        wallet,
        COUNT(*) AS n_fills,
        COUNT(DISTINCT tx_hash)   AS n_txs,
        COUNT(DISTINCT block_date) AS days_active,
        COUNT(DISTINCT tx_to)     AS n_to,
        COUNT(DISTINCT token)     AS n_tokens,
        SUM(CASE WHEN side = 'swap' THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS swap_share,
        SUM(CASE WHEN is_routed     THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS routed_share,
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

-- 5. Lane A: the gated universe.
eligible AS (
    SELECT w.*
    FROM wal w
    WHERE
        w.wallet = 0x2a16e2aaa49774d4446b1b5732872cf932396b00
        -- GATE MODE: comment out this whole OR ( ... ) block to scope the
        -- run to the seed alone, then restore it for the full export.
        OR (
            NOT STARTS_WITH(LOWER(CAST(w.wallet AS VARCHAR)), '0x000000')
            AND w.days_active >= 18
            AND w.n_txs >= 160
            -- Ceiling is 16000 over 60 days (8000 over 30): the seed does
            -- ~100 txs/day and is confirmed non-bot on every other
            -- measure (pct_le_60s 0.021, med_hold_s 1,997, clone_overlap
            -- 0). The cap filters activity level, not bot behaviour;
            -- pct_le_60s, swap_share, n_to and clone_overlap already
            -- handle that.
            AND w.n_txs < 16000
            AND w.n_tokens >= 15
            AND w.n_to < 40
            -- Ceiling is 0.50, not 0.10: swap_share is the share of legs
            -- that are memecoin -> memecoin, and 0.10 was reasoned as the
            -- routing/arb-bot signature. A gate run on the seed measured
            -- 0.349 and is non-bot on every other axis (pct_le_60s 0.0245,
            -- med_hold_s 2,049, clone_overlap 0, n_to 4) with token win
            -- rate 0.904 at r80 against GMGN's 0.865-0.893. The old cap
            -- rejected the exact archetype this query exists to find;
            -- swap_share was the last gate still excluding the seed.
            -- Part of an earlier 0.48 reading was a classification bug
            -- (native ETH missing from quotes, since fixed), but only
            -- about a quarter of it. The rest is genuine direct
            -- memecoin-to-memecoin rotation; a quote-asset probe over 21
            -- known-good wallets ruled out a further missing quote, so
            -- there is nothing left to reclassify. Those 21 wallets
            -- aggregate to ~18%, so the seed at 0.349 is high but not an
            -- outlier. 0.50 keeps the filter meaningful -- a genuine arb
            -- bot sits near 1.0 -- while pct_le_60s <= 0.25, med_hold_s
            -- BETWEEN 180 AND 21600 and clone_overlap < 3 in the final
            -- WHERE catch fast bots independently.
            AND w.swap_share <= 0.50
            AND w.n_priced_buys >= 20
            AND w.med_buy_usd BETWEEN 10 AND 150
        )
),

-- 6. Lane C: co-traders of the anchors. median_lead_s is signed as
--    DATE_DIFF(anchor -> candidate), so NEGATIVE means the candidate bought
--    first (own alpha) and POSITIVE means it followed.
anchor_buys AS (
    SELECT DISTINCT p.token, p.block_time
    FROM priced p
    JOIN anchors a ON p.wallet = a.addr
    WHERE p.side = 'buy'
),

cotrade AS (
    SELECT
        p.wallet,
        COUNT(DISTINCT p.token) AS n_shared_tokens,
        approx_percentile(DATE_DIFF('second', ab.block_time, p.block_time), 0.5) AS median_lead_s,
        SUM(CASE WHEN DATE_DIFF('second', ab.block_time, p.block_time) = 0 THEN 1 ELSE 0 END)
            * 1.0 / COUNT(*) AS same_second_share
    FROM priced p
    JOIN anchor_buys ab
        ON p.token = ab.token
       AND p.block_time BETWEEN ab.block_time - INTERVAL '60' MINUTE
                            AND ab.block_time + INTERVAL '60' MINUTE
    WHERE p.side = 'buy'
      AND p.wallet NOT IN (SELECT addr FROM anchors)
    GROUP BY 1
),

lane_c AS (
    SELECT w.*
    FROM wal w
    JOIN cotrade c ON w.wallet = c.wallet
    WHERE w.wallet NOT IN (SELECT wallet FROM eligible)
      AND NOT STARTS_WITH(LOWER(CAST(w.wallet AS VARCHAR)), '0x000000')
      AND c.n_shared_tokens >= 5
      AND c.same_second_share < 0.05
      AND c.n_shared_tokens * 1.0 / w.n_tokens <= 0.60
      AND w.days_active >= 10
      AND w.n_txs >= 160
      -- Same 16000 ceiling as eligible: activity level is not a bot
      -- signal (see the eligible comment). Keep both caps in lockstep.
      AND w.n_txs < 16000
      -- Same 0.50 ceiling as eligible: swap_share at 0.10 is not a
      -- bot signal (see the eligible comment). Keep both caps in
      -- lockstep.
      AND w.swap_share <= 0.50
      AND w.n_priced_buys >= 20
      AND w.med_buy_usd BETWEEN 10 AND 150
),

sources AS (
    SELECT wallet, 'lane_a' AS source FROM eligible
    UNION ALL
    SELECT wallet, 'lane_c' AS source FROM lane_c
),

slegs AS (
    SELECT p.*, s.source
    FROM priced p
    JOIN sources s ON p.wallet = s.wallet
),

-- 7. Sessions: a buy after a sell opens a new one, as in v1.
lagged AS (
    SELECT
        wallet, token, side, block_time, tx_hash, evt_index,
        token_qty, quote_usd, quote_bucket,
        LAG(side) OVER (
            PARTITION BY wallet, token ORDER BY block_time, tx_hash, evt_index
        ) AS prev_side
    FROM slegs
),

numbered AS (
    SELECT
        wallet, token, side, block_time, token_qty, quote_usd, quote_bucket,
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
        SUM(CASE WHEN side = 'buy'  THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out,
        COUNT(DISTINCT quote_bucket) AS n_quote_buckets
    FROM numbered
    WHERE session_id > 0
    GROUP BY 1, 2, 3
),

judged AS (
    SELECT
        wallet,
        qty_sold / qty_bought AS resolved_frac,
        DATE_DIFF('second', open_ts, close_ts) AS hold_s,
        n_quote_buckets,
        quote_out - quote_in AS pnl_usd,
        quote_out > quote_in * LEAST(1.0, qty_sold / qty_bought) AS is_win
    FROM sessions
    WHERE qty_bought > 0
      AND quote_in   > 0
      AND open_ts IS NOT NULL
),

sess_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_sessions,
        SUM(CASE WHEN resolved_frac >= 0.80 THEN 1 ELSE 0 END) AS n_resolved,
        SUM(CASE WHEN resolved_frac >= 0.80 AND is_win THEN 1 ELSE 0 END) AS n_wins,
        approx_percentile(CASE WHEN resolved_frac >= 0.80 THEN hold_s END, 0.5) AS med_hold_s,
        approx_percentile(CASE WHEN resolved_frac >= 0.80 AND is_win     THEN hold_s END, 0.5) AS med_hold_win_s,
        approx_percentile(CASE WHEN resolved_frac >= 0.80 AND NOT is_win THEN hold_s END, 0.5) AS med_hold_loss_s,
        SUM(CASE WHEN resolved_frac >= 0.80 AND hold_s <=  60 THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN resolved_frac >= 0.80 THEN 1 ELSE 0 END), 0) AS pct_le_60s,
        SUM(CASE WHEN resolved_frac >= 0.80 AND hold_s <= 300 THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN resolved_frac >= 0.80 THEN 1 ELSE 0 END), 0) AS pct_le_300s,
        SUM(CASE WHEN n_quote_buckets > 1 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS mixed_quote_share,
        SUM(pnl_usd) AS session_pnl_usd
    FROM judged
    GROUP BY 1
),

-- 8. Token level, the GMGN-comparable definition: all legs for a
--    wallet-token pair over the window, regardless of session split.
tok AS (
    SELECT
        wallet, token,
        SUM(CASE WHEN side = 'buy'  THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out
    FROM slegs
    GROUP BY 1, 2
),

tok_j AS (
    SELECT
        wallet,
        quote_in,
        qty_sold / qty_bought AS rf,
        quote_out > quote_in * LEAST(1.0, qty_sold / qty_bought) AS is_win
    FROM tok
    WHERE qty_bought > 0
      AND quote_in   > 0
),

tok_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_token_pos,
        SUM(CASE WHEN rf >= 0.70  THEN 1 ELSE 0 END) AS rt70,
        SUM(CASE WHEN rf >= 0.70  AND is_win THEN 1 ELSE 0 END) AS tw70,
        SUM(CASE WHEN rf >= 0.80  THEN 1 ELSE 0 END) AS rt80,
        SUM(CASE WHEN rf >= 0.80  AND is_win THEN 1 ELSE 0 END) AS tw80,
        SUM(CASE WHEN rf >= 0.90  THEN 1 ELSE 0 END) AS rt90,
        SUM(CASE WHEN rf >= 0.90  AND is_win THEN 1 ELSE 0 END) AS tw90,
        SUM(CASE WHEN rf >= 0.95  THEN 1 ELSE 0 END) AS rt95,
        SUM(CASE WHEN rf >= 0.95  AND is_win THEN 1 ELSE 0 END) AS tw95,
        SUM(CASE WHEN rf >= 0.999 THEN 1 ELSE 0 END) AS rt100,
        SUM(CASE WHEN rf >= 0.999 AND is_win THEN 1 ELSE 0 END) AS tw100,
        SUM(CASE WHEN rf < 0.80 THEN quote_in ELSE 0 END) * 1.0
            / NULLIF(SUM(quote_in), 0) AS unresolved_cost_share
    FROM tok_j
    GROUP BY 1
),

-- 8b. Last 14 days, same honest token WR. A buy is required so a sell
--     of a bag opened before the 14-day cut cannot book as a free win.
tok14 AS (
    SELECT
        wallet, token,
        SUM(CASE WHEN side = 'buy'  THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out
    FROM slegs
    WHERE block_time >= CURRENT_TIMESTAMP - INTERVAL '14' DAY
    GROUP BY 1, 2
),

tok14_j AS (
    SELECT
        wallet,
        qty_sold / qty_bought AS rf,
        quote_out > quote_in * LEAST(1.0, qty_sold / qty_bought) AS is_win
    FROM tok14
    WHERE qty_bought > 0
      AND quote_in   > 0
),

tok14_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_token_pos_14,
        SUM(CASE WHEN rf >= 0.80 AND is_win THEN 1 ELSE 0 END) * 1.0
            / COUNT(*) AS wr_last14
    FROM tok14_j
    GROUP BY 1
),

clone AS (
    SELECT
        p.wallet,
        COUNT(*) AS clone_overlap
    FROM priced p
    JOIN (
        SELECT DISTINCT token, DATE_TRUNC('second', block_time) AS ts
        FROM anchor_buys
    ) ab
        ON p.token = ab.token
       AND DATE_TRUNC('second', p.block_time) = ab.ts
    WHERE p.side = 'buy'
      AND p.wallet NOT IN (SELECT addr FROM anchors)
    GROUP BY 1
)

SELECT
    CAST(s.wallet AS VARCHAR) AS wallet,
    s.source,
    s.wallet = 0x2a16e2aaa49774d4446b1b5732872cf932396b00 AS is_seed,
    w.days_active,
    w.n_txs,
    w.n_fills,
    w.n_tokens,
    w.n_to,
    ROUND(w.swap_share, 4)   AS swap_share,
    ROUND(w.med_buy_usd, 2)  AS med_buy_usd,
    ROUND(w.usdg_share, 4)   AS usdg_share,
    ROUND(w.weth_share, 4)   AS weth_share,
    ROUND(w.native_share, 4) AS native_share,
    ROUND(w.other_share, 4)  AS other_share,
    ROUND(w.routed_share, 4) AS routed_share,
    COALESCE(ss.n_sessions, 0) AS n_sessions,
    COALESCE(ss.n_resolved, 0) AS n_resolved,
    COALESCE(ss.n_wins, 0)     AS n_wins,
    ROUND(COALESCE(ss.n_wins, 0) * 1.0 / NULLIF(ss.n_resolved, 0), 4) AS wr_session,
    ROUND(ss.med_hold_s, 0)      AS med_hold_s,
    ROUND(ss.med_hold_win_s, 0)  AS med_hold_win_s,
    ROUND(ss.med_hold_loss_s, 0) AS med_hold_loss_s,
    ROUND(ss.pct_le_60s, 4)      AS pct_le_60s,
    ROUND(ss.pct_le_300s, 4)     AS pct_le_300s,
    ROUND(ss.mixed_quote_share, 4) AS mixed_quote_share,
    ROUND(ss.session_pnl_usd, 0)   AS session_pnl_usd,
    COALESCE(ts.n_token_pos, 0) AS n_token_pos,
    COALESCE(ts.rt70, 0)  AS rt70,  COALESCE(ts.tw70, 0)  AS tw70,
    COALESCE(ts.rt80, 0)  AS rt80,  COALESCE(ts.tw80, 0)  AS tw80,
    COALESCE(ts.rt90, 0)  AS rt90,  COALESCE(ts.tw90, 0)  AS tw90,
    COALESCE(ts.rt95, 0)  AS rt95,  COALESCE(ts.tw95, 0)  AS tw95,
    COALESCE(ts.rt100, 0) AS rt100, COALESCE(ts.tw100, 0) AS tw100,
    ROUND(ts.unresolved_cost_share, 4) AS unresolved_cost_share,
    COALESCE(cl.clone_overlap, 0) AS clone_overlap,
    COALESCE(ct.n_shared_tokens, 0) AS n_shared_tokens,
    ROUND(COALESCE(ct.n_shared_tokens, 0) * 1.0 / NULLIF(w.n_tokens, 0), 4) AS share_of_own_tokens,
    ROUND(ct.median_lead_s, 0)      AS median_lead_s,
    ROUND(ct.same_second_share, 4)  AS same_second_share,
    DATE_DIFF('hour', w.last_ts, CURRENT_TIMESTAMP) AS hours_since_last,
    COALESCE(t14.n_token_pos_14, 0) AS n_token_pos_14,
    ROUND(t14.wr_last14, 4)         AS wr_last14
FROM sources s
JOIN wal w            ON s.wallet = w.wallet
LEFT JOIN sess_stats ss ON s.wallet = ss.wallet
LEFT JOIN tok_stats  ts ON s.wallet = ts.wallet
LEFT JOIN tok14_stats t14 ON s.wallet = t14.wallet
LEFT JOIN clone      cl ON s.wallet = cl.wallet
LEFT JOIN cotrade    ct ON s.wallet = ct.wallet
WHERE
    s.wallet = 0x2a16e2aaa49774d4446b1b5732872cf932396b00
    OR (
        COALESCE(ss.n_resolved, 0) >= 8
        AND ss.med_hold_s BETWEEN 180 AND 21600
        AND COALESCE(ss.pct_le_60s, 1) <= 0.25
        AND w.n_txs >= 400
        AND COALESCE(cl.clone_overlap, 0) < 3
        AND DATE_DIFF('hour', w.last_ts, CURRENT_TIMESTAMP) <= 168
    )
ORDER BY
    is_seed DESC,
    w.days_active DESC,
    w.n_txs DESC
LIMIT 5000
