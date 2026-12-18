-- 694f leader book. Table: erc20_robinhood.evt_Transfer (probe: bot_meme 8227).
-- Copier 0x694F2e…994A0. Do not add it to a roster.
-- If this times out, change both INTERVAL '14' DAY to '7'.
-- Tags are labels only — they do not filter.

WITH
quotes AS (
    SELECT addr FROM (
        VALUES
            (0x0bd7d308f8e1639fab988df18a8011f41eacad73),
            (0x5fc5360d0400a0fd4f2af552add042d716f1d168),
            (0x0000000000000000000000000000000000000000)
    ) AS t(addr)
),

skip_addr AS (
    SELECT addr FROM (
        VALUES
            (0x694F2e194929Ac94eB379368eb6f4CD7452994A0), -- 694f
            (0x5e67a2cfb439dd132b2dbcf5836fca5d335fabf4), -- helper
            (0x8366a39cc670b4001a1121b8f6a443a643e40951), -- pool manager
            (0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc), -- gmgn
            (0x8876789976decbfcbbbe364623c63652db8c0904), -- ur
            (0x53bf6b0684ec7ef91e1387da3d1a1769bc5a6f77), -- ur2
            (0xed090594a014208a177bb23fbb921aa3997eb1f9), -- x39
            (0x6dbac9160fae84acf9be1088821604e90f3a8970),
            (0x1319402928807ca1188014bd55f43c63eb794f2d),
            (0xe492912f37c2a4eca45d42dc67548f4c6cd7ce2b),
            (0xcaf681a66d020601342297493863e78c959e5cb2),
            (0x56b2e2ee0487223663b458cf3492bccbe04536f2),
            (0xe5e702641ea86f4ae6cc3cdaed2b886f976be044)
    ) AS t(addr)
),

known AS (
    SELECT addr, tag FROM (
        VALUES
            (0x9d34151abe8d1594e74f463d350840119ab0689b, '9d34'),
            (0x4d9644d05fe2123b4eafa8d7fd31b0ea430726f3, '4d96'),
            (0xffe50d0914f9bdebb2e431886ca196086ac41ecf, 'ffe50'),
            (0x2fd1887e5d99014cb0b8884f06560ed20d65003d, 'pitch'),
            (0xd24b0d008ea29ef7352dacd29650fa1cba1f1142, 'd24b'),
            (0x3475831749ea6c9992e638d01427453b9cc83a12, '347583'),
            (0x40e56fa7759c1bdc67764fcd76c8ee7bc9486c08, '40e5'),
            (0x3a1345bc81e8479438234826f52e885f6817e4ef, '3a13'),
            (0xa64c6369c0d4c61aeee1f8997bcfb4022f2c614b, 'a64c63'),
            (0xca1a2fb7f3179d887504966b25d1606978adcd42, 'ca1a2f'),
            (0x82e159d63e585067e9fa3a4bba7d992fbc667751, '82e159'),
            (0x2989a8202739172cd32ee3e0ebf8f92ee8b931c6, '2989a8'),
            (0x2ce9d43d1cba6ae31d7f07bfe0098dfa2d833373, 'rob026'),
            (0xf0f8a6479a428edd0eab965e624800585b62972c, '0xxxmm'),
            (0x39e47b4bfe4639f258c8e9e3e30982a30cf9b031, '39e47-peer'),
            (0x9c7769b47d70299d7b843593a35f362d9242d075, '9c7769-peer')
    ) AS t(addr, tag)
),

bot_buys AS (
    SELECT
        evt_tx_hash      AS tx,
        contract_address AS token,
        MIN(evt_block_number) AS blk
    FROM erc20_robinhood.evt_Transfer
    WHERE evt_block_time >= CURRENT_TIMESTAMP - INTERVAL '14' DAY
      AND "to" = 0x694F2e194929Ac94eB379368eb6f4CD7452994A0
      AND contract_address NOT IN (SELECT addr FROM quotes)
    GROUP BY 1, 2
),

bot_toks AS (
    SELECT DISTINCT token FROM bot_buys
),

