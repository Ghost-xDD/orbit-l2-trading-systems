-- Entry-signal capture (Milestone 4, Task 4.1). Record, on each position at
-- entry time, the score it entered on and the number of *resolved* distinct
-- funding sources seen so far (M2). Both are nullable: pre-M4 positions and
-- manual (`POST /control/paper-enter`) entries have no captured signal.
--
-- `entry_funding_sources` is the load-bearing column for the plan's decision 7:
-- funding diversity was demoted from a hard entry gate to a recorded signal, so
-- a later calibration can answer "do low-diversity entries underperform?" from
-- data instead of assumption. It cannot be reconstructed after the fact (the
-- resolver is write-once and the live count at decision time is not otherwise
-- stored), so it must be captured here at entry.
ALTER TABLE positions ADD COLUMN entry_score INT;
ALTER TABLE positions ADD COLUMN entry_funding_sources INT;
