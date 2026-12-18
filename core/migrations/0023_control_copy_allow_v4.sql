-- Admin-dashboard-toggleable V4 paper-sim switch (2026-07-26 plan Phase 2).
-- Lives on the same single-row `control` table as `mode`/`killed` (migration
-- 0005) rather than being a `Config`/env-var-only flag, so flipping it is a
-- `/control/copy-allow-v4` POST from the dashboard (like the mode ladder and
-- kill switch) — no redeploy/restart needed. `Config::copy_allow_v4` still
-- exists as the boot-time seed for this column's default (mirrors how
-- `EXEC_MODE` seeds `control.mode` once, then the DB is authoritative).
ALTER TABLE control ADD COLUMN copy_allow_v4 BOOL NOT NULL DEFAULT false;