-- Anyone who received a 694f token. Contracts with a creation trace dropped.
cand AS (
    SELECT
        t."to"              AS wallet,
        t.contract_address  AS token,
        t.evt_block_number  AS blk
    FROM erc20_robinhood.evt_Transfer t
    INNER JOIN bot_toks tok ON t.contract_address = tok.token
    WHERE t.evt_block_time >= CURRENT_TIMESTAMP - INTERVAL '14' DAY
      AND t."to" NOT IN (SELECT addr FROM skip_addr)
      AND t.contract_address NOT IN (SELECT addr FROM quotes)
      AND NOT EXISTS (
          SELECT 1
          FROM robinhood.creation_traces ct
          WHERE ct.address = t."to"
      )
),

-- One credit per (694f tx, wallet): latest receipt of that token in [B-8, B].
hits AS (
    SELECT
        c.wallet,
        b.tx,
        b.token,
        b.blk - MAX(c.blk) AS d
    FROM bot_buys b
    INNER JOIN cand c
        ON c.token = b.token
       AND c.blk BETWEEN b.blk - 8 AND b.blk
    GROUP BY 1, 2, 3, b.blk
),

scored AS (
    SELECT
        wallet,
        COUNT(*) AS matched,
        COUNT(DISTINCT token) AS n_tokens,
        SUM(CASE WHEN d = 0 THEN 1 ELSE 0 END) AS n0,
        SUM(CASE WHEN d = 1 THEN 1 ELSE 0 END) AS n1,
        SUM(CASE WHEN d = 2 THEN 1 ELSE 0 END) AS n2,
        ROUND(100.0 * SUM(CASE WHEN d = 1 THEN 1 ELSE 0 END)
              / NULLIF(COUNT(*), 0), 1) AS n1_pct,
        ROUND(100.0 * SUM(CASE WHEN d = 0 THEN 1 ELSE 0 END)
              / NULLIF(COUNT(*), 0), 1) AS n0_pct
    FROM hits
    GROUP BY 1
    HAVING COUNT(*) >= 8
),

graded AS (
    SELECT
        s.*,
        CASE
            WHEN s.n0_pct >= 90 THEN 'peer'
            WHEN s.n1_pct >= 70 AND s.n0_pct < 40 THEN 'leader'
            ELSE 'mixed'
        END AS role
    FROM scored s
),

share AS (
    SELECT
        a.wallet AS w1,
        b.wallet AS w2,
        COUNT(*) AS shared
    FROM (SELECT DISTINCT wallet, token FROM hits) a
    INNER JOIN (SELECT DISTINCT wallet, token FROM hits) b
        ON a.token = b.token AND a.wallet < b.wallet
    INNER JOIN graded g1 ON g1.wallet = a.wallet AND g1.role = 'leader'
    INNER JOIN graded g2 ON g2.wallet = b.wallet AND g2.role = 'leader'
    GROUP BY 1, 2
),

twin AS (
    SELECT s.w1, s.w2
    FROM share s
    INNER JOIN graded a ON a.wallet = s.w1
    INNER JOIN graded b ON b.wallet = s.w2
    WHERE s.shared * 1.0 / LEAST(a.n_tokens, b.n_tokens) >= 0.90
),

twin_list AS (
    SELECT
        wallet,
        ARRAY_JOIN(ARRAY_AGG(CAST(other AS VARCHAR) ORDER BY CAST(other AS VARCHAR)), ',') AS twins
    FROM (
        SELECT w1 AS wallet, w2 AS other FROM twin
        UNION ALL
        SELECT w2, w1 FROM twin
    ) u
    GROUP BY 1
)

SELECT
    COALESCE(k.tag, '')                         AS tag,
    g.role,
    CAST(g.wallet AS VARCHAR)                   AS wallet,
    g.matched,
    g.n_tokens,
    g.n0,
    g.n1,
    g.n2,
    g.n1_pct,
    g.n0_pct,
    COALESCE(tl.twins, '')                      AS twins
FROM graded g
LEFT JOIN known k ON k.addr = g.wallet
LEFT JOIN twin_list tl ON tl.wallet = g.wallet
ORDER BY
    CASE g.role WHEN 'leader' THEN 0 WHEN 'mixed' THEN 1 ELSE 2 END,
    g.n1 DESC
