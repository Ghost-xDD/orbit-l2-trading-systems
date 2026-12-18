-- Per-leader time-decay override. `NULL` (the default, and every existing
-- row) means "use the global `MAX_HOLD_SECS`", so nothing changes for the
-- scanner's own non-copytrade positions or for any leader left unconfigured.
--
-- Motivation (2026-07-26 production review): the global 30-minute decay is
-- policy-blind, but leaders differ wildly in typical hold time — a sub-minute
-- flipper and a leader whose winners resolve over ~20 minutes should not share
-- one ceiling. Per-leader lets a single leader be tuned without touching the
-- global that non-copytrade positions also read.
ALTER TABLE leaders
    ADD COLUMN max_hold_secs INT;

-- Snapshot on the position, same contract as `exit_policy`/`personal_tp_*`
-- (migration `0016`): taken at open time so a later leader-config edit or
-- roster removal never changes how an already-open position is managed, and
-- crash-recovery respawn rebuilds the identical exit params. `NULL` = fall
-- back to the global `MAX_HOLD_SECS` at manage time.
ALTER TABLE positions
    ADD COLUMN max_hold_secs INT;
