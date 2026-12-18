-- dune_sol_copyable_7d.sql — True Single-Pass Solana Non-Sniper Mid-Curve & Swing Winners
WITH
quotes AS (
    SELECT address FROM (VALUES
        ('So11111111111111111111111111111111111111112'),
        ('EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v'),
        ('Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB'),
        ('USD1ttGY1N17NEEHLmELoaybftRBUSErhqYiQzvEmuB')
    ) AS t(address)
),

raw_legs AS (
    SELECT
        trader_id AS wallet,
        block_time,
        amount_usd,
        project,
        trade_source,
        CASE
            WHEN token_bought_mint_address NOT IN (SELECT address FROM quotes) THEN token_bought_mint_address
            ELSE token_sold_mint_address
        END AS mint,
        CASE
            WHEN token_bought_mint_address NOT IN (SELECT address FROM quotes) THEN 1
            ELSE 0
        END AS is_buy,
        CASE
            WHEN token_bought_mint_address NOT IN (SELECT address FROM quotes) THEN token_bought_amount
            ELSE token_sold_amount
        END AS qty
    FROM dex_solana.trades
    WHERE block_date >= CURRENT_DATE - INTERVAL '10' DAY
      AND block_time >= CURRENT_TIMESTAMP - INTERVAL '10' DAY
      AND project IN ('pumpdotfun', 'pumpswap', 'launchlab', 'meteora', 'raydium', 'raydium_clmm')
      AND amount_usd BETWEEN 10.0 AND 150000.0
      AND (
          (token_bought_mint_address NOT IN (SELECT address FROM quotes) AND token_sold_mint_address IN (SELECT address FROM quotes) AND token_bought_amount > 0)
          OR
          (token_sold_mint_address NOT IN (SELECT address FROM quotes) AND token_bought_mint_address IN (SELECT address FROM quotes) AND token_sold_amount > 0)
      )
),

per_token AS (
    SELECT
        wallet,
        mint,
        MIN(CASE WHEN is_buy = 1 THEN block_time END) AS first_buy_ts,
        MIN(CASE WHEN is_buy = 0 THEN block_time END) AS first_sell_ts,
        MAX(block_time) AS last_ts,
        MAX(CASE WHEN is_buy = 0 THEN block_time END) AS last_sell_ts,
        SUM(CASE WHEN is_buy = 1 THEN amount_usd ELSE 0 END) AS spent_usd,
        SUM(CASE WHEN is_buy = 0 THEN amount_usd ELSE 0 END) AS earned_usd,
        SUM(CASE WHEN is_buy = 1 THEN qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN is_buy = 0 THEN qty ELSE 0 END) AS qty_sold,
        COUNT(*) FILTER (WHERE is_buy = 1) AS n_buys,
        COUNT(*) FILTER (WHERE is_buy = 0) AS n_sells,
        MAX(CASE WHEN is_buy = 1 AND project IN ('pumpdotfun', 'launchlab') THEN 1 ELSE 0 END) AS bought_on_curve,
        MAX(CASE WHEN trade_source = '6Vo3245eszAb5wuqEMw8mGdbfRUdKbHhDHP5LcaGuTAB' THEN 1 ELSE 0 END) AS used_pump_app,
        approx_percentile(CASE WHEN is_buy = 1 AND qty > 1000 THEN (amount_usd / qty) * 1e9 END, 0.5) AS entry_fdv_usd
    FROM raw_legs
    GROUP BY 1, 2
),

enriched_tokens AS (
    SELECT
        p.*,
        MIN(p.first_buy_ts) OVER (PARTITION BY p.mint) AS mint_launch_ts,
        COUNT(*) OVER (PARTITION BY p.mint) AS mint_traders,
        SUM(p.spent_usd + p.earned_usd) OVER (PARTITION BY p.mint) AS mint_vol_usd,
        CAST(SUM(p.n_buys + p.n_sells) OVER (PARTITION BY p.mint) AS DOUBLE)
            / NULLIF(CAST(COUNT(*) OVER (PARTITION BY p.mint) AS DOUBLE), 0) AS swaps_per_trader,
        LAG(p.first_buy_ts) OVER (PARTITION BY p.mint ORDER BY p.first_buy_ts, p.wallet) AS prev_buy_ts
    FROM per_token p
),

