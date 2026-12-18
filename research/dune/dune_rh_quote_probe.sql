-- dune_rh_quote_probe.sql — find the quote assets we've been dropping.
--
-- Every query so far recognised three quotes: USDG, WETH, native ETH.
-- Anything else on either side of a trade was treated as a memecoin.
-- Coverage check (token-first CSV vs v2 CSV, 2026-09-11):
--   golds:  82-93% of tokens priced
--   0xee92 (GMGN 15%): 14% of tokens priced
--   0x652c (GMGN 10%): 47% of tokens priced
-- The GMGN inversions live in the 50-86% we never saw.
--
-- Part A: chain-wide, the 40 most-traded assets by distinct traders,
--         with symbols. Anything with 50k+ traders is a quote, not a meme.
-- Part B: for 7 known wallets, every (sold_symbol -> bought_symbol) pair
--         with >= 20 legs, with how many were routed. Shows exactly which
--         path carries the trades we dropped.
--
-- Two result sets via UNION ALL with a `part` column; sort by part, rank.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month
),

wallets AS (
    SELECT addr, label
    FROM (
        VALUES
            (0x547dd6e4b0296446837d15776e1d9318ba20824f, 'gold_547dd6'),
            (0x2a16e2aaa49774d4446b1b5732872cf932396b00, 'gold_2a16'),
            (0x3a1345bc81e8479438234826f52e885f6817e4ef, 'gold_3a13'),
            (0xee924367213ae3764b57d5b9a6214c8188d34060, 'ee92_gmgn15_cov14'),
            (0x652c7044fc27da2cec992c9df4cdc69af35d6df0, '652c_gmgn10_cov47'),
            (0x4b82847c82087ea19418bed079966810f64f39f4, '4b82_gmgn17'),
            (0x9729585607568dcbf1f5f3802afbf5b221702932, '9729_gmgn28')
    ) AS t(addr, label)
),

tape AS (
    SELECT
        t.tx_from AS wallet,
        t.tx_hash,
        t.project,
        t.token_sold_address,
        t.token_bought_address,
        COALESCE(t.token_sold_symbol,   CAST(t.token_sold_address   AS VARCHAR)) AS sold_sym,
        COALESCE(t.token_bought_symbol, CAST(t.token_bought_address AS VARCHAR)) AS bought_sym,
        t.amount_usd
    FROM dex.trades t
    CROSS JOIN bounds b
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
),

-- ---------- Part A ----------
asset_side AS (
    SELECT wallet, token_sold_address AS token, sold_sym AS sym, amount_usd FROM tape
    UNION ALL
    SELECT wallet, token_bought_address AS token, bought_sym AS sym, amount_usd FROM tape
),

assets AS (
    SELECT
        token,
        MIN(sym) AS sym,
        COUNT(DISTINCT wallet) AS traders,
        COUNT(*) AS legs,
        SUM(CASE WHEN amount_usd > 0 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS priced_share
    FROM asset_side
    GROUP BY 1
),

part_a AS (
    SELECT
        'A_assets' AS part,
        ROW_NUMBER() OVER (ORDER BY traders DESC) AS rank,
        NULL AS wallet_label,
        sym AS sold_sym,
        CAST(token AS VARCHAR) AS bought_sym,
        traders,
        legs,
        NULL AS routed_legs,
        ROUND(priced_share, 3) AS priced_share
    FROM assets
),

-- ---------- Part B ----------
wtape AS (
    SELECT t.*, w.label
    FROM tape t
    JOIN wallets w ON t.wallet = w.addr
),

-- a tx is "routed" if it has more than one leg
txn AS (
    SELECT wallet, tx_hash, COUNT(*) AS n_legs
    FROM wtape
    GROUP BY 1, 2
),

pairs AS (
    SELECT
        w.label,
        w.sold_sym,
        w.bought_sym,
        COUNT(*) AS legs,
        SUM(CASE WHEN x.n_legs > 1 THEN 1 ELSE 0 END) AS routed_legs,
        SUM(CASE WHEN w.amount_usd > 0 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS priced_share,
        COUNT(DISTINCT w.token_bought_address) + COUNT(DISTINCT w.token_sold_address) AS distinct_assets
    FROM wtape w
    JOIN txn x ON w.wallet = x.wallet AND w.tx_hash = x.tx_hash
    GROUP BY 1, 2, 3
),

-- collapse memecoin symbols so the pairs table is readable: any asset
-- with < 1000 traders chain-wide becomes '<meme>'
bigsym AS (
    SELECT sym FROM assets WHERE traders >= 1000
),

pairs_c AS (
    SELECT
        label,
        CASE WHEN sold_sym   IN (SELECT sym FROM bigsym) THEN sold_sym   ELSE '<meme>' END AS sold_c,
        CASE WHEN bought_sym IN (SELECT sym FROM bigsym) THEN bought_sym ELSE '<meme>' END AS bought_c,
        SUM(legs) AS legs,
        SUM(routed_legs) AS routed_legs,
        SUM(legs * priced_share) / SUM(legs) AS priced_share
    FROM pairs
    GROUP BY 1, 2, 3
),

part_b AS (
    SELECT
        'B_wallet_pairs' AS part,
        ROW_NUMBER() OVER (ORDER BY label, legs DESC) AS rank,
        label AS wallet_label,
        sold_c AS sold_sym,
        bought_c AS bought_sym,
        NULL AS traders,
        legs,
        routed_legs,
        ROUND(priced_share, 3) AS priced_share
    FROM pairs_c
    WHERE legs >= 20
)

SELECT * FROM part_a WHERE rank <= 40
UNION ALL
SELECT * FROM part_b
ORDER BY part, rank
