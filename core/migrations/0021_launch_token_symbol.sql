-- Human-readable token symbol, best-effort read from the ERC-20's own
-- `symbol()` at the same point we already fetch `total_supply()` (see
-- `chain::token_symbol`'s doc comment). `NULL` until backfilled — the
-- dashboard falls back to the short address exactly like it does today
-- when this is unset (a token whose `symbol()` reverts/decodes oddly, or
-- any launch row inserted before this migration).
ALTER TABLE launches
    ADD COLUMN token_symbol TEXT;
