-- Launchpad entrypoint learning (design 2026-07-29 §7). Every V4 leader trade
-- upserts the surface it used, so a new gated launchpad is visible on its
-- FIRST leader buy rather than after 64 silent v4_sim_unsellable rows.
--
-- `family_hash` (chain, selector, unlocker codehash, hook codehash) is the
-- adapter lookup key: it survives a launchpad redeploying the same code for a
-- new token, which an address-keyed hash would treat as a brand-new surface.
CREATE TABLE IF NOT EXISTS launchpad_surfaces (
  chain_id             BIGINT NOT NULL,
  surface_hash         TEXT PRIMARY KEY,
  family_hash          TEXT NOT NULL,
  tx_to                TEXT NOT NULL,
  selector             TEXT NOT NULL,
  unlocker             TEXT,
  unlocker_codehash    TEXT,
  hooks                TEXT[] NOT NULL DEFAULT '{}',
  hook_codehash        TEXT,
  -- unknown | suspected | confirmed | ungated
  gate_state           TEXT NOT NULL DEFAULT 'unknown',
  adapter_id           TEXT,
  buy_ok_count         BIGINT NOT NULL DEFAULT 0,
  sell_ok_count        BIGINT NOT NULL DEFAULT 0,
  missed_buy_count     BIGINT NOT NULL DEFAULT 0,
  -- Ranks the adapter backlog. Notional, not buy count: one 120 ETH miss
  -- outranks fifty dust buys.
  missed_notional_weth DOUBLE PRECISION NOT NULL DEFAULT 0,
  first_seen_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
  last_seen_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
  example_tx           TEXT NOT NULL,
  notes                TEXT
);

CREATE INDEX IF NOT EXISTS launchpad_surfaces_family_idx
  ON launchpad_surfaces (family_hash);
CREATE INDEX IF NOT EXISTS launchpad_surfaces_backlog_idx
  ON launchpad_surfaces (missed_notional_weth DESC)
  WHERE adapter_id IS NULL;

-- Observability on the trade rows themselves, so the copy funnel can be
-- queried in SQL without joining through JSON.
ALTER TABLE leader_trades ADD COLUMN IF NOT EXISTS leader_tx_to TEXT;
ALTER TABLE leader_trades ADD COLUMN IF NOT EXISTS leader_tx_selector TEXT;
ALTER TABLE leader_trades ADD COLUMN IF NOT EXISTS leader_unlocker TEXT;
ALTER TABLE leader_trades ADD COLUMN IF NOT EXISTS execution_surface_json JSONB;

CREATE INDEX IF NOT EXISTS leader_trades_launchpad_gate_idx
  ON leader_trades (gate_reason)
  WHERE gate_reason LIKE 'launchpad%';
