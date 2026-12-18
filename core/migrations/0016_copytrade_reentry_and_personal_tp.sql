-- Reentry guard: when set, the watcher refuses a new copy-entry for any
-- token this leader has ever been copied into before (open OR closed),
-- not just the currently-open dedup check `open_copytrade_position` already
-- does. Off by default — existing leaders keep re-entering as today.
ALTER TABLE leaders
    ADD COLUMN prevent_reentry BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN personal_tp_mult DOUBLE PRECISION NOT NULL DEFAULT 2.0,
    ADD COLUMN personal_tp_pct SMALLINT NOT NULL DEFAULT 50;

-- Per-position exit policy snapshot. Taken at open time (not looked up live
-- from `leaders` on every tick) so a later leader-config edit, or a roster
-- removal, never changes how an already-open position is managed, and so
-- crash-recovery respawn (`Store::open_positions`) can rebuild the exact same
-- policy without re-touching the roster. `'ladder'` (the default) reproduces
-- today's behavior for every existing row and every non-`tp_half_hold`
-- leader/manual/snipe position. `personal_tp_mult`/`personal_tp_pct` are only
-- populated for `'tp_half_hold'` positions; `NULL` otherwise.
ALTER TABLE positions
    ADD COLUMN exit_policy TEXT NOT NULL DEFAULT 'ladder',
    ADD COLUMN personal_tp_mult DOUBLE PRECISION,
    ADD COLUMN personal_tp_pct SMALLINT;
