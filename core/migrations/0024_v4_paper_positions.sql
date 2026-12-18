-- V4 paper positions (2026-07-26 plan Phase 2's "paper positions" slice).
--
-- Deliberately a SEPARATE table from `positions`/`launches`, not a widened
-- `Position`/`TokenLaunch` — `execution::manager::manage_position`'s V3 loop
-- has several genuinely V3-shaped internals beyond just "which pool": the
-- honeypot re-sim, the dual-balance (`balanceOf(pool)`) liquidity-pull rug
-- check, and the live WS `Swap`-event-on-a-pool-address price feed all
-- assume a constant-product AMM pair contract, which V4's singleton
-- `PoolManager` + flash-accounting model doesn't have an equivalent of.
-- Retrofitting all of that in one pass — on the same loop that also manages
-- LIVE V3 capital — was judged too much blast radius for this slice. This
-- table instead backs a small, additive, paper-only V4 position
-- manager (`execution::v4_paper`) that reuses the venue-agnostic PIECES of
-- the V3 manager that already are pure price/time math
-- (`execution::manager::{decide_exit,ExitInputs,ExitParams,ExitPolicy}`)
-- without touching `manage_position` itself. See that module's doc comment.
--
-- `pool_id` (not the full PoolKey) is stored — the key itself lives in
-- `v4_pools` (migration `0022`) and is re-fetched from there at
-- respawn/mark-price time, same "don't duplicate the verified key" posture
-- `positions.route_venue` takes for V3 (route re-resolution, not
-- re-verification, is what's avoided).
CREATE TABLE v4_paper_positions (
    id BIGSERIAL PRIMARY KEY,
    token_address TEXT NOT NULL,
    pool_id TEXT NOT NULL,
    leader TEXT,
    state TEXT NOT NULL DEFAULT 'open', -- 'open' | 'closed'
    entry_price_weth NUMERIC NOT NULL,
    size_tokens NUMERIC NOT NULL,
    size_weth_in NUMERIC NOT NULL,
    weth_out NUMERIC NOT NULL DEFAULT 0,
    peak_price_weth NUMERIC,
    ladder_stage INT NOT NULL DEFAULT 0,
    close_reason TEXT,
    opened_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    closed_at TIMESTAMPTZ
);
CREATE INDEX idx_v4_paper_positions_open_token ON v4_paper_positions(token_address) WHERE state = 'open';
