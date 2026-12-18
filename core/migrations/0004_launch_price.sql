-- Launch-price baseline (closes the "no `ran` label in Phase 1" gap —
-- docs/TOFIX.md #4). Pinned once, from the token's first observed post-gate
-- swap (see `pipeline::run`), never overwritten afterward — mirrors the
-- pin-once pattern already used for `safety_verdicts.pool_supply_pct`.
-- NULL for tokens that never had a baseline captured (pre-migration rows, or
-- a token that passed the gate but was never actually traded), which
-- `outcomes::evaluate_token` treats as "unknown", not a fabricated 0.
ALTER TABLE launches ADD COLUMN launch_price_weth NUMERIC;
