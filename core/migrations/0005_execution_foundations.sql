-- Execution-phase foundations (Milestone 0 of the exits-first execution plan,
-- docs/superpowers/plans/2026-07-12-memecoin-radar-execution.md). Nothing trades
-- yet; this is the persistence layer the paper-mode position manager (M1) and,
-- later, the real executor (M3) write through. State transitions are written
-- SYNCHRONOUSLY before the action they describe is treated as done (spec §9
-- crash recovery) — same discipline as `persist_and_broadcast`.

-- One row per managed position (paper or live). NUMERIC everywhere money/price
-- lives; per the store-layer NUMERIC gotcha, every SELECT casts back to float8.
CREATE TABLE positions (
    id BIGSERIAL PRIMARY KEY,
    token_address TEXT NOT NULL REFERENCES launches(token_address),
    mode TEXT NOT NULL,                  -- 'paper' | 'live'
    state TEXT NOT NULL,                 -- 'open' | 'exiting' | 'closed'
    entry_price_weth NUMERIC NOT NULL,   -- avg entry (WETH per token)
    size_tokens NUMERIC NOT NULL,        -- current remaining token balance
    size_weth_in NUMERIC NOT NULL,       -- total WETH spent entering
    weth_out NUMERIC NOT NULL DEFAULT 0, -- realized WETH out so far
    peak_price_weth NUMERIC,             -- high-water mark, for the trailing stop
    ladder_stage INT NOT NULL DEFAULT 0, -- 0=none, 1=sold @tp1, 2=sold @tp2
    opened_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    closed_at TIMESTAMPTZ,
    close_reason TEXT                     -- 'tp_ladder','trailing','stop_loss','rug_sim',
                                         -- 'rug_liquidity','time_decay','kill','manual'
);
-- Boot recovery (`open_positions()`) scans for the non-terminal set.
CREATE INDEX idx_positions_open ON positions(state) WHERE state <> 'closed';

-- Every order attempt (buy/sell), paper or live. `tx_hash` is NULL for paper.
CREATE TABLE orders (
    id BIGSERIAL PRIMARY KEY,
    position_id BIGINT NOT NULL REFERENCES positions(id),
    side TEXT NOT NULL,                  -- 'buy' | 'sell'
    mode TEXT NOT NULL,                  -- 'paper' | 'live'
    requested_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    tx_hash TEXT,                        -- NULL for paper fills
    status TEXT NOT NULL,                -- 'pending','filled','failed','replaced'
    weth_amount NUMERIC,
    token_amount NUMERIC,
    fill_price_weth NUMERIC,
    slippage_bps_used BIGINT,
    error TEXT
);
CREATE INDEX idx_orders_position ON orders(position_id, requested_at DESC);

-- Single-row switch state that survives a restart. The in-memory
-- `ControlState` (atomics) is the hot-path read; every mutation writes here
-- FIRST (synchronously) so a crash can never lose a kill. The `id BOOL ... CHECK
-- (id)` idiom pins the table to exactly one row.
CREATE TABLE control (
    id BOOL PRIMARY KEY DEFAULT true CHECK (id),
    mode TEXT NOT NULL DEFAULT 'paper', -- 'paper' | 'confirm' | 'auto'
    killed BOOL NOT NULL DEFAULT false,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
INSERT INTO control (id) VALUES (true) ON CONFLICT (id) DO NOTHING;
