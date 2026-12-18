-- Bugbot review fix (2026-07-13): audit trail for an approved-but-failed
-- proposal. `approve_entry` claims the row atomically before calling
-- `paper_enter`, so a rare post-claim failure (transient sim/store error)
-- leaves the row terminally 'approved' with no position. `position_id`
-- staying NULL on such a row is how that state is distinguished from a
-- genuine successful approval, instead of being indistinguishable/silent.
ALTER TABLE pending_entries ADD COLUMN position_id BIGINT REFERENCES positions(id);
