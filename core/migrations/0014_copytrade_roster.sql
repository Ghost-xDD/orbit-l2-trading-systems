-- Copytrade roster (2026-07-23 pivot, M1). See
-- docs/superpowers/plans/2026-07-23-copytrade-follower.md.
--
-- `leaders` is the durable source of truth for the roster — mirrors
-- `control`'s DB-first-then-memory pattern (`RosterState`/`Store::upsert_leader`)
-- exactly, so a dashboard edit (M4) survives a restart and `COPY_LEADERS`
-- only ever seeds it (`ON CONFLICT DO NOTHING`), never overwrites a row the
-- operator has since edited.
--
-- NOTE: `min_buy_weth`/`mc_floor_weth`/`mc_ceiling_weth` are WETH- not
-- USD-denominated, unlike the plan doc's human-readable "$30"/"$5-200K"
-- phrasing — this chain has no on-chain USD oracle (same reason
-- `positions.entry_mc_weth`/`Config::entry_min_mc_weth` are WETH-denominated
-- elsewhere in this codebase; see that column's migration `0013`).
CREATE TABLE leaders (
    address TEXT PRIMARY KEY,                    -- lowercase 0x...
    handle TEXT NOT NULL,
    enabled BOOLEAN NOT NULL DEFAULT true,
    size_weth NUMERIC NOT NULL,                   -- fixed per-copy size (locked decision #2)
    mc_floor_weth NUMERIC,                        -- NULL = no floor
    mc_ceiling_weth NUMERIC,                       -- NULL = no ceiling
    min_buy_weth NUMERIC NOT NULL DEFAULT 0,      -- dust filter, on the LEADER's buy size
    exit_mode TEXT NOT NULL DEFAULT 'mirror',     -- 'mirror' | 'backstop_only'
    added_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Which roster wallet's buy triggered this position (dashboard per-leader
-- PnL, M4). No FK to `leaders`: a position's attribution must survive the
-- leader later being removed from the roster (plan's "Safety semantic" note)
-- rather than being cascaded away or blocked by a constraint.
ALTER TABLE positions ADD COLUMN entry_leader TEXT;

-- Shadow measurement log (the plan's "Shadow measurement" section). One row
-- per OBSERVED leader trade that passed the dust filter (pure noise —
-- transferIn/Out, LP add/remove, sub-dust clips — is never logged here, only
-- ever debug-traced). `actionable = false` rows are Layer-B-only (latency
-- mark, no revm sim, no position); `actionable = true` rows got the full
-- Layer A revm sim + a shadow paper position (`position_id`).
CREATE TABLE leader_trades (
    id BIGSERIAL PRIMARY KEY,
    leader TEXT NOT NULL,
    token TEXT NOT NULL,
    side TEXT NOT NULL,                 -- 'buy' | 'sell'
    actionable BOOLEAN NOT NULL,
    leader_price_weth NUMERIC,
    leader_mc_weth NUMERIC,
    our_mark_price_weth NUMERIC,        -- Layer B
    our_revm_price_weth NUMERIC,        -- Layer A (actionable only)
    haircut_bps INT,                    -- Layer A
    slippage_bps NUMERIC,               -- vs leader_price_weth (Layer B)
    latency_ms BIGINT,
    our_size_weth NUMERIC,
    gas_weth NUMERIC,
    position_id BIGINT,                 -- set when this candidate opened a position
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_leader_trades_leader ON leader_trades(leader, created_at);
