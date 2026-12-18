-- Admin-dashboard-toggleable V2 live-execution switch (2026-07-30 V2 Live
-- Executor plan). Lives on the same single-row `control` table as
-- `mode`/`killed`/`copy_allow_v4` rather than being a Config/env-var-only
-- flag, so flipping it is a `/control/copy-allow-v2` POST from the dashboard
-- — no redeploy/restart needed. Default false: live V2 capital stays off
-- until RadarSwapperV2 is deployed/funded and an operator explicitly enables.
ALTER TABLE control ADD COLUMN copy_allow_v2 BOOL NOT NULL DEFAULT false;
