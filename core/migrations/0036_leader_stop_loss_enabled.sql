-- Per-leader opt-out of the global stop-loss. Default TRUE keeps today's
-- behavior for every existing leader and position.
--
-- Motivation (2026-07-30, position #894 / NEO): a tp_half_hold copy was
-- stop-lossed at −40% within ~34s while the leader held ~17 minutes and
-- sold into a multi-x. Operators need to disable SL for patient leaders
-- without changing exit_mode. Snapshotted onto the position at open so a
-- later toggle never rewrites an already-open bag (same contract as
-- exit_policy / max_hold_secs).

ALTER TABLE leaders
    ADD COLUMN stop_loss_enabled BOOLEAN NOT NULL DEFAULT TRUE;

ALTER TABLE positions
    ADD COLUMN stop_loss_enabled BOOLEAN NOT NULL DEFAULT TRUE;