eps AS (
    SELECT
        e.*,
        CASE
            WHEN e.mint_traders >= 60
             AND e.mint_vol_usd >= 15000.0
             AND e.swaps_per_trader <= 10.5
            THEN 1
            ELSE 0
        END AS is_legit,
        e.earned_usd - e.spent_usd AS pnl_usd,
        e.earned_usd / NULLIF(e.spent_usd, 0) AS roi_x,
        CASE WHEN e.entry_fdv_usd > 0 THEN e.spent_usd / e.entry_fdv_usd ELSE 0.0 END AS fdv_impact_ratio,
        GREATEST(date_diff('second', e.first_buy_ts, COALESCE(e.first_sell_ts, e.last_ts)), 0) AS first_sell_hold_s,
        GREATEST(date_diff('second', e.first_buy_ts, COALESCE(e.last_sell_ts, e.last_ts)), 0) AS hold_s,
        GREATEST(date_diff('second', e.mint_launch_ts, e.first_buy_ts), 0) AS entry_after_launch_s,
        CASE
            WHEN e.qty_bought > 0 AND (e.qty_sold >= e.qty_bought * 0.70 OR e.earned_usd >= e.spent_usd * 0.50) THEN 'sold'
            WHEN e.last_ts < CURRENT_TIMESTAMP - INTERVAL '24' HOUR THEN 'dead'
            ELSE 'open'
        END AS state
    FROM enriched_tokens e
    WHERE e.first_buy_ts IS NOT NULL
      AND (e.first_sell_ts IS NULL OR e.first_sell_ts >= e.first_buy_ts)
      AND e.spent_usd BETWEEN 35.0 AND 50000.0
      AND e.qty_sold <= e.qty_bought * 1.05
),

wallet_stats AS (
    SELECT
        e.wallet,
        COUNT(*) AS toks_7d,
        COUNT(DISTINCT DATE_TRUNC('day', e.first_buy_ts)) AS active_days,
        COUNT(*) FILTER (WHERE e.state <> 'open') AS n_resolved,
        COUNT(*) FILTER (WHERE e.state = 'open') AS n_open,
        COUNT(*) FILTER (WHERE e.state = 'dead') AS n_dead,
        COUNT(*) FILTER (WHERE e.state <> 'open' AND e.pnl_usd > 0) AS n_wins,
        COUNT(*) FILTER (WHERE e.state <> 'open' AND e.pnl_usd <= 0) AS n_losses,
        COUNT(*) FILTER (WHERE e.state <> 'open' AND e.roi_x < 0.50) AS n_severe_losses,
        COUNT(*) FILTER (WHERE e.is_legit = 1) * 1.0 / NULLIF(COUNT(*), 0) AS legit_tok_share,
        approx_percentile(e.mint_traders, 0.5) AS med_mint_traders,
        COUNT(*) FILTER (WHERE e.bought_on_curve = 1) AS curve_toks,
        COUNT(*) FILTER (WHERE e.entry_fdv_usd < 45000) AS lowcap_toks,
        SUM(e.pnl_usd) FILTER (WHERE e.state <> 'open') AS realized_pnl,
        MAX(e.pnl_usd) FILTER (WHERE e.state <> 'open') AS best_pnl,
        SUM(e.pnl_usd) FILTER (WHERE e.state <> 'open')
            - COALESCE(MAX(e.pnl_usd) FILTER (WHERE e.state <> 'open'), 0) AS pnl_ex_best,
        COUNT(*) FILTER (WHERE e.state <> 'open' AND e.pnl_usd > 0) * 1.0
            / NULLIF(COUNT(*) FILTER (WHERE e.state <> 'open'), 0) AS wr,
        approx_percentile(e.roi_x, 0.5) FILTER (WHERE e.state <> 'open') AS med_roi_x,
        approx_percentile(e.roi_x, 0.75) FILTER (WHERE e.state <> 'open') AS p75_roi_x,
        approx_percentile(e.spent_usd, 0.5) AS med_cost_usd,
        approx_percentile(e.entry_fdv_usd, 0.25) AS p25_entry_fdv_usd,
        approx_percentile(e.entry_fdv_usd, 0.5) AS med_entry_fdv_usd,
        approx_percentile(e.fdv_impact_ratio, 0.5) FILTER (WHERE e.entry_fdv_usd < 45000) AS med_lowcap_fdv_impact,
        approx_percentile(e.first_sell_hold_s, 0.5) FILTER (WHERE e.state <> 'open') AS med_first_sell_hold_s,
        approx_percentile(e.hold_s, 0.5) FILTER (WHERE e.state <> 'open') AS med_hold_s,
        approx_percentile(e.hold_s, 0.5) FILTER (WHERE e.state <> 'open' AND e.pnl_usd > 0) AS med_win_hold_s,
        approx_percentile(e.entry_after_launch_s, 0.5) AS med_entry_after_launch_s,
        AVG(CASE WHEN e.state <> 'open' AND e.first_sell_hold_s < 60 THEN 1.0 WHEN e.state <> 'open' THEN 0.0 END) AS share_under_60s,
        AVG(CASE WHEN e.state <> 'open' AND e.first_sell_hold_s < 120 THEN 1.0 WHEN e.state <> 'open' THEN 0.0 END) AS share_first_sell_under_120s,
        approx_percentile(e.n_buys, 0.5) AS med_buys,
        approx_percentile(e.n_sells, 0.5) FILTER (WHERE e.state = 'sold') AS med_sells,
        COUNT(*) FILTER (WHERE e.prev_buy_ts IS NOT NULL AND date_diff('second', e.prev_buy_ts, e.first_buy_ts) BETWEEN 0 AND 10) AS followed_peer_0_10s_toks,
        date_diff('hour', MAX(e.last_ts), CURRENT_TIMESTAMP) AS hours_ago
    FROM eps e
    GROUP BY 1
)

