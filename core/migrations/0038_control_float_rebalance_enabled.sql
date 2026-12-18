-- Admin-dashboard-toggleable autorebalancer switch (2026-07-30 float
-- autorebalancing). Lives on the same single-row `control` table as
-- `mode`/`killed`/`copy_allow_v4`/`copy_allow_v2` rather than being a
-- Config/env-var-only flag, so flipping it is a `/control/float-rebalance`
-- POST from the dashboard — no redeploy/restart needed. Default false:
-- float stays operator-managed (manual `/wallet/transfer`) until explicitly
-- enabled.
ALTER TABLE control ADD COLUMN float_rebalance_enabled BOOL NOT NULL DEFAULT false;
