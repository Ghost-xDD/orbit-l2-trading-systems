-- FR step 3 of 4 — netted quote-funded buys on tier-A tokens. Robinhood, 60d.
--
-- HOW TO LINK: replace  QUERY_S1  below with  query_NNNNNNN  from step 1.
-- Then save this query; its own number becomes  QUERY_S3  for step 4.
--
-- Each transaction is netted per asset so routing hops cancel. A "buy"
-- is a tx where exactly one tier-A token nets positive and the wallet
-- spent >= $5 of ETH/WETH/USDG. Wallets kept: >= 20 such buys across
-- >= 8 tokens on >= 15 days, plus the 16 known wallets (labeled).
--
-- Output: one row per buy.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month
),

known AS (
    SELECT addr, label
    FROM (VALUES
        (0x547dd6e4b0296446837d15776e1d9318ba20824f, 'gold_547dd6'),
        (0x2a16e2aaa49774d4446b1b5732872cf932396b00, 'gold_2a16'),
        (0x3a1345bc81e8479438234826f52e885f6817e4ef, 'gold_3a13'),
        (0x652c7044fc27da2cec992c9df4cdc69af35d6df0, 'reject_652c_gmgn10'),
        (0xee924367213ae3764b57d5b9a6214c8188d34060, 'reject_ee92_gmgn15'),
        (0x4b82847c82087ea19418bed079966810f64f39f4, 'reject_4b82_gmgn17'),
        (0x9729585607568dcbf1f5f3802afbf5b221702932, 'reject_9729_gmgn28'),
        (0x0cdf2e360f1405b9cc1811cf58b69aaf262ffcc1, 'reject_0cdf_gmgn23'),
        (0x0acacf8e0f6c2d647c0cfbf6ec1df13c742f2557, 'reject_0acac_gmgn29'),
        (0x6f5e2a95f8124bdb413a07d4ef1920bffa791f72, 'reject_6f5e_lumpy'),
        (0x029192736f089526f271f335773d07162fa29cbe, 'reject_0291'),
        (0x3806e3a3bf947f3f2c57c9e08e8d1cb3c5f13f8b, 'reject_3806_gmgn_lt50'),
        (0x500e152248ea542ab1b8daed3b8dd329d92a670a, 'reject_500e_small'),
        (0x4e58510159c15df4fc7335ae94f488c1c6d47b66, 'reject_4e58_unsold'),
        (0xbc3a21d8875152fbbd1fa8b017cace2d67705017, 'reject_bc3a_group'),
        (0x77016c16d79a8fb9f83b36dc112a6b7498776e5e, 'reject_77016c_pack')
    ) AS t(addr, label)
),

s1     AS (SELECT * FROM QUERY_S1),
tokens AS (SELECT addr AS token FROM s1 WHERE kind = 'token'),
prate  AS (SELECT addr, usd_per_unit FROM s1 WHERE kind = 'rate'),

raw AS (
    SELECT tx_from AS wallet, tx_hash, block_time,
           token_sold_address, token_bought_address, token_sold_amount, token_bought_amount
    FROM dex.trades t
    CROSS JOIN bounds b
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
      AND t.token_sold_amount   > 0
      AND t.token_bought_amount > 0
),

-- only wallets with >= 20 legs buying a tier-A token, or known
wraw AS (
    SELECT r.*
    FROM raw r
    WHERE r.wallet IN (
        SELECT r2.wallet
        FROM raw r2 JOIN tokens t ON r2.token_bought_address = t.token
        GROUP BY 1 HAVING COUNT(*) >= 20
        UNION
        SELECT addr FROM known
    )
),

flows AS (
    SELECT wallet, tx_hash, block_time, token_bought_address AS asset,  token_bought_amount AS dq FROM wraw
    UNION ALL
    SELECT wallet, tx_hash, block_time, token_sold_address   AS asset, -token_sold_amount  AS dq FROM wraw
),

txtok AS (
    SELECT wallet, tx_hash, MIN(block_time) AS block_time, asset AS token,
           SUM(dq) AS net_qty,
           SUM(CASE WHEN SUM(dq) > 0 THEN 1 ELSE 0 END) OVER (PARTITION BY wallet, tx_hash) AS n_pos
    FROM flows f JOIN tokens t ON f.asset = t.token
    GROUP BY 1, 2, 4
),

txq AS (
    SELECT wallet, tx_hash, SUM(dq * p.usd_per_unit) AS quote_usd
    FROM flows f JOIN prate p ON f.asset = p.addr
    GROUP BY 1, 2
),

buys AS (
    SELECT t.wallet, t.tx_hash, t.block_time, t.token,
           t.net_qty AS qty, -q.quote_usd AS usd, -q.quote_usd / t.net_qty AS fill_px
    FROM txtok t JOIN txq q ON t.wallet = q.wallet AND t.tx_hash = q.tx_hash
    WHERE t.net_qty > 0 AND t.n_pos = 1 AND q.quote_usd < -5
),

cands AS (
    SELECT wallet FROM buys
    GROUP BY 1
    HAVING COUNT(*) >= 20 AND COUNT(DISTINCT token) >= 8
       AND COUNT(DISTINCT DATE_TRUNC('day', block_time)) >= 15
    UNION
    SELECT addr FROM known
)

SELECT b.wallet, k.label, b.tx_hash, b.block_time,
       DATE_TRUNC('minute', b.block_time) AS buy_min,
       b.token, b.qty, b.usd, b.fill_px
FROM buys b
JOIN cands c ON b.wallet = c.wallet
LEFT JOIN known k ON b.wallet = k.addr