SELECT
    ws.wallet,
    ws.active_days,
    ws.hours_ago,
    ws.toks_7d,
    ws.n_resolved,
    ws.n_open,
    ws.n_dead,
    ws.n_wins,
    ws.n_losses,
    ws.n_severe_losses,
    ROUND(ws.wr * 100.0, 1) AS wr_pct,
    ROUND(ws.realized_pnl, 0) AS pnl_7d_usd,
    ROUND(ws.pnl_ex_best, 0) AS pnl_ex_best_usd,
    ROUND(ws.med_roi_x, 2) AS med_roi_x,
    ROUND(ws.p75_roi_x, 2) AS p75_roi_x,
    ROUND(ws.med_cost_usd, 0) AS med_cost_usd,
    ROUND(ws.p25_entry_fdv_usd, 0) AS p25_entry_fdv_usd,
    ROUND(ws.med_entry_fdv_usd, 0) AS med_entry_fdv_usd,
    ROUND(ws.med_entry_after_launch_s / 60.0, 1) AS med_entry_delay_min,
    ROUND(ws.med_first_sell_hold_s / 60.0, 1) AS med_first_sell_min,
    ROUND(ws.med_hold_s / 60.0, 1) AS med_hold_min,
    ROUND(ws.med_win_hold_s / 60.0, 1) AS med_win_hold_min,
    ROUND(ws.share_under_60s * 100.0, 1) AS pct_under_60s,
    CAST(ws.med_buys AS INTEGER) AS med_buys,
    CAST(COALESCE(ws.med_sells, 1) AS INTEGER) AS med_sells,
    ws.curve_toks,
    ws.lowcap_toks,
    ROUND(ws.legit_tok_share, 2) AS legit_tok_share,
    CAST(ws.med_mint_traders AS INTEGER) AS med_mint_traders,
    ws.followed_peer_0_10s_toks
FROM wallet_stats ws
WHERE ws.wallet NOT IN (
        'GPfiRvak6DPs5c6bXdDf9MfX8YvCkcromSMx5CZC5jDR',
        'D4BrAUCcJz9ekWiHzN8gfMvNQu5kJgmw9kuK3xdJrxP7',
        '9DVyABxNF52RvCZVsPNybae6UQSboVVi85yGP7JrmcGo',
        'J8VVFyTVDgqozijuwN2kNR9ECVQrW146FbtozmZtpJFe',
        'DVT9L7Z4DtHWCn4JShSGbiUD4nb1scuT76speJwh178E',
        'EEVor9EYBtBNsmszJnuqrT9mpohyox72aA1K8gozkevn',
        '5nfHyFA3pfTDGXhh1hknm82zSCVwUooGPn57pX8NqEnM',
        '4ELJiHdoF4jUdDyabEzPDAAqydfHUS9WyrDUVsv7MTMU',
        '9wuakq7EDKysNCgj1E3RpT5sYstYtJ26KQWqBskv4XZr',
        'DGW2NH9FM36Kq6jypj3fgv9tnqaa5WVU4e2eBxHxhsxt',
        '8RxJr9p6oZVXiv9f4R8jQgjeJimhHAZqi8mSJXdzLxm9'
      )
  AND ws.toks_7d BETWEEN 5 AND 130
  AND ws.n_resolved >= 5
  AND (ws.n_open + ws.n_dead) * 1.0 / ws.toks_7d <= 0.45
  AND ws.wr >= 0.56
  AND ws.n_severe_losses * 1.0 / ws.n_resolved <= 0.22
  AND ws.realized_pnl >= 900.0
  AND ws.pnl_ex_best >= 250.0
  AND ws.med_roi_x >= 1.05
  AND ws.hours_ago <= 144
  AND ws.legit_tok_share >= 0.55
  AND ws.med_cost_usd BETWEEN 40.0 AND 25000.0
  AND ws.med_first_sell_hold_s >= 120
  AND ws.med_hold_s >= 180
  AND COALESCE(ws.share_under_60s, 0) <= 0.25
  AND COALESCE(ws.med_entry_after_launch_s, 120) >= 60
  AND COALESCE(ws.med_entry_fdv_usd, 30000) BETWEEN 7500 AND 25000000
  AND ws.followed_peer_0_10s_toks * 1.0 / ws.toks_7d <= 0.45
ORDER BY
    ws.realized_pnl DESC
LIMIT 150
