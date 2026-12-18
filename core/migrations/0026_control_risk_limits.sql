-- A7 (2026-07-26 copytrade-paper-to-live plan): make the exposure caps
-- runtime-editable from the dashboard, the same way `mode`/`killed`/
-- `copy_allow_v4` already are, instead of a boot-time-only env read
-- (`ExposureLimits::from_cfg`). `NULL` in any column means "use the
-- `Config`/env default for this field" — this is what makes "reset to
-- default" a one-column `UPDATE ... SET x = NULL` rather than needing to
-- remember the original env value. WETH-denominated (not wei) to match
-- every other dashboard-facing size field (e.g. `leaders.size_weth`).
ALTER TABLE control
    ADD COLUMN max_concurrent_positions INT,
    ADD COLUMN max_total_at_risk_weth DOUBLE PRECISION,
    ADD COLUMN per_token_max_weth DOUBLE PRECISION,
    ADD COLUMN daily_loss_breaker_weth DOUBLE PRECISION;
