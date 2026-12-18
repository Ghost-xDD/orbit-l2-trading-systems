-- Persist the measured "% of total supply sitting in the pool" at gate time
-- on every verdict (pass or reject), not just use it transiently for the hard
-- reject check. This is the input the scorer's distribution term reads, and
-- it lets us build an empirical picture of this chain's actual distribution
-- curve instead of guessing at floors.
ALTER TABLE safety_verdicts ADD COLUMN pool_supply_pct SMALLINT;
