-- Venue-agnostic route model (2026-07-24 plan: "Production-Grade
-- Venue-Agnostic Copytrade"). `launches` stays the V3-only execution-path
-- table it always was (unchanged, still used verbatim by the unchanged V3
-- adapter); this migration adds a venue-agnostic sibling for routes that
-- have no execution adapter yet (V2/V4/unknown), plus provenance columns
-- on `leader_trades` and an immutable route snapshot on `positions` so a
-- held position never needs to re-resolve its route.

CREATE TABLE IF NOT EXISTS venue_registry (
    id BIGSERIAL PRIMARY KEY,
    token_address TEXT NOT NULL,
    venue TEXT NOT NULL, -- 'v2' | 'v3' | 'v4' | 'unknown'
    pool_address TEXT,   -- V2 pair / V3 pool address, lowercase hex; NULL for v4
    pool_id TEXT,        -- V4 PoolId (bytes32 hex); NULL otherwise
    weth_is_token0 BOOLEAN,
    fee_tier INT,
    resolve_source TEXT NOT NULL, -- 'cache' | 'registry' | 'receipt' | 'factory_scan'
    confidence TEXT NOT NULL,     -- 'verified' | 'inferred' | 'observed'
    route_json JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (token_address, venue)
);

CREATE INDEX IF NOT EXISTS idx_venue_registry_token ON venue_registry(token_address);

ALTER TABLE leader_trades
    ADD COLUMN IF NOT EXISTS venue TEXT,
    ADD COLUMN IF NOT EXISTS resolve_source TEXT,
    ADD COLUMN IF NOT EXISTS route_confidence TEXT,
    ADD COLUMN IF NOT EXISTS route_json JSONB;

-- Immutable route snapshot: the manager must never re-resolve a route
-- while holding a position (see `venues` module doc comment / plan
-- acceptance criteria). Backfilled 'v3' for existing rows since every
-- position opened before this migration used the V3-only execution path.
ALTER TABLE positions
    ADD COLUMN IF NOT EXISTS route_venue TEXT NOT NULL DEFAULT 'v3',
    ADD COLUMN IF NOT EXISTS route_json JSONB;
